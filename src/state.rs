use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};
use tokio::sync::{
    Mutex,
    mpsc::{self, Receiver, Sender, error::TryRecvError, error::TrySendError},
};
use uuid::Uuid;

use crate::command_jobs::CommandJobManager;
use crate::companion::CompanionAuth;
use crate::companion_install;
use crate::managed_chat::{self, broker::ManagedChatBroker, types::ChatExecutionProfile};
use crate::mascot::{self, MascotPack};
use crate::theme;
use crate::workers::{self, broker::WorkerBroker};
use crate::workspaces::{self, WorkspaceConfig, WorkspaceId, WorkspaceRuntime};

/// Log entry displayed in the TUI.
#[derive(Clone)]
pub struct LogEntry {
    pub sequence: u64,
    pub workspace_id: Option<WorkspaceId>,
    pub time: String,
    pub level: &'static str,
    pub message: String,
}

/// Local shell-command activity shown only in the MoonDesk TUI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandActivityState {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

#[derive(Clone, Debug)]
pub struct CommandActivity {
    pub sequence: u64,
    pub workspace_id: WorkspaceId,
    pub id: String,
    pub time: String,
    pub command: String,
    pub background: bool,
    pub job_id: Option<String>,
    pub state: CommandActivityState,
    pub exit_code: Option<i32>,
    pub preview: Option<String>,
}

const MAX_COMMAND_ACTIVITIES: usize = 300;

/// MCP request flow rendered as a single timeline line.
#[derive(Clone)]
pub struct FlowLane {
    pub workspace_id: WorkspaceId,
    pub flow_id: String,
    pub short_id: String,
    pub events: Vec<String>,
    pub bootstrap_status_active: bool,
    pub bootstrap_completed_steps: usize,
    pub bootstrap_pending_steps: VecDeque<usize>,
    pub bootstrap_status_close_deadline_ms: Option<u128>,
    pub anim_queue: VecDeque<FlowAnimSegment>,
    pub last_direction: FlowDirection,
    pub closing_started_ms: Option<u128>,
    pub closing_step_ms: u64,
}

#[derive(Clone, Default)]
pub struct FlowBootstrapProgress {
    pub completed_steps: usize,
    pub pending_steps: VecDeque<usize>,
}

const APP_CONFIG_DIR_NAME: &str = ".moondesk";
const APP_CONFIG_FILE_NAME: &str = "config.toml";
const LEGACY_CONFIG_MIGRATION_MARKER_NAME: &str = ".config.toml.migrated";
const CURRENT_CONFIG_VERSION: u32 = 2;
const WORKSPACE_DRAIN_TIMEOUT: Duration = Duration::from_secs(130);
const WORKSPACE_CLEANUP_RETRY_ATTEMPTS: usize = 4;
const WORKSPACE_CLEANUP_RETRY_DELAY: Duration = Duration::from_secs(1);
#[cfg(windows)]
const WINDOWS_CONFIG_REPLACE_RETRY_DELAYS: [Duration; 5] = [
    Duration::from_millis(25),
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
];
pub const GPT_5_6_AND_EARLIER_USAGE_BUCKET: &str = "through-gpt-5.6";
pub const CURRENT_USAGE_BUCKET: &str = GPT_5_6_AND_EARLIER_USAGE_BUCKET;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    pub tool_input_tokens: u64,
    pub tool_output_tokens: u64,
    pub total_tokens: u64,
    pub tool_call_count: u64,
}

impl UsageTotals {
    pub fn accumulate(
        &mut self,
        tool_input_tokens: u64,
        tool_output_tokens: u64,
        tool_call_count: u64,
    ) {
        self.tool_input_tokens = self.tool_input_tokens.saturating_add(tool_input_tokens);
        self.tool_output_tokens = self.tool_output_tokens.saturating_add(tool_output_tokens);
        self.total_tokens = self
            .tool_input_tokens
            .saturating_add(self.tool_output_tokens);
        self.tool_call_count = self.tool_call_count.saturating_add(tool_call_count);
    }

    pub fn merge(&mut self, other: &Self) {
        self.accumulate(
            other.tool_input_tokens,
            other.tool_output_tokens,
            other.tool_call_count,
        );
    }

    fn normalized(mut self) -> Self {
        self.total_tokens = self
            .tool_input_tokens
            .saturating_add(self.tool_output_tokens);
        self
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyUsageTotals {
    input_tokens: u64,
    output_tokens: u64,
    total_tokens: u64,
    tool_call_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageConfigMigration {
    usage_totals: Option<LegacyUsageTotals>,
    usage_by_model: Option<BTreeMap<String, UsageTotals>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentsPathMode {
    #[default]
    Default,
    Workspace,
    Moondesk,
    Codex,
    Disabled,
}

fn default_worker_target_count() -> usize {
    workers::RECOMMENDED_WORKERS_PER_FAMILY
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    #[serde(default)]
    pub config_version: u32,
    pub ngrok_authtoken: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_slug: Option<String>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_mcp_slug: Option<String>,
    pub ngrok_domain: Option<String>,
    #[serde(default)]
    pub agents_path_mode: AgentsPathMode,
    #[serde(default)]
    pub set_moondesk_as_co_author: bool,
    pub theme: String,
    pub mode: Mode,
    pub tool_mode: ToolMode,
    #[serde(default)]
    pub browser_presentation: BrowserPresentation,
    #[serde(default)]
    pub worker_execution_profile: ChatExecutionProfile,
    #[serde(default = "default_worker_target_count")]
    pub worker_target_count: usize,
    #[serde(default)]
    pub usage_by_model: BTreeMap<String, UsageTotals>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_version: 0,
            ngrok_authtoken: None,
            mcp_slug: None,
            workspaces: Vec::new(),
            worker_mcp_slug: None,
            ngrok_domain: None,
            agents_path_mode: AgentsPathMode::Default,
            set_moondesk_as_co_author: false,
            theme: theme::DEFAULT_THEME_ID.to_string(),
            mode: Mode::Both,
            tool_mode: ToolMode::MultiTools,
            browser_presentation: BrowserPresentation::Headless,
            worker_execution_profile: ChatExecutionProfile::default(),
            worker_target_count: default_worker_target_count(),
            usage_by_model: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    fn normalized(mut self) -> Self {
        self.ngrok_authtoken = self
            .ngrok_authtoken
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.ngrok_domain = self
            .ngrok_domain
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.usage_by_model = self
            .usage_by_model
            .into_iter()
            .map(|(bucket, usage)| (bucket, usage.normalized()))
            .collect();
        self
    }

    fn validate_versioned(&self) -> std::io::Result<()> {
        self.worker_execution_profile
            .validate()
            .map_err(std::io::Error::other)?;
        if !(1..=workers::MAX_WORKERS_PER_FAMILY).contains(&self.worker_target_count) {
            return Err(std::io::Error::other(format!(
                "worker target count must be between 1 and {}",
                workers::MAX_WORKERS_PER_FAMILY
            )));
        }
        match self.config_version {
            0 => {
                if !self.workspaces.is_empty() {
                    return Err(std::io::Error::other(
                        "legacy config must not contain a workspace registry",
                    ));
                }
            }
            CURRENT_CONFIG_VERSION => {
                if self.mcp_slug.is_some() {
                    return Err(std::io::Error::other(
                        "config v2 must not contain the legacy mcpSlug field",
                    ));
                }
                if self.workspaces.is_empty() {
                    return Err(std::io::Error::other(
                        "config v2 must contain at least one workspace",
                    ));
                }
                workspaces::validate_workspace_registry(&self.workspaces)
                    .map_err(std::io::Error::other)?;
                if let Some(worker_mcp_slug) = self.worker_mcp_slug.as_deref() {
                    workspaces::validate_mcp_slug(worker_mcp_slug)
                        .map_err(std::io::Error::other)?;
                }
            }
            version => {
                return Err(std::io::Error::other(format!(
                    "unsupported MoonDesk config version: {version}"
                )));
            }
        }
        Ok(())
    }

    fn load_for_app(path: &Path, legacy_workspace_root: &Path) -> std::io::Result<(Self, bool)> {
        let mut config = Self::load_from_path(path)?;
        let had_existing_workspace = match config.config_version {
            CURRENT_CONFIG_VERSION => !config.workspaces.is_empty(),
            0 => config
                .mcp_slug
                .as_deref()
                .is_some_and(|slug| !slug.is_empty()),
            _ => false,
        };

        if config.config_version == CURRENT_CONFIG_VERSION {
            if config.worker_mcp_slug.is_none() {
                config.worker_mcp_slug = Some(workspaces::generate_mcp_slug());
                config.validate_versioned()?;
                config.save_to_path(path)?;
            }
            return Ok((config, had_existing_workspace));
        }

        let root = workspaces::canonicalize_workspace_registration_root(legacy_workspace_root)
            .map_err(std::io::Error::other)?;
        let mcp_slug = match config.mcp_slug.take() {
            Some(slug) if !slug.is_empty() => slug,
            _ => workspaces::generate_mcp_slug(),
        };
        workspaces::validate_mcp_slug(&mcp_slug).map_err(std::io::Error::other)?;
        let workspace = WorkspaceConfig {
            id: workspaces::WorkspaceId::new(),
            name: workspaces::derive_workspace_name(&root),
            root,
            mcp_slug,
        };

        config.config_version = CURRENT_CONFIG_VERSION;
        config.mcp_slug = None;
        config.worker_mcp_slug = Some(workspaces::generate_mcp_slug());
        config.workspaces = vec![workspace];
        config.validate_versioned()?;
        config.save_to_path(path)?;
        Ok((config, had_existing_workspace))
    }

    fn load_from_path(path: &Path) -> std::io::Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let mut config = toml::from_str::<Self>(&text).map_err(std::io::Error::other)?;
        let migration =
            toml::from_str::<UsageConfigMigration>(&text).map_err(std::io::Error::other)?;

        let migrated_usage = match (migration.usage_totals, migration.usage_by_model) {
            (Some(_), Some(_)) => {
                return Err(std::io::Error::other(
                    "config contains both legacy usageTotals and usageByModel",
                ));
            }
            (Some(legacy), None) => {
                let _legacy_total_tokens = legacy.total_tokens;
                config.usage_by_model.insert(
                    GPT_5_6_AND_EARLIER_USAGE_BUCKET.to_string(),
                    UsageTotals {
                        tool_input_tokens: legacy.input_tokens,
                        tool_output_tokens: legacy.output_tokens,
                        total_tokens: legacy.input_tokens.saturating_add(legacy.output_tokens),
                        tool_call_count: legacy.tool_call_count,
                    },
                );
                true
            }
            (None, _) => false,
        };
        let config = config.normalized();
        config.validate_versioned()?;
        if migrated_usage {
            config.save_to_path(path)?;
        }
        Ok(config)
    }

    fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        let outcome = self.save_to_path_with_commit(path, ConfigCommitMode::Replace, || {})?;
        debug_assert_eq!(outcome, ConfigCommitOutcome::Committed);
        Ok(())
    }

    fn save_to_path_if_absent<F>(&self, path: &Path, before_commit: F) -> std::io::Result<bool>
    where
        F: FnOnce(),
    {
        Ok(matches!(
            self.save_to_path_with_commit(path, ConfigCommitMode::CreateIfAbsent, before_commit)?,
            ConfigCommitOutcome::Committed
        ))
    }

    fn save_to_path_if_present<F>(&self, path: &Path, before_commit: F) -> std::io::Result<bool>
    where
        F: FnOnce(),
    {
        Ok(matches!(
            self.save_to_path_with_commit(path, ConfigCommitMode::ReplaceIfPresent, before_commit)?,
            ConfigCommitOutcome::Committed
        ))
    }

    fn save_to_path_with_commit<F>(
        &self,
        path: &Path,
        commit_mode: ConfigCommitMode,
        before_commit: F,
    ) -> std::io::Result<ConfigCommitOutcome>
    where
        F: FnOnce(),
    {
        let config = self.clone().normalized();
        config.validate_versioned()?;
        let parent = path.parent().ok_or_else(|| {
            std::io::Error::other("failed to resolve config directory for config.toml")
        })?;
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
        }

        let text = toml::to_string_pretty(&config).map_err(std::io::Error::other)?;
        let temp_path = parent.join(format!(".{APP_CONFIG_FILE_NAME}.{}.tmp", Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let write_result = (|| -> std::io::Result<ConfigCommitOutcome> {
            let mut file = options.open(&temp_path)?;
            use std::io::Write as _;
            file.write_all(text.as_bytes())?;
            file.flush()?;
            file.sync_all()?;
            // Windows replacement APIs are sensitive to open handles on the staged
            // file. The bytes are durable now, so release our own handle before the
            // atomic commit instead of letting it live until the closure returns.
            drop(file);
            before_commit();
            let outcome = commit_config_file(&temp_path, path, commit_mode)?;
            if outcome == ConfigCommitOutcome::Committed {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
                    if let Ok(directory) = fs::File::open(parent) {
                        let _ = directory.sync_all();
                    }
                }
            }
            Ok(outcome)
        })();
        if !matches!(write_result, Ok(ConfigCommitOutcome::Committed)) {
            let _ = fs::remove_file(&temp_path);
        }
        write_result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfigCommitMode {
    Replace,
    CreateIfAbsent,
    ReplaceIfPresent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfigCommitOutcome {
    Committed,
    DestinationStateChanged,
}

fn commit_config_file(
    temp_path: &Path,
    target_path: &Path,
    mode: ConfigCommitMode,
) -> std::io::Result<ConfigCommitOutcome> {
    match mode {
        ConfigCommitMode::Replace => {
            replace_config_file(temp_path, target_path)?;
            Ok(ConfigCommitOutcome::Committed)
        }
        ConfigCommitMode::CreateIfAbsent => create_config_file_if_absent(temp_path, target_path),
        ConfigCommitMode::ReplaceIfPresent => {
            replace_config_file_if_present(temp_path, target_path)
        }
    }
}

#[cfg(not(windows))]
fn replace_config_file(temp_path: &Path, target_path: &Path) -> std::io::Result<()> {
    fs::rename(temp_path, target_path)
}

#[cfg(not(windows))]
fn create_config_file_if_absent(
    temp_path: &Path,
    target_path: &Path,
) -> std::io::Result<ConfigCommitOutcome> {
    match fs::hard_link(temp_path, target_path) {
        Ok(()) => {
            fs::remove_file(temp_path)?;
            Ok(ConfigCommitOutcome::Committed)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Ok(ConfigCommitOutcome::DestinationStateChanged)
        }
        Err(error) => Err(error),
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn replace_config_file_if_present(
    temp_path: &Path,
    target_path: &Path,
) -> std::io::Result<ConfigCommitOutcome> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let temp = CString::new(temp_path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("temporary config path contains a NUL byte"))?;
    let target = CString::new(target_path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("config path contains a NUL byte"))?;
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            temp.as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if result == 0 {
        fs::remove_file(temp_path)?;
        return Ok(ConfigCommitOutcome::Committed);
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::NotFound {
        Ok(ConfigCommitOutcome::DestinationStateChanged)
    } else {
        Err(error)
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn replace_config_file_if_present(
    temp_path: &Path,
    target_path: &Path,
) -> std::io::Result<ConfigCommitOutcome> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let temp = CString::new(temp_path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("temporary config path contains a NUL byte"))?;
    let target = CString::new(target_path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::other("config path contains a NUL byte"))?;
    let result = unsafe { libc::renamex_np(temp.as_ptr(), target.as_ptr(), libc::RENAME_SWAP) };
    if result == 0 {
        fs::remove_file(temp_path)?;
        return Ok(ConfigCommitOutcome::Committed);
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::NotFound {
        Ok(ConfigCommitOutcome::DestinationStateChanged)
    } else {
        Err(error)
    }
}

#[cfg(all(
    not(windows),
    not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    ))
))]
fn replace_config_file_if_present(
    _temp_path: &Path,
    _target_path: &Path,
) -> std::io::Result<ConfigCommitOutcome> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "atomic replace-if-present config persistence is unsupported on this platform",
    ))
}

#[cfg(windows)]
fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn transient_windows_config_commit_error(
    error: &std::io::Error,
    retry_access_denied: bool,
) -> bool {
    // ReplaceFileW reports delete-sharing conflicts as sharing/lock violations (32/33),
    // while MoveFileExW can report the same short-lived destination lock as access denied
    // (5). Retry error 5 only for MoveFileExW callers; broader failures still surface
    // promptly after the bounded retry window.
    matches!(error.raw_os_error(), Some(32 | 33))
        || (retry_access_denied && matches!(error.raw_os_error(), Some(5)))
}

#[cfg(windows)]
fn retry_windows_config_commit(
    retry_access_denied: bool,
    mut commit: impl FnMut() -> i32,
) -> std::io::Result<()> {
    let mut retry_delays = WINDOWS_CONFIG_REPLACE_RETRY_DELAYS.iter();

    loop {
        if commit() != 0 {
            return Ok(());
        }

        let error = std::io::Error::last_os_error();
        if transient_windows_config_commit_error(&error, retry_access_denied)
            && let Some(delay) = retry_delays.next()
        {
            std::thread::sleep(*delay);
            continue;
        }
        return Err(error);
    }
}

#[cfg(windows)]
fn replace_config_file(temp_path: &Path, target_path: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let temp_wide = wide_path(temp_path);
    let target_wide = wide_path(target_path);
    retry_windows_config_commit(true, || unsafe {
        MoveFileExW(
            temp_wide.as_ptr(),
            target_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    })
}

#[cfg(windows)]
fn create_config_file_if_absent(
    temp_path: &Path,
    target_path: &Path,
) -> std::io::Result<ConfigCommitOutcome> {
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

    let temp_wide = wide_path(temp_path);
    let target_wide = wide_path(target_path);
    match retry_windows_config_commit(true, || unsafe {
        MoveFileExW(
            temp_wide.as_ptr(),
            target_wide.as_ptr(),
            MOVEFILE_WRITE_THROUGH,
        )
    }) {
        Ok(()) => Ok(ConfigCommitOutcome::Committed),
        Err(error)
            if error.kind() == std::io::ErrorKind::AlreadyExists
                || matches!(error.raw_os_error(), Some(80 | 183)) =>
        {
            Ok(ConfigCommitOutcome::DestinationStateChanged)
        }
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn replace_config_file_if_present(
    temp_path: &Path,
    target_path: &Path,
) -> std::io::Result<ConfigCommitOutcome> {
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    let temp_wide = wide_path(temp_path);
    let target_wide = wide_path(target_path);
    match retry_windows_config_commit(false, || unsafe {
        ReplaceFileW(
            target_wide.as_ptr(),
            temp_wide.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    }) {
        Ok(()) => Ok(ConfigCommitOutcome::Committed),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(ConfigCommitOutcome::DestinationStateChanged)
        }
        Err(error) => Err(error),
    }
}

/// Direction for flow animation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FlowDirection {
    Forward,  // request: Your computer -> ChatGPT Web
    Backward, // response: ChatGPT Web -> Your computer
}

pub const UI_EVENT_QUEUE_CAPACITY: usize = 2_048;

#[derive(Clone)]
pub struct UiEventSender {
    sender: Sender<ServerUiEvent>,
    dropped: Arc<AtomicU64>,
}

pub struct UiEventReceiver {
    receiver: Receiver<ServerUiEvent>,
    dropped: Arc<AtomicU64>,
    reported_dropped: u64,
}

pub fn ui_event_channel() -> (UiEventSender, UiEventReceiver) {
    let (sender, receiver) = mpsc::channel(UI_EVENT_QUEUE_CAPACITY);
    let dropped = Arc::new(AtomicU64::new(0));
    (
        UiEventSender {
            sender,
            dropped: dropped.clone(),
        },
        UiEventReceiver {
            receiver,
            dropped,
            reported_dropped: 0,
        },
    )
}

impl UiEventSender {
    /// Best-effort transport for transient local log/diagnostic events only.
    /// Authoritative connection, flow, and command state is applied directly to
    /// AppState so queue pressure cannot make the TUI state incorrect.
    pub fn send(&self, event: ServerUiEvent) -> Result<(), ()> {
        match self.sender.try_send(event) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Err(())
            }
            Err(TrySendError::Closed(_)) => Err(()),
        }
    }

    #[cfg(test)]
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl UiEventReceiver {
    pub fn try_recv(&mut self) -> Result<ServerUiEvent, TryRecvError> {
        self.receiver.try_recv()
    }

    pub fn take_dropped_since_last_report(&mut self) -> u64 {
        let total = self.dropped.load(Ordering::Relaxed);
        let delta = total.saturating_sub(self.reported_dropped);
        self.reported_dropped = total;
        delta
    }
}

#[derive(Clone)]
pub enum ServerUiEvent {
    IncrementRequestCount {
        workspace_id: WorkspaceId,
    },
    SetRemoteConnected {
        workspace_id: WorkspaceId,
        connected: bool,
    },
    /// A validated request finished; connection readiness is independent of flow animation.
    McpRequestCompleted {
        workspace_id: WorkspaceId,
        method: String,
        successful: bool,
    },
    RecordFlow {
        workspace_id: WorkspaceId,
        flow_id: String,
        events: Vec<String>,
        direction: FlowDirection,
    },
    CommandStarted {
        workspace_id: WorkspaceId,
        activity_id: String,
        command: String,
        background: bool,
    },
    CommandBoundToJob {
        workspace_id: WorkspaceId,
        activity_id: String,
        job_id: String,
    },
    CommandUpdated {
        workspace_id: WorkspaceId,
        activity_id: Option<String>,
        job_id: Option<String>,
        state: CommandActivityState,
        exit_code: Option<i32>,
        preview: Option<String>,
    },
    Log {
        workspace_id: Option<WorkspaceId>,
        level: &'static str,
        message: String,
    },
}

/// Per-flow queued animation segment.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FlowAnimKind {
    Move,
    Turn,
}

#[derive(Clone, Copy)]
pub struct FlowAnimSegment {
    pub kind: FlowAnimKind,
    pub direction: FlowDirection,
    pub started_ms: u128,
    pub ends_ms: u128,
    pub step_ms: u64,
    pub start_cells: usize,
    pub end_cells: usize,
}

#[derive(Clone, Copy)]
pub struct FlowBootstrapStep {
    pub event: &'static str,
    pub label: &'static str,
}

#[derive(Clone, Copy)]
pub struct FlowBootstrapPhase {
    pub title: &'static str,
    pub steps: &'static [FlowBootstrapStep],
}

const FLOW_BOOTSTRAP_PHASE_1_STEPS: &[FlowBootstrapStep] = &[
    FlowBootstrapStep {
        event: "initialize",
        label: "Handshake",
    },
    FlowBootstrapStep {
        event: "notifications/initialized",
        label: "Ready",
    },
];

pub const FLOW_BOOTSTRAP_PHASES: &[FlowBootstrapPhase] = &[FlowBootstrapPhase {
    title: "Connecting",
    steps: FLOW_BOOTSTRAP_PHASE_1_STEPS,
}];

/// Which MCP backends to enable.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Computer, // local computer tools only
    Browser,  // stable lazy browser tools only
    Both,     // computer + browser
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Computer => "Computer",
            Mode::Browser => "Browser",
            Mode::Both => "Both",
        }
    }
    pub fn computer_enabled(self) -> bool {
        matches!(self, Mode::Computer | Mode::Both)
    }
    pub fn browser_enabled(self) -> bool {
        matches!(self, Mode::Browser | Mode::Both)
    }
}

/// Whether MoonDesk's isolated agent browser opens a desktop window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserPresentation {
    #[default]
    Headless,
    Visible,
}

impl BrowserPresentation {
    pub fn all() -> &'static [Self] {
        const PRESENTATIONS: [BrowserPresentation; 2] =
            [BrowserPresentation::Headless, BrowserPresentation::Visible];
        &PRESENTATIONS
    }

    pub fn label(self) -> &'static str {
        match self {
            BrowserPresentation::Headless => "hidden (headless)",
            BrowserPresentation::Visible => "visible",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            BrowserPresentation::Headless => {
                "Run the isolated agent browser without opening a desktop window. Recommended."
            }
            BrowserPresentation::Visible => {
                "Open the isolated Chromium window so you can watch or manually interact with it."
            }
        }
    }

    pub fn config_value(self) -> &'static str {
        match self {
            BrowserPresentation::Headless => "headless",
            BrowserPresentation::Visible => "visible",
        }
    }

    pub fn is_headless(self) -> bool {
        matches!(self, BrowserPresentation::Headless)
    }
}

/// Which local toolset to expose in MCP.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolMode {
    MultiTools, // codex/claude-style workspace tools
    ReadOnly,   // non-mutating tools; no developer shell or filesystem writes
}

impl ToolMode {
    pub fn all() -> &'static [Self] {
        const TOOL_MODES: [ToolMode; 2] = [ToolMode::MultiTools, ToolMode::ReadOnly];
        &TOOL_MODES
    }

    pub fn label(self) -> &'static str {
        match self {
            ToolMode::MultiTools => "multi-tools",
            ToolMode::ReadOnly => "read-only",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            ToolMode::MultiTools => {
                "Expose workspace tools plus the user's normal developer shell."
            }
            ToolMode::ReadOnly => {
                "Expose non-mutating tools without the developer shell or filesystem writes."
            }
        }
    }

    pub fn run_command_enabled(self) -> bool {
        matches!(self, ToolMode::MultiTools)
    }

    pub fn write_tools_enabled(self) -> bool {
        matches!(self, ToolMode::MultiTools)
    }

    pub fn read_only(self) -> bool {
        matches!(self, ToolMode::ReadOnly)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkspaceConnectionProgress {
    Initialized,
    Ready,
}

/// Shared application state across server, ngrok, and TUI.
pub struct AppState {
    pub theme: String,
    pub mode: Mode,
    pub tool_mode: ToolMode,
    pub browser_presentation: BrowserPresentation,
    pub mcp_slug: String,
    pub worker_mcp_slug: String,
    pub workspaces: Vec<WorkspaceConfig>,
    pub workspace_runtimes: HashMap<WorkspaceId, Arc<WorkspaceRuntime>>,
    connection_progress: HashMap<WorkspaceId, WorkspaceConnectionProgress>,
    connection_generations: HashMap<WorkspaceId, uuid::Uuid>,
    workspace_mutation_lock: Arc<Mutex<()>>,
    pub ngrok_domain: Option<String>,
    ngrok_authtoken: Option<String>,
    agents_path_mode: AgentsPathMode,
    config_dirty: bool,
    config_persistence_suspended: bool,
    pub is_returning_user: bool,
    pub server_running: bool,
    pub ngrok_running: bool,
    pub ngrok_url: Option<String>,
    pub remote_connected: bool,
    pub last_remote_activity_ms: Option<u128>,
    pub browser_runtime_running: bool,
    pub port: u16,
    pub workspace_root: String,
    pub set_moondesk_as_co_author: bool,
    pub mascot: MascotPack,
    next_log_sequence: u64,
    next_command_sequence: u64,
    pub logs: Vec<LogEntry>,
    pub command_activities: VecDeque<CommandActivity>,
    pub flows: Vec<FlowLane>,
    pub flow_bootstrap_progress: HashMap<String, FlowBootstrapProgress>,
    pub request_count: u64,
    pub usage_by_model: BTreeMap<String, UsageTotals>,
    pub session_usage_totals: UsageTotals,
    pub command_jobs: CommandJobManager,
    pub worker_execution_profile: ChatExecutionProfile,
    pub worker_target_count: usize,
    pub worker_broker: Arc<WorkerBroker>,
    pub managed_chat_broker: Arc<ManagedChatBroker>,
    pub companion_auth: Arc<CompanionAuth>,
    pub companion_bridge_port: Option<u16>,
    pub companion_directory: Option<PathBuf>,
    pub companion_materialize_error: Option<String>,
    config_path: PathBuf,
    pub server_handle: Option<tokio::task::JoinHandle<()>>,
    pub companion_server_handle: Option<tokio::task::JoinHandle<()>>,
    pub ngrok_task: Option<tokio::task::JoinHandle<()>>,
}

pub type SharedState = Arc<Mutex<AppState>>;

pub const FLOW_ANIM_CELLS: usize = 32;
const FLOW_LINK_CELLS: u64 = FLOW_ANIM_CELLS as u64;
const FLOW_CHAIN_DELAY_CELLS: u64 = 0;
const FLOW_FORWARD_ANIMATION_DURATION_MS: u64 = 125;
const FLOW_BACKWARD_ANIMATION_DURATION_MS: u64 = 125;
const FLOW_STEP_FIXED_MS: u64 = FLOW_FORWARD_ANIMATION_DURATION_MS.div_ceil(FLOW_LINK_CELLS);
const FLOW_TURN_TRANSITION_MS: u64 = 24;
const FLOW_CLOSE_PRUNE_MULTIPLIER: u64 = 3;
const FLOW_BOOTSTRAP_STATUS_CLOSE_DELAY_MS: u128 = 3_000;
const FLOW_BOOTSTRAP_STATUS_TIMEOUT_MS: u128 = 15_000;

fn short_flow_id(flow_id: &str) -> String {
    flow_id[..flow_id.len().min(8)].to_string()
}

#[cfg(test)]
pub fn user_home_dir() -> std::io::Result<PathBuf> {
    Ok(std::env::temp_dir().join(format!("moondesk-test-home-{}", std::process::id())))
}

#[cfg(not(test))]
pub fn user_home_dir() -> std::io::Result<PathBuf> {
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(home));
    }

    #[cfg(windows)]
    {
        if let Some(user_profile) =
            std::env::var_os("USERPROFILE").filter(|value| !value.is_empty())
        {
            return Ok(PathBuf::from(user_profile));
        }

        let home_drive = std::env::var_os("HOMEDRIVE").filter(|value| !value.is_empty());
        let home_path = std::env::var_os("HOMEPATH").filter(|value| !value.is_empty());
        if let (Some(home_drive), Some(home_path)) = (home_drive, home_path) {
            let mut path = PathBuf::from(home_drive);
            path.push(home_path);
            return Ok(path);
        }
    }

    Err(std::io::Error::other(
        "could not resolve the user home directory from HOME, USERPROFILE, or HOMEDRIVE/HOMEPATH",
    ))
}

#[cfg(windows)]
fn windows_config_home_from_candidates(
    user_profile: Option<PathBuf>,
    home_drive: Option<PathBuf>,
    home_path: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(user_profile) =
        user_profile.filter(|value| !value.as_os_str().is_empty() && value.is_absolute())
    {
        return Some(user_profile);
    }
    if let (Some(home_drive), Some(home_path)) = (
        home_drive.filter(|value| !value.as_os_str().is_empty()),
        home_path.filter(|value| !value.as_os_str().is_empty()),
    ) {
        let mut path = home_drive;
        path.push(home_path);
        if path.is_absolute() {
            return Some(path);
        }
    }
    home.filter(|value| !value.as_os_str().is_empty() && value.is_absolute())
}

#[cfg(all(not(test), windows))]
fn app_config_home_dir() -> std::io::Result<PathBuf> {
    windows_config_home_from_candidates(
        std::env::var_os("USERPROFILE").map(PathBuf::from),
        std::env::var_os("HOMEDRIVE").map(PathBuf::from),
        std::env::var_os("HOMEPATH").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )
    .ok_or_else(|| {
        std::io::Error::other(
            "could not resolve the MoonDesk config home from USERPROFILE, HOMEDRIVE/HOMEPATH, or HOME",
        )
    })
}

#[cfg(any(test, not(windows)))]
fn app_config_home_dir() -> std::io::Result<PathBuf> {
    user_home_dir()
}

pub fn moondesk_data_dir() -> std::io::Result<PathBuf> {
    Ok(app_config_home_dir()?.join(APP_CONFIG_DIR_NAME))
}

pub fn app_config_path() -> std::io::Result<PathBuf> {
    Ok(moondesk_data_dir()?.join(APP_CONFIG_FILE_NAME))
}

#[cfg(all(not(test), windows))]
pub(crate) fn legacy_windows_app_config_path() -> std::io::Result<Option<PathBuf>> {
    let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let home = PathBuf::from(home);
    if !home.is_absolute() {
        return Ok(None);
    }
    let legacy = home.join(APP_CONFIG_DIR_NAME).join(APP_CONFIG_FILE_NAME);
    let canonical = app_config_path()?;
    if legacy == canonical {
        Ok(None)
    } else {
        Ok(Some(legacy))
    }
}

#[cfg(any(test, not(windows)))]
pub(crate) fn legacy_windows_app_config_path() -> std::io::Result<Option<PathBuf>> {
    Ok(None)
}

#[derive(Debug)]
struct ConfigPathMigration {
    source: PathBuf,
    cleanup_warning: Option<String>,
}

fn legacy_config_migration_marker_path(legacy: &Path) -> std::io::Result<PathBuf> {
    let parent = legacy.parent().ok_or_else(|| {
        std::io::Error::other("failed to resolve legacy MoonDesk config directory")
    })?;
    Ok(parent.join(LEGACY_CONFIG_MIGRATION_MARKER_NAME))
}

fn write_legacy_config_migration_marker(legacy: &Path) -> std::io::Result<()> {
    let marker = legacy_config_migration_marker_path(legacy)?;
    let mut options = OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(marker)?;
    use std::io::Write as _;
    file.write_all(b"migrated\n")?;
    file.flush()?;
    file.sync_all()
}

fn migrate_config_file_if_needed(
    canonical: &Path,
    legacy: &Path,
) -> std::io::Result<Option<ConfigPathMigration>> {
    migrate_config_file_if_needed_with_hook(canonical, legacy, || {})
}

fn migrate_config_file_if_needed_with_hook<F>(
    canonical: &Path,
    legacy: &Path,
    before_commit: F,
) -> std::io::Result<Option<ConfigPathMigration>>
where
    F: FnOnce(),
{
    if canonical.try_exists()? || legacy_config_migration_marker_path(legacy)?.try_exists()? {
        return Ok(None);
    }
    let legacy_metadata = match fs::metadata(legacy) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !legacy_metadata.is_file() {
        return Ok(None);
    }

    let config = AppConfig::load_from_path(legacy)?;
    if !config.save_to_path_if_absent(canonical, before_commit)? {
        // Another process created the canonical config after our initial check. Its state wins,
        // and the legacy file is deliberately retained rather than deleting data we did not move.
        return Ok(None);
    }
    let marker_error = write_legacy_config_migration_marker(legacy).err();
    let cleanup_error = match fs::remove_file(legacy) {
        Ok(()) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => Some(error),
    };
    let cleanup_warning = match (marker_error, cleanup_error) {
        (None, None) => None,
        (Some(marker_error), None) => Some(format!(
            "could not record the legacy-config migration marker beside {}: {marker_error}",
            legacy.display()
        )),
        (None, Some(cleanup_error)) => Some(format!(
            "could not remove legacy config {} after migration: {cleanup_error}; the migration marker will prevent this stale file from being restored later",
            legacy.display()
        )),
        (Some(marker_error), Some(cleanup_error)) => Some(format!(
            "could not remove legacy config {} after migration ({cleanup_error}) or record its migration marker ({marker_error}); the canonical config is active, but the stale legacy file could require manual cleanup before a future full reset",
            legacy.display()
        )),
    };
    Ok(Some(ConfigPathMigration {
        source: legacy.to_path_buf(),
        cleanup_warning,
    }))
}

fn migrate_legacy_app_config_if_needed(
    canonical: &Path,
) -> std::io::Result<Option<ConfigPathMigration>> {
    let Some(legacy) = legacy_windows_app_config_path()? else {
        return Ok(None);
    };
    migrate_config_file_if_needed(canonical, &legacy)
}

pub fn load_app_config() -> std::io::Result<AppConfig> {
    let path = app_config_path()?;
    let _ = migrate_legacy_app_config_if_needed(&path)?;
    AppConfig::load_from_path(&path)
}

pub fn workspace_registry_needs_bootstrap() -> std::io::Result<bool> {
    Ok(load_app_config()?.config_version != CURRENT_CONFIG_VERSION)
}

pub fn normalize_ngrok_domain(value: &str) -> Result<Option<String>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let host = if trimmed.contains("://") {
        let url = reqwest::Url::parse(trimmed)
            .map_err(|error| format!("invalid ngrok domain URL: {error}"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err("ngrok domain URL must use http:// or https://".into());
        }
        let authority = trimmed
            .split_once("://")
            .map(|(_, remainder)| remainder)
            .unwrap_or_default()
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        if !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
            || host_port.contains(':')
        {
            return Err("ngrok domain must not include credentials or a port".into());
        }
        if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
            return Err("ngrok domain must not include a path, query, or fragment".into());
        }
        url.host_str()
            .ok_or_else(|| "ngrok domain URL is missing a host".to_string())?
            .to_string()
    } else {
        if trimmed.contains(['/', '?', '#', '@', ':']) || trimmed.chars().any(char::is_whitespace) {
            return Err("ngrok domain must be a bare hostname or an http(s) URL".into());
        }
        trimmed.trim_end_matches('.').to_string()
    };

    let host = host.to_ascii_lowercase();
    if host.is_empty() || host.len() > 253 {
        return Err("ngrok domain hostname is empty or too long".into());
    }
    for label in host.split('.') {
        let valid = !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
        if !valid {
            return Err(format!("invalid hostname label in ngrok domain: {label}"));
        }
    }
    Ok(Some(host))
}

fn format_hms_in_offset(now: time::OffsetDateTime, offset: time::UtcOffset) -> String {
    let local = now.to_offset(offset);
    format!(
        "{:02}:{:02}:{:02}",
        local.hour(),
        local.minute(),
        local.second()
    )
}

fn now_hms() -> String {
    let now = time::OffsetDateTime::now_utc();
    let offset = time::UtcOffset::local_offset_at(now).unwrap_or(time::UtcOffset::UTC);
    format_hms_in_offset(now, offset)
}

fn now_unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn derive_flow_step_ms() -> u64 {
    FLOW_STEP_FIXED_MS
}

fn prune_finished_segments(queue: &mut VecDeque<FlowAnimSegment>, now_ms: u128) {
    while let Some(seg) = queue.front() {
        if seg.ends_ms <= now_ms {
            queue.pop_front();
        } else {
            break;
        }
    }
}

fn current_queue_segment(
    queue: &VecDeque<FlowAnimSegment>,
    now_ms: u128,
) -> Option<FlowAnimSegment> {
    if let Some(seg) = queue
        .iter()
        .find(|seg| seg.started_ms <= now_ms && now_ms < seg.ends_ms)
    {
        return Some(*seg);
    }
    queue.front().copied()
}

pub(crate) fn flow_anim_lit_count(seg: FlowAnimSegment, now_ms: u128) -> usize {
    if seg.started_ms >= seg.ends_ms {
        return seg.end_cells;
    }
    if now_ms <= seg.started_ms {
        return seg.start_cells;
    }
    if now_ms >= seg.ends_ms {
        return seg.end_cells;
    }

    let duration_ms = seg.ends_ms.saturating_sub(seg.started_ms);
    if duration_ms == 0 {
        return seg.end_cells;
    }

    let elapsed_ms = now_ms.saturating_sub(seg.started_ms);
    let distance = seg.end_cells.abs_diff(seg.start_cells) as u128;
    let progressed = ((distance * elapsed_ms) / duration_ms) as usize;

    if seg.end_cells >= seg.start_cells {
        (seg.start_cells + progressed).min(seg.end_cells)
    } else {
        seg.start_cells
            .saturating_sub(progressed.min(seg.start_cells - seg.end_cells))
    }
}

fn move_segment_duration_ms(
    direction: FlowDirection,
    _step_ms: u64,
    start_cells: usize,
    end_cells: usize,
) -> u128 {
    let cells_to_travel = end_cells.abs_diff(start_cells) as u128;
    if cells_to_travel == 0 {
        return 0;
    }
    let base_duration_ms = match direction {
        FlowDirection::Forward => FLOW_FORWARD_ANIMATION_DURATION_MS as u128,
        FlowDirection::Backward => FLOW_BACKWARD_ANIMATION_DURATION_MS as u128,
    };
    ((cells_to_travel + FLOW_CHAIN_DELAY_CELLS as u128) * base_duration_ms)
        .div_ceil(FLOW_LINK_CELLS as u128)
}

fn enqueue_flow_segment(
    queue: &mut VecDeque<FlowAnimSegment>,
    direction: FlowDirection,
    now_ms: u128,
    step_ms: u64,
) {
    prune_finished_segments(queue, now_ms);

    let current_seg = current_queue_segment(queue, now_ms);
    let current_direction = current_seg
        .map(|seg| seg.direction)
        .or_else(|| queue.back().map(|seg| seg.direction));
    let current_cells = current_seg
        .map(|seg| flow_anim_lit_count(seg, now_ms))
        .or_else(|| queue.back().map(|seg| seg.end_cells))
        .unwrap_or(0)
        .min(FLOW_ANIM_CELLS);

    queue.clear();

    let mut start_ms = now_ms;
    let mut move_start_cells = 0usize;

    if let Some(current_direction) = current_direction {
        if current_direction == direction {
            move_start_cells = current_cells;
        } else if current_cells > 0 {
            let turn_end = start_ms + FLOW_TURN_TRANSITION_MS as u128;
            queue.push_back(FlowAnimSegment {
                kind: FlowAnimKind::Turn,
                direction: current_direction,
                started_ms: start_ms,
                ends_ms: turn_end,
                step_ms,
                start_cells: current_cells,
                end_cells: 0,
            });
            start_ms = turn_end;
        }
    }

    let move_end =
        start_ms + move_segment_duration_ms(direction, step_ms, move_start_cells, FLOW_ANIM_CELLS);
    if move_end > start_ms {
        queue.push_back(FlowAnimSegment {
            kind: FlowAnimKind::Move,
            direction,
            started_ms: start_ms,
            ends_ms: move_end,
            step_ms,
            start_cells: move_start_cells,
            end_cells: FLOW_ANIM_CELLS,
        });
    }
}

fn flow_bootstrap_step(index: usize) -> Option<&'static FlowBootstrapStep> {
    let mut offset = 0;
    for phase in FLOW_BOOTSTRAP_PHASES {
        let end = offset + phase.steps.len();
        if index < end {
            return phase.steps.get(index - offset);
        }
        offset = end;
    }
    None
}

pub fn flow_bootstrap_steps_total() -> usize {
    FLOW_BOOTSTRAP_PHASES
        .iter()
        .map(|phase| phase.steps.len())
        .sum()
}

fn events_start_bootstrap_status(events: &[String]) -> bool {
    events.iter().any(|event| event == "initialize")
}

fn is_bootstrap_status_event(event: &str) -> bool {
    event == "tools/list"
        || FLOW_BOOTSTRAP_PHASES
            .iter()
            .flat_map(|phase| phase.steps)
            .any(|step| step.event == event)
}

fn events_are_bootstrap_status_events(events: &[String]) -> bool {
    events.iter().all(|event| is_bootstrap_status_event(event))
}

fn advance_bootstrap_progress(
    completed_steps: &mut usize,
    pending_steps: &mut VecDeque<usize>,
    events: &[String],
    direction: FlowDirection,
) {
    match direction {
        FlowDirection::Forward => {
            for event in events {
                let next_index = completed_steps.saturating_add(pending_steps.len());
                let Some(step) = flow_bootstrap_step(next_index) else {
                    break;
                };
                if step.event != event {
                    continue;
                }
                if step.event == "notifications/initialized" {
                    *completed_steps = next_index + 1;
                    continue;
                }
                pending_steps.push_back(next_index);
            }
        }
        FlowDirection::Backward => {
            for event in events {
                let Some(pending_index) = pending_steps.front().copied() else {
                    break;
                };
                let Some(step) = flow_bootstrap_step(pending_index) else {
                    pending_steps.clear();
                    break;
                };
                if step.event == event {
                    pending_steps.pop_front();
                    *completed_steps = pending_index + 1;
                }
            }
        }
    }
}

impl AppState {
    pub fn new(port: u16, workspace_root: String) -> std::io::Result<Self> {
        let config_path = app_config_path()?;
        let migration = migrate_legacy_app_config_if_needed(&config_path)?;
        let mut app = Self::from_config_path(port, workspace_root, config_path.clone())?;
        app.log(
            "INFO",
            format!("MoonDesk config: {}", config_path.to_string_lossy()),
        );
        if let Some(migration) = migration {
            app.log(
                "INFO",
                format!(
                    "Migrated MoonDesk config from legacy Windows HOME path: {}",
                    migration.source.to_string_lossy()
                ),
            );
            if let Some(warning) = migration.cleanup_warning {
                app.log("WARN", warning);
            }
        }
        Ok(app)
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        port: u16,
        workspace_root: String,
        config_path: PathBuf,
    ) -> std::io::Result<Self> {
        Self::from_config_path(port, workspace_root, config_path)
    }

    fn from_config_path(
        port: u16,
        workspace_root: String,
        config_path: PathBuf,
    ) -> std::io::Result<Self> {
        let launch_workspace_root = workspace_root.clone();
        let (config, had_existing_workspace) =
            AppConfig::load_for_app(&config_path, Path::new(&workspace_root))?;
        let ngrok_authtoken = config.ngrok_authtoken.clone();
        let agents_path_mode = config.agents_path_mode;
        let mascot_seed = rand::random::<u64>();
        let mascot = mascot::build_workspace_mascot(mascot_seed);
        let is_returning_user = had_existing_workspace && config.ngrok_domain.is_some();
        let primary_workspace = config.workspaces.first().cloned().ok_or_else(|| {
            std::io::Error::other("config v2 did not provide a primary workspace")
        })?;
        let mcp_slug = primary_workspace.mcp_slug.clone();
        let worker_mcp_slug = config.worker_mcp_slug.clone().ok_or_else(|| {
            std::io::Error::other("config v2 did not provide a generalized Worker MCP slug")
        })?;
        let workspace_root = primary_workspace.root.to_string_lossy().into_owned();
        let workspace_runtimes = config
            .workspaces
            .iter()
            .map(|workspace| (workspace.id.clone(), Arc::new(WorkspaceRuntime::default())))
            .collect::<HashMap<_, _>>();
        let worker_store_path = workers::store_path_for_config(&config_path)?;
        let worker_broker =
            Arc::new(WorkerBroker::open(worker_store_path).map_err(std::io::Error::other)?);
        let managed_chat_store_path = managed_chat::store_path_for_config(&config_path)?;
        let managed_chat_broker = Arc::new(
            ManagedChatBroker::open(managed_chat_store_path).map_err(std::io::Error::other)?,
        );
        let companion_auth = Arc::new(CompanionAuth::open_for_config(&config_path)?);
        let (companion_directory, companion_materialize_error) =
            match companion_install::materialize_for_config(
                &config_path,
                companion_auth.installation_token(),
            ) {
                Ok(install) => (Some(install.directory), None),
                Err(error) => (None, Some(error.to_string())),
            };

        let mut app = Self {
            theme: config.theme,
            mode: config.mode,
            tool_mode: config.tool_mode,
            browser_presentation: config.browser_presentation,
            mcp_slug,
            worker_mcp_slug,
            workspaces: config.workspaces,
            workspace_runtimes,
            connection_progress: HashMap::new(),
            connection_generations: HashMap::new(),
            workspace_mutation_lock: Arc::new(Mutex::new(())),
            ngrok_domain: config.ngrok_domain.clone(),
            ngrok_authtoken,
            agents_path_mode,
            config_dirty: false,
            config_persistence_suspended: false,
            is_returning_user,
            server_running: false,
            ngrok_running: false,
            ngrok_url: None,
            remote_connected: false,
            last_remote_activity_ms: None,
            browser_runtime_running: false,
            port,
            set_moondesk_as_co_author: config.set_moondesk_as_co_author,
            mascot,
            workspace_root,
            next_log_sequence: 0,
            next_command_sequence: 0,
            logs: Vec::new(),
            command_activities: VecDeque::new(),
            flows: Vec::new(),
            flow_bootstrap_progress: HashMap::new(),
            request_count: 0,
            usage_by_model: config.usage_by_model,
            session_usage_totals: UsageTotals::default(),
            command_jobs: CommandJobManager::new(),
            worker_execution_profile: config.worker_execution_profile,
            worker_target_count: config.worker_target_count,
            worker_broker,
            managed_chat_broker,
            companion_auth,
            companion_bridge_port: None,
            companion_directory,
            companion_materialize_error,
            config_path,
            server_handle: None,
            companion_server_handle: None,
            ngrok_task: None,
        };
        match (&app.companion_directory, &app.companion_materialize_error) {
            (Some(directory), _) => app.log(
                "INFO",
                format!(
                    "Worker Companion runtime synchronized at {}",
                    directory.to_string_lossy()
                ),
            ),
            (None, Some(error)) => app.log(
                "WARN",
                format!(
                    "Optional Worker Companion could not be prepared; normal MoonDesk remains available: {error}"
                ),
            ),
            (None, None) => {}
        }
        app.log("INFO", format!("ClippyMoon seed: {mascot_seed:016x}"));
        if !had_existing_workspace {
            app.log(
                "INFO",
                format!(
                    "No saved MoonDesk workspace registry was found; created the initial workspace from launch directory: {launch_workspace_root}"
                ),
            );
        }
        Ok(app)
    }

    pub fn current_theme(&self) -> &'static theme::ThemeDef {
        theme::resolve(&self.theme)
    }

    pub fn mcp_path(&self) -> String {
        format!("/{}/mcp", self.mcp_slug)
    }

    pub fn public_mcp_url(&self) -> Option<String> {
        if self.workspaces.first().is_some_and(|workspace| {
            workspaces::workspace_availability(&workspace.root)
                == workspaces::WorkspaceAvailability::Protected
        }) {
            return None;
        }
        let base = self.ngrok_url.clone().or_else(|| {
            self.ngrok_domain
                .as_ref()
                .map(|domain| format!("https://{domain}"))
        })?;
        Some(format!("{}{}", base.trim_end_matches('/'), self.mcp_path()))
    }

    pub fn worker_mcp_path(&self) -> String {
        format!("/worker/{}/mcp", self.worker_mcp_slug)
    }

    pub fn worker_public_mcp_url(&self) -> Option<String> {
        let base = self.ngrok_url.clone().or_else(|| {
            self.ngrok_domain
                .as_ref()
                .map(|domain| format!("https://{domain}"))
        })?;
        Some(format!(
            "{}{}",
            base.trim_end_matches('/'),
            self.worker_mcp_path()
        ))
    }

    fn recompute_remote_connection_state(&mut self) {
        self.remote_connected = self
            .workspace_runtimes
            .values()
            .any(|runtime| runtime.remote_connected());
        self.last_remote_activity_ms = self
            .workspace_runtimes
            .values()
            .filter_map(|runtime| runtime.last_remote_activity_ms())
            .max()
            .map(u128::from);
    }

    /// Readiness lasts for this workspace's connection, not one HTTP request.
    pub fn workspace_connection_ready(&self, workspace_id: &WorkspaceId) -> bool {
        self.connection_progress.get(workspace_id) == Some(&WorkspaceConnectionProgress::Ready)
    }

    /// Admission tokens prevent requests from an old URL/tunnel generation
    /// from recreating readiness after a reset. A new token is allocated lazily.
    pub fn workspace_connection_generation(
        &mut self,
        workspace_id: &WorkspaceId,
    ) -> Option<uuid::Uuid> {
        if !self.workspace_runtimes.contains_key(workspace_id) {
            return None;
        }
        Some(
            *self
                .connection_generations
                .entry(workspace_id.clone())
                .or_insert_with(uuid::Uuid::new_v4),
        )
    }

    pub fn workspace_connection_is_current(
        &self,
        workspace_id: &WorkspaceId,
        generation: uuid::Uuid,
    ) -> bool {
        self.workspace_runtimes.contains_key(workspace_id)
            && self.connection_generations.get(workspace_id) == Some(&generation)
    }

    fn dismiss_workspace_bootstrap(&mut self, workspace_id: &WorkspaceId) {
        for flow in &mut self.flows {
            if &flow.workspace_id == workspace_id {
                flow.bootstrap_status_active = false;
                flow.bootstrap_status_close_deadline_ms = None;
            }
        }
    }

    fn record_mcp_request_completed(
        &mut self,
        workspace_id: WorkspaceId,
        method: &str,
        successful: bool,
    ) {
        if !successful {
            // A failed handshake must not leave an endless setup overlay.
            if method == "initialize" {
                self.dismiss_workspace_bootstrap(&workspace_id);
            }
            return;
        }
        match method {
            "initialize" => {
                self.connection_progress
                    .entry(workspace_id.clone())
                    .or_insert(WorkspaceConnectionProgress::Initialized);
            }
            "notifications/initialized" => {
                if let Some(progress) = self.connection_progress.get_mut(&workspace_id) {
                    *progress = WorkspaceConnectionProgress::Ready;
                }
            }
            // Clients may reuse a connection or cache the tool catalog.
            "tools/list" | "tools/call" | "ping" => {
                self.connection_progress
                    .insert(workspace_id.clone(), WorkspaceConnectionProgress::Ready);
            }
            _ => {}
        }
        if self.workspace_connection_ready(&workspace_id) {
            if let Some(runtime) = self.workspace_runtimes.get(&workspace_id) {
                runtime.set_remote_connected(true);
            }
            self.recompute_remote_connection_state();
            self.dismiss_workspace_bootstrap(&workspace_id);
        }
    }

    fn reset_workspace_connection_progress(&mut self, workspace_id: &WorkspaceId) {
        self.connection_generations.remove(workspace_id);
        self.connection_progress.remove(workspace_id);
        let flow_ids = self
            .flows
            .iter()
            .filter(|flow| &flow.workspace_id == workspace_id)
            .map(|flow| flow.flow_id.clone())
            .collect::<Vec<_>>();
        for flow_id in flow_ids {
            self.begin_flow_close(&flow_id);
        }
    }

    pub fn clear_remote_connection_state(&mut self) {
        self.connection_generations.clear();
        self.connection_progress.clear();
        self.flow_bootstrap_progress.clear();
        let flow_ids = self
            .flows
            .iter()
            .map(|flow| flow.flow_id.clone())
            .collect::<Vec<_>>();
        for flow_id in flow_ids {
            self.begin_flow_close(&flow_id);
        }
        for runtime in self.workspace_runtimes.values() {
            runtime.set_remote_connected(false);
        }
        self.recompute_remote_connection_state();
    }

    fn purge_workspace_observability(&mut self, workspace_id: &WorkspaceId) {
        self.connection_generations.remove(workspace_id);
        self.connection_progress.remove(workspace_id);
        self.logs
            .retain(|entry| entry.workspace_id.as_ref() != Some(workspace_id));
        self.command_activities
            .retain(|activity| &activity.workspace_id != workspace_id);

        let flow_prefix = format!("{}:", workspace_id.as_str());
        self.flows
            .retain(|flow| !flow.flow_id.starts_with(&flow_prefix));
        self.flow_bootstrap_progress
            .retain(|flow_id, _| !flow_id.starts_with(&flow_prefix));
    }

    pub fn log(&mut self, level: &'static str, message: String) {
        self.log_scoped(None, level, message);
    }

    pub fn log_workspace(
        &mut self,
        workspace_id: WorkspaceId,
        level: &'static str,
        message: String,
    ) {
        self.log_scoped(Some(workspace_id), level, message);
    }

    fn log_scoped(
        &mut self,
        workspace_id: Option<WorkspaceId>,
        level: &'static str,
        message: String,
    ) {
        self.next_log_sequence = self.next_log_sequence.saturating_add(1);
        self.logs.push(LogEntry {
            sequence: self.next_log_sequence,
            workspace_id: workspace_id.clone(),
            time: now_hms(),
            level,
            message,
        });
        let matching = self
            .logs
            .iter()
            .filter(|entry| entry.workspace_id == workspace_id)
            .count();
        if matching > 500
            && let Some(index) = self
                .logs
                .iter()
                .position(|entry| entry.workspace_id == workspace_id)
        {
            self.logs.remove(index);
        }
    }

    fn command_started(
        &mut self,
        workspace_id: WorkspaceId,
        activity_id: String,
        command: String,
        background: bool,
    ) {
        self.next_command_sequence = self.next_command_sequence.saturating_add(1);
        self.command_activities.push_back(CommandActivity {
            sequence: self.next_command_sequence,
            workspace_id: workspace_id.clone(),
            id: activity_id,
            time: now_hms(),
            command,
            background,
            job_id: None,
            state: CommandActivityState::Running,
            exit_code: None,
            preview: None,
        });
        let matching = self
            .command_activities
            .iter()
            .filter(|activity| activity.workspace_id == workspace_id)
            .count();
        if matching > MAX_COMMAND_ACTIVITIES
            && let Some(index) = self
                .command_activities
                .iter()
                .position(|activity| activity.workspace_id == workspace_id)
        {
            self.command_activities.remove(index);
        }
    }

    fn command_bind_job(&mut self, workspace_id: &WorkspaceId, activity_id: &str, job_id: String) {
        let target_index = self.command_activities.iter().position(|activity| {
            &activity.workspace_id == workspace_id && activity.id == activity_id
        });
        let existing_index = self.command_activities.iter().position(|activity| {
            &activity.workspace_id == workspace_id
                && activity.job_id.as_deref() == Some(job_id.as_str())
        });

        if let (Some(target_index), Some(existing_index)) = (target_index, existing_index)
            && target_index != existing_index
        {
            // start_command is retry-deduplicated by the command manager. If
            // the same job is returned to a retried MCP request, keep one
            // visual command entry instead of showing a duplicate execution.
            self.command_activities.remove(target_index);
            return;
        }

        if let Some(activity) =
            self.command_activities.iter_mut().rev().find(|activity| {
                &activity.workspace_id == workspace_id && activity.id == activity_id
            })
        {
            activity.job_id = Some(job_id);
        }
    }

    fn command_update(
        &mut self,
        workspace_id: &WorkspaceId,
        activity_id: Option<&str>,
        job_id: Option<&str>,
        state: CommandActivityState,
        exit_code: Option<i32>,
        preview: Option<String>,
    ) {
        let activity = self.command_activities.iter_mut().rev().find(|activity| {
            &activity.workspace_id == workspace_id
                && (activity_id.is_some_and(|id| activity.id == id)
                    || job_id.is_some_and(|id| activity.job_id.as_deref() == Some(id)))
        });
        let Some(activity) = activity else {
            return;
        };
        activity.state = state;
        activity.exit_code = exit_code;
        if preview.as_deref().is_some_and(|text| !text.is_empty()) {
            activity.preview = preview;
        }
    }

    fn app_config(&self) -> AppConfig {
        AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            ngrok_authtoken: self.ngrok_authtoken.clone(),
            mcp_slug: None,
            workspaces: self.workspaces.clone(),
            worker_mcp_slug: Some(self.worker_mcp_slug.clone()),
            ngrok_domain: self.ngrok_domain.clone(),
            agents_path_mode: self.agents_path_mode,
            set_moondesk_as_co_author: self.set_moondesk_as_co_author,
            theme: self.theme.clone(),
            mode: self.mode,
            tool_mode: self.tool_mode,
            browser_presentation: self.browser_presentation,
            worker_execution_profile: self.worker_execution_profile.clone(),
            worker_target_count: self.worker_target_count,
            usage_by_model: self.usage_by_model.clone(),
        }
        .normalized()
    }

    fn app_config_with_workspaces(&self, workspaces: Vec<WorkspaceConfig>) -> AppConfig {
        let mut config = self.app_config();
        config.workspaces = workspaces;
        config
    }

    fn sync_primary_workspace_compatibility_fields(&mut self) {
        if let Some(primary) = self.workspaces.first() {
            self.mcp_slug = primary.mcp_slug.clone();
            self.workspace_root = primary.root.to_string_lossy().into_owned();
        }
    }

    fn workspace_registry_snapshot(
        &self,
        workspaces: Vec<WorkspaceConfig>,
    ) -> (AppConfig, PathBuf) {
        (
            self.app_config_with_workspaces(workspaces),
            self.config_path.clone(),
        )
    }

    pub fn ngrok_authtoken(&self) -> Option<&str> {
        self.ngrok_authtoken.as_deref()
    }

    pub fn set_ngrok_authtoken(&mut self, token: Option<String>) {
        self.ngrok_authtoken = token
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.config_dirty = true;
    }

    pub fn set_ngrok_domain(&mut self, domain: Option<String>) {
        self.ngrok_domain = domain;
        self.config_dirty = true;
    }

    pub fn mark_config_dirty(&mut self) {
        self.config_dirty = true;
    }

    #[cfg(test)]
    pub fn persist_state(&self) -> std::io::Result<()> {
        self.app_config().save_to_path(&self.config_path)
    }

    fn take_config_snapshot(&mut self, force: bool) -> Option<(AppConfig, PathBuf)> {
        if !force && !self.config_dirty {
            return None;
        }
        self.config_dirty = false;
        Some((self.app_config(), self.config_path.clone()))
    }

    pub fn all_time_usage_totals(&self) -> UsageTotals {
        let mut totals = UsageTotals::default();
        for usage in self.usage_by_model.values() {
            totals.merge(usage);
        }
        totals
    }

    pub fn record_turn_usage(&mut self, tool_input_tokens: u64, tool_output_tokens: u64) {
        self.usage_by_model
            .entry(CURRENT_USAGE_BUCKET.to_string())
            .or_default()
            .accumulate(tool_input_tokens, tool_output_tokens, 1);
        self.session_usage_totals
            .accumulate(tool_input_tokens, tool_output_tokens, 1);
        self.config_dirty = true;
    }

    pub fn apply_server_ui_event(&mut self, event: ServerUiEvent) {
        // Server events are delivered asynchronously. A workspace can be removed
        // after an event was queued but before the TUI drains it; never let those
        // late events recreate logs/flows/command history for a deleted workspace.
        let event_workspace_id = match &event {
            ServerUiEvent::IncrementRequestCount { workspace_id }
            | ServerUiEvent::SetRemoteConnected { workspace_id, .. }
            | ServerUiEvent::McpRequestCompleted { workspace_id, .. }
            | ServerUiEvent::RecordFlow { workspace_id, .. }
            | ServerUiEvent::CommandStarted { workspace_id, .. }
            | ServerUiEvent::CommandBoundToJob { workspace_id, .. }
            | ServerUiEvent::CommandUpdated { workspace_id, .. } => Some(workspace_id),
            ServerUiEvent::Log { workspace_id, .. } => workspace_id.as_ref(),
        };
        if event_workspace_id
            .is_some_and(|workspace_id| !self.workspace_runtimes.contains_key(workspace_id))
        {
            return;
        }

        match event {
            ServerUiEvent::IncrementRequestCount { workspace_id } => {
                self.request_count = self.request_count.saturating_add(1);
                if let Some(runtime) = self.workspace_runtimes.get(&workspace_id) {
                    runtime.mark_remote_activity(now_unix_millis().min(u64::MAX as u128) as u64);
                }
            }
            ServerUiEvent::SetRemoteConnected {
                workspace_id,
                connected,
            } => {
                if let Some(runtime) = self.workspace_runtimes.get(&workspace_id) {
                    runtime.set_remote_connected(connected);
                }
                if !connected {
                    self.reset_workspace_connection_progress(&workspace_id);
                }
                self.recompute_remote_connection_state();
            }
            ServerUiEvent::McpRequestCompleted {
                workspace_id,
                method,
                successful,
            } => self.record_mcp_request_completed(workspace_id, &method, successful),
            ServerUiEvent::RecordFlow {
                workspace_id,
                flow_id,
                events,
                direction,
            } => {
                let flow_id = format!("{}:{flow_id}", workspace_id.as_str());
                self.record_flow_scoped(workspace_id, &flow_id, &events, direction);
            }
            ServerUiEvent::CommandStarted {
                workspace_id,
                activity_id,
                command,
                background,
            } => {
                self.command_started(workspace_id, activity_id, command, background);
            }
            ServerUiEvent::CommandBoundToJob {
                workspace_id,
                activity_id,
                job_id,
            } => {
                self.command_bind_job(&workspace_id, &activity_id, job_id);
            }
            ServerUiEvent::CommandUpdated {
                workspace_id,
                activity_id,
                job_id,
                state,
                exit_code,
                preview,
            } => {
                self.command_update(
                    &workspace_id,
                    activity_id.as_deref(),
                    job_id.as_deref(),
                    state,
                    exit_code,
                    preview,
                );
            }
            ServerUiEvent::Log {
                workspace_id,
                level,
                message,
            } => match workspace_id {
                Some(workspace_id) => self.log_workspace(workspace_id, level, message),
                None => self.log(level, message),
            },
        }
    }

    #[cfg(test)]
    fn record_flow(&mut self, flow_id: &str, events: &[String], direction: FlowDirection) {
        let workspace_id = self.workspaces[0].id.clone();
        self.record_flow_scoped(workspace_id, flow_id, events, direction);
    }

    fn record_flow_scoped(
        &mut self,
        workspace_id: WorkspaceId,
        flow_id: &str,
        events: &[String],
        direction: FlowDirection,
    ) {
        if events.is_empty() {
            return;
        }
        let now_ms = now_unix_millis();
        self.last_remote_activity_ms = Some(now_ms);
        self.remote_connected = true;
        let step_ms = derive_flow_step_ms();
        let mut bootstrap = self
            .flow_bootstrap_progress
            .get(flow_id)
            .cloned()
            .unwrap_or_default();
        let ready = self.workspace_connection_ready(&workspace_id);
        let starts_bootstrap_status =
            !ready && direction == FlowDirection::Forward && events_start_bootstrap_status(events);
        let only_bootstrap_status_events = events_are_bootstrap_status_events(events);

        if let Some(idx) = self.flows.iter().position(|flow| flow.flow_id == flow_id) {
            let mut flow = self.flows.remove(idx);
            if starts_bootstrap_status {
                flow.bootstrap_status_active = true;
            } else if flow.bootstrap_status_active && (ready || !only_bootstrap_status_events) {
                flow.bootstrap_status_active = false;
                flow.bootstrap_status_close_deadline_ms = None;
            }
            flow.events.extend(events.iter().cloned());
            if flow.events.len() > 12 {
                let drop_n = flow.events.len() - 12;
                flow.events.drain(0..drop_n);
            }
            flow.bootstrap_completed_steps = bootstrap.completed_steps;
            flow.bootstrap_pending_steps = bootstrap.pending_steps.clone();
            advance_bootstrap_progress(
                &mut flow.bootstrap_completed_steps,
                &mut flow.bootstrap_pending_steps,
                events,
                direction,
            );
            bootstrap.completed_steps = flow.bootstrap_completed_steps;
            bootstrap.pending_steps = flow.bootstrap_pending_steps.clone();
            self.flow_bootstrap_progress
                .insert(flow_id.to_string(), bootstrap);
            flow.closing_started_ms = None;
            flow.closing_step_ms = 0;
            let bootstrap_incomplete = flow.bootstrap_completed_steps
                < flow_bootstrap_steps_total()
                || !flow.bootstrap_pending_steps.is_empty();
            if flow.bootstrap_status_active && bootstrap_incomplete {
                flow.bootstrap_status_close_deadline_ms
                    .get_or_insert(now_ms + FLOW_BOOTSTRAP_STATUS_TIMEOUT_MS);
            } else {
                flow.bootstrap_status_close_deadline_ms = None;
            }
            flow.last_direction = direction;
            enqueue_flow_segment(&mut flow.anim_queue, direction, now_ms, step_ms);
            self.flows.insert(0, flow);
            return;
        }

        let mut trimmed = events.to_vec();
        if trimmed.len() > 12 {
            trimmed = trimmed[trimmed.len() - 12..].to_vec();
        }
        self.flows.insert(
            0,
            FlowLane {
                workspace_id,
                flow_id: flow_id.to_string(),
                short_id: short_flow_id(flow_id),
                events: trimmed,
                bootstrap_status_active: starts_bootstrap_status,
                bootstrap_completed_steps: bootstrap.completed_steps,
                bootstrap_pending_steps: bootstrap.pending_steps.clone(),
                bootstrap_status_close_deadline_ms: starts_bootstrap_status
                    .then_some(now_ms + FLOW_BOOTSTRAP_STATUS_TIMEOUT_MS),
                anim_queue: VecDeque::new(),
                last_direction: direction,
                closing_started_ms: None,
                closing_step_ms: 0,
            },
        );
        if let Some(flow) = self.flows.first_mut() {
            advance_bootstrap_progress(
                &mut flow.bootstrap_completed_steps,
                &mut flow.bootstrap_pending_steps,
                events,
                direction,
            );
            bootstrap.completed_steps = flow.bootstrap_completed_steps;
            bootstrap.pending_steps = flow.bootstrap_pending_steps.clone();
            self.flow_bootstrap_progress
                .insert(flow_id.to_string(), bootstrap);
            enqueue_flow_segment(&mut flow.anim_queue, direction, now_ms, step_ms);
        }
    }

    pub fn begin_flow_close(&mut self, flow_id: &str) {
        let now_ms = now_unix_millis();
        self.flow_bootstrap_progress.remove(flow_id);
        if let Some(flow) = self.flows.iter_mut().find(|flow| flow.flow_id == flow_id)
            && flow.closing_started_ms.is_none()
        {
            flow.closing_started_ms = Some(now_ms);
            flow.closing_step_ms = flow
                .anim_queue
                .back()
                .map(|seg| seg.step_ms.max(1))
                .unwrap_or_else(derive_flow_step_ms);
            flow.anim_queue.clear();
            flow.bootstrap_completed_steps = 0;
            flow.bootstrap_pending_steps.clear();
            flow.bootstrap_status_active = false;
            flow.bootstrap_status_close_deadline_ms = None;
        }
    }

    pub fn prune_closed_flows(&mut self) {
        let now_ms = now_unix_millis();
        let bootstrap_steps_total = flow_bootstrap_steps_total();

        for flow in &mut self.flows {
            prune_finished_segments(&mut flow.anim_queue, now_ms);
            if !flow.bootstrap_status_active {
                flow.bootstrap_status_close_deadline_ms = None;
                continue;
            }
            let bootstrap_complete = flow.bootstrap_completed_steps >= bootstrap_steps_total
                && flow.bootstrap_pending_steps.is_empty();
            if flow.closing_started_ms.is_none() && bootstrap_complete {
                if flow.anim_queue.is_empty() {
                    match flow.bootstrap_status_close_deadline_ms {
                        Some(deadline) if now_ms >= deadline => {
                            flow.bootstrap_status_active = false;
                            flow.bootstrap_status_close_deadline_ms = None;
                        }
                        Some(_) => {}
                        None => {
                            flow.bootstrap_status_close_deadline_ms =
                                Some(now_ms + FLOW_BOOTSTRAP_STATUS_CLOSE_DELAY_MS);
                        }
                    }
                } else {
                    flow.bootstrap_status_close_deadline_ms = None;
                }
            } else {
                let deadline = flow
                    .bootstrap_status_close_deadline_ms
                    .get_or_insert(now_ms + FLOW_BOOTSTRAP_STATUS_TIMEOUT_MS);
                if now_ms >= *deadline {
                    flow.bootstrap_status_active = false;
                    flow.bootstrap_status_close_deadline_ms = None;
                }
            }
        }
        self.flows.retain(|flow| {
            let Some(closing_started_ms) = flow.closing_started_ms else {
                return true;
            };
            let step_ms = flow.closing_step_ms.max(1) as u128;
            let ttl_ms = (FLOW_LINK_CELLS * FLOW_CLOSE_PRUNE_MULTIPLIER) as u128 * step_ms;
            now_ms.saturating_sub(closing_started_ms) < ttl_ms
        });
    }
}

async fn owned_config_operation<T, F, Fut>(
    state: &SharedState,
    operation: F,
) -> Result<T, tokio::task::JoinError>
where
    T: Send + 'static,
    F: FnOnce(SharedState) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = T> + Send + 'static,
{
    let mutation_lock = { state.lock().await.workspace_mutation_lock.clone() };
    // Acquire ownership before spawning: a final flush cannot overtake a
    // cancelled caller whose transaction has already started.
    let guard = mutation_lock.lock_owned().await;
    let state = state.clone();
    tokio::spawn(async move {
        let _guard = guard;
        operation(state).await
    })
    .await
}

async fn persist_workspace_registry(config: AppConfig, path: PathBuf) -> Result<(), String> {
    persist_workspace_registry_with_commit_hook(config, path, || {}).await
}

async fn persist_workspace_registry_with_commit_hook<F>(
    config: AppConfig,
    path: PathBuf,
    before_commit: F,
) -> Result<(), String>
where
    F: FnOnce() + Send + 'static,
{
    match tokio::task::spawn_blocking(move || {
        before_commit();
        config.save_to_path(&path)
    })
    .await
    {
        Ok(result) => {
            result.map_err(|error| format!("failed to persist workspace registry: {error}"))
        }
        Err(error) => Err(format!(
            "workspace registry persistence task failed: {error}"
        )),
    }
}

async fn validate_workspace_registry_off_thread(
    workspaces: Vec<WorkspaceConfig>,
) -> Result<Vec<WorkspaceConfig>, String> {
    tokio::task::spawn_blocking(move || {
        workspaces::validate_workspace_registry(&workspaces)?;
        Ok(workspaces)
    })
    .await
    .map_err(|error| format!("workspace registry validation task failed: {error}"))?
}

async fn build_workspace_config_off_thread(
    name: String,
    root: PathBuf,
    slug: String,
) -> Result<WorkspaceConfig, String> {
    tokio::task::spawn_blocking(move || WorkspaceConfig::new(name, root, slug))
        .await
        .map_err(|error| format!("workspace path validation task failed: {error}"))?
}

fn unique_workspace_slug(workspaces: &[WorkspaceConfig]) -> Result<String, String> {
    for _ in 0..64 {
        let candidate = workspaces::generate_mcp_slug();
        if workspaces
            .iter()
            .all(|workspace| workspace.mcp_slug != candidate)
        {
            return Ok(candidate);
        }
    }
    Err("failed to generate a unique workspace MCP slug".to_string())
}

#[derive(Debug)]
pub enum AddWorkspaceError {
    Validation(String),
    Persistence(String),
}

impl std::fmt::Display for AddWorkspaceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Validation(message) | Self::Persistence(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for AddWorkspaceError {}

pub async fn add_workspace(
    state: &SharedState,
    name: String,
    root: PathBuf,
) -> Result<WorkspaceConfig, AddWorkspaceError> {
    owned_config_operation(state, move |state| async move {
        add_workspace_owned(&state, name, root).await
    })
    .await
    .map_err(|error| {
        AddWorkspaceError::Persistence(format!("workspace mutation task failed: {error}"))
    })?
}

async fn add_workspace_owned(
    state: &SharedState,
    name: String,
    root: PathBuf,
) -> Result<WorkspaceConfig, AddWorkspaceError> {
    let (slug, mut proposed) = {
        let app = state.lock().await;
        (
            unique_workspace_slug(&app.workspaces).map_err(AddWorkspaceError::Validation)?,
            app.workspaces.clone(),
        )
    };

    // Canonicalization and overlap validation can touch the filesystem. Keep that
    // work off the async AppState mutex so requests for other workspaces continue.
    let workspace = build_workspace_config_off_thread(name, root, slug)
        .await
        .map_err(AddWorkspaceError::Validation)?;
    proposed.push(workspace.clone());
    let proposed = validate_workspace_registry_off_thread(proposed)
        .await
        .map_err(AddWorkspaceError::Validation)?;
    let (config, path) = {
        let app = state.lock().await;
        app.workspace_registry_snapshot(proposed.clone())
    };

    persist_workspace_registry(config, path)
        .await
        .map_err(AddWorkspaceError::Persistence)?;

    let mut app = state.lock().await;
    app.workspaces = proposed;
    app.workspace_runtimes
        .insert(workspace.id.clone(), Arc::new(WorkspaceRuntime::default()));
    app.sync_primary_workspace_compatibility_fields();
    app.config_dirty = true;
    Ok(workspace)
}

pub async fn rename_workspace(
    state: &SharedState,
    workspace_id: &WorkspaceId,
    name: String,
) -> Result<(), String> {
    let workspace_id = workspace_id.clone();
    owned_config_operation(state, move |state| async move {
        rename_workspace_owned(&state, &workspace_id, name).await
    })
    .await
    .map_err(|error| format!("workspace mutation task failed: {error}"))?
}

async fn rename_workspace_owned(
    state: &SharedState,
    workspace_id: &WorkspaceId,
    name: String,
) -> Result<(), String> {
    let normalized = workspaces::normalize_workspace_name(&name)?;
    let mut proposed = { state.lock().await.workspaces.clone() };
    let workspace = proposed
        .iter_mut()
        .find(|workspace| &workspace.id == workspace_id)
        .ok_or_else(|| "workspace not found".to_string())?;
    workspace.name = normalized;
    let proposed = validate_workspace_registry_off_thread(proposed).await?;
    let (config, path) = {
        let app = state.lock().await;
        app.workspace_registry_snapshot(proposed.clone())
    };

    persist_workspace_registry(config, path).await?;

    let mut app = state.lock().await;
    app.workspaces = proposed;
    app.sync_primary_workspace_compatibility_fields();
    app.config_dirty = true;
    Ok(())
}

pub async fn rotate_workspace_secret(
    state: &SharedState,
    workspace_id: &WorkspaceId,
) -> Result<String, String> {
    rotate_workspace_secret_with_commit_hook(state, workspace_id, || {}).await
}

async fn rotate_workspace_secret_with_commit_hook<F>(
    state: &SharedState,
    workspace_id: &WorkspaceId,
    before_commit: F,
) -> Result<String, String>
where
    F: FnOnce() + Send + 'static,
{
    let workspace_id = workspace_id.clone();
    owned_config_operation(state, move |state| async move {
        rotate_workspace_secret_owned(&state, &workspace_id, before_commit).await
    })
    .await
    .map_err(|error| format!("workspace rotation task failed: {error}"))?
}

async fn rotate_workspace_secret_owned<F>(
    state: &SharedState,
    workspace_id: &WorkspaceId,
    before_commit: F,
) -> Result<String, String>
where
    F: FnOnce() + Send + 'static,
{
    let (slug, mut proposed) = {
        let app = state.lock().await;
        (
            unique_workspace_slug(&app.workspaces)?,
            app.workspaces.clone(),
        )
    };
    let workspace = proposed
        .iter_mut()
        .find(|workspace| &workspace.id == workspace_id)
        .ok_or_else(|| "workspace not found".to_string())?;
    workspace.mcp_slug = slug.clone();
    let proposed = validate_workspace_registry_off_thread(proposed).await?;
    let (config, path) = {
        let app = state.lock().await;
        app.workspace_registry_snapshot(proposed.clone())
    };

    persist_workspace_registry_with_commit_hook(config, path, before_commit).await?;

    let mut app = state.lock().await;
    app.workspaces = proposed;
    app.apply_server_ui_event(ServerUiEvent::SetRemoteConnected {
        workspace_id: workspace_id.clone(),
        connected: false,
    });
    app.sync_primary_workspace_compatibility_fields();
    app.config_dirty = true;
    Ok(slug)
}

pub async fn replace_final_workspace(
    state: &SharedState,
    workspace_id: &WorkspaceId,
    name: String,
    root: PathBuf,
) -> Result<WorkspaceConfig, String> {
    replace_final_workspace_with_commit_hook(state, workspace_id, name, root, || {}).await
}

async fn replace_final_workspace_with_commit_hook<F>(
    state: &SharedState,
    workspace_id: &WorkspaceId,
    name: String,
    root: PathBuf,
    before_commit: F,
) -> Result<WorkspaceConfig, String>
where
    F: FnOnce() + Send + 'static,
{
    let workspace_id = workspace_id.clone();
    // The caller retains this sender while awaiting the owned operation. Dropping
    // that caller cancels only the reversible drain before persistence begins.
    let (caller_lifetime, caller_cancelled) = tokio::sync::oneshot::channel::<()>();
    let result = owned_config_operation(state, move |state| async move {
        replace_final_workspace_owned(
            &state,
            &workspace_id,
            name,
            root,
            caller_cancelled,
            before_commit,
        )
        .await
    })
    .await;
    drop(caller_lifetime);
    result.map_err(|error| format!("workspace replacement task failed: {error}"))?
}

async fn replace_final_workspace_owned<F>(
    state: &SharedState,
    workspace_id: &WorkspaceId,
    name: String,
    root: PathBuf,
    caller_cancelled: tokio::sync::oneshot::Receiver<()>,
    before_commit: F,
) -> Result<WorkspaceConfig, String>
where
    F: FnOnce() + Send + 'static,
{
    let (existing_root, slug) = {
        let app = state.lock().await;
        if app.workspaces.len() != 1 {
            return Err(
                "final workspace replacement requires exactly one registered workspace".to_string(),
            );
        }
        let workspace = app
            .workspaces
            .iter()
            .find(|workspace| &workspace.id == workspace_id)
            .ok_or_else(|| "workspace not found".to_string())?;
        (
            workspace.root.clone(),
            unique_workspace_slug(&app.workspaces)?,
        )
    };

    let replacement = build_workspace_config_off_thread(name, root, slug).await?;
    if workspaces::workspace_roots_are_same(&existing_root, &replacement.root) {
        return Err("replacement workspace must use a different folder".to_string());
    }
    let proposed = vec![replacement.clone()];
    retire_workspace_owned(
        state,
        workspace_id,
        caller_cancelled,
        proposed,
        Some(replacement.id.clone()),
        "workspace replacement",
        before_commit,
    )
    .await?;
    Ok(replacement)
}

pub async fn remove_workspace(
    state: &SharedState,
    workspace_id: &WorkspaceId,
) -> Result<(), String> {
    remove_workspace_with_commit_hook(state, workspace_id, || {}).await
}

async fn remove_workspace_with_commit_hook<F>(
    state: &SharedState,
    workspace_id: &WorkspaceId,
    before_commit: F,
) -> Result<(), String>
where
    F: FnOnce() + Send + 'static,
{
    let workspace_id = workspace_id.clone();
    // The caller retains this sender while awaiting the owned operation. Dropping
    // that caller (including TERM/HUP shutdown) cancels only reversible draining.
    let (caller_lifetime, caller_cancelled) = tokio::sync::oneshot::channel::<()>();
    let result = owned_config_operation(state, move |state| async move {
        remove_workspace_owned(&state, &workspace_id, caller_cancelled, before_commit).await
    })
    .await;
    drop(caller_lifetime);
    result.map_err(|error| format!("workspace removal task failed: {error}"))?
}

async fn remove_workspace_owned<F>(
    state: &SharedState,
    workspace_id: &WorkspaceId,
    caller_cancelled: tokio::sync::oneshot::Receiver<()>,
    before_commit: F,
) -> Result<(), String>
where
    F: FnOnce() + Send + 'static,
{
    let proposed = {
        let app = state.lock().await;
        if app.workspaces.len() <= 1 {
            return Err("cannot remove the final workspace".to_string());
        }
        if !app
            .workspaces
            .iter()
            .any(|workspace| &workspace.id == workspace_id)
        {
            return Err("workspace not found".to_string());
        }
        app.workspaces
            .iter()
            .filter(|workspace| &workspace.id != workspace_id)
            .cloned()
            .collect::<Vec<_>>()
    };
    retire_workspace_owned(
        state,
        workspace_id,
        caller_cancelled,
        proposed,
        None,
        "workspace removal",
        before_commit,
    )
    .await
}

async fn retire_workspace_owned<F>(
    state: &SharedState,
    workspace_id: &WorkspaceId,
    mut caller_cancelled: tokio::sync::oneshot::Receiver<()>,
    proposed: Vec<WorkspaceConfig>,
    replacement_runtime_id: Option<WorkspaceId>,
    operation_label: &'static str,
    before_commit: F,
) -> Result<(), String>
where
    F: FnOnce() + Send + 'static,
{
    let (runtime, command_jobs, worker_broker, managed_chat_broker) = {
        let app = state.lock().await;
        let runtime = app
            .workspace_runtimes
            .get(workspace_id)
            .cloned()
            .ok_or_else(|| "workspace runtime not found".to_string())?;
        (
            runtime,
            app.command_jobs.clone(),
            app.worker_broker.clone(),
            app.managed_chat_broker.clone(),
        )
    };
    let proposed = validate_workspace_registry_off_thread(proposed).await?;
    if let Some(replacement_id) = replacement_runtime_id.as_ref()
        && (replacement_id == workspace_id
            || !proposed
                .iter()
                .any(|workspace| &workspace.id == replacement_id))
    {
        return Err("replacement workspace runtime does not match the proposed registry".into());
    }
    let workspace_outcome = if replacement_runtime_id.is_some() {
        "replaced"
    } else {
        "removed"
    };
    let (config, path) = {
        let app = state.lock().await;
        app.workspace_registry_snapshot(proposed.clone())
    };

    // Preparation is reversible: block new background jobs, then stop admitting
    // new HTTP requests. Existing foreground/file operations keep their leases
    // and are allowed to finish without killing already-running background jobs.
    command_jobs.begin_workspace_removal(workspace_id).await?;
    runtime.revoke();
    let cancellation_error = format!(
        "{operation_label} was cancelled before persistence and the workspace was re-enabled"
    );
    let drain_error = tokio::select! {
        biased;
        _ = &mut caller_cancelled => Some(cancellation_error.clone()),
        result = tokio::time::timeout(WORKSPACE_DRAIN_TIMEOUT, runtime.wait_for_drain()) => {
            result.err().map(|_| format!(
                "timed out after {} seconds waiting for in-flight workspace requests to finish; {operation_label} was aborted and the workspace was re-enabled",
                WORKSPACE_DRAIN_TIMEOUT.as_secs()
            ))
        }
    };
    if let Some(error) = drain_error {
        // Rollback remains owned until both admission gates are restored, so a
        // shutdown flush cannot overtake an abandoned retirement's cleanup.
        command_jobs.abort_workspace_removal(workspace_id).await;
        runtime.enable();
        return Err(error);
    }

    // Serialize registry publication with Companion redemption and Send
    // authorization. While this gate is held, the old workspace can still be
    // present in memory, but no browser-side command can gain new authority.
    // Waiting for the gate remains reversible and caller-cancellable.
    let worker_lifecycle_guard = tokio::select! {
        biased;
        _ = &mut caller_cancelled => None,
        guard = workers::WORKER_LIFECYCLE_LOCK.lock() => Some(guard),
    };
    let Some(worker_lifecycle_guard) = worker_lifecycle_guard else {
        command_jobs.abort_workspace_removal(workspace_id).await;
        runtime.enable();
        return Err(cancellation_error);
    };
    // Cancellation can race lifecycle-gate acquisition. Check once more before
    // entering persistence, with no intervening await on success.
    if !matches!(
        caller_cancelled.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ) {
        command_jobs.abort_workspace_removal(workspace_id).await;
        runtime.enable();
        return Err(cancellation_error);
    }

    // Once persistence is entered, ignore caller cancellation and retain both
    // mutation guards through durable commit and in-memory publication. No
    // irreversible job cancellation happens until the registry change is
    // durable. A persistence failure therefore restores normal request/job
    // admission without changing the workspace's running commands.
    if let Err(error) =
        persist_workspace_registry_with_commit_hook(config, path, before_commit).await
    {
        command_jobs.abort_workspace_removal(workspace_id).await;
        runtime.enable();
        return Err(format!(
            "{error}; {operation_label} was not persisted and the workspace was re-enabled"
        ));
    }

    // Publish the durable registry while Companion dispatch is still fenced.
    // From this point forward the active-workspace filter independently rejects
    // stale commands even if their best-effort store cleanup must be retried.
    {
        let mut app = state.lock().await;
        app.workspaces = proposed;
        app.workspace_runtimes.remove(workspace_id);
        if let Some(replacement_id) = replacement_runtime_id.clone() {
            app.workspace_runtimes
                .insert(replacement_id, Arc::new(WorkspaceRuntime::default()));
        }
        app.purge_workspace_observability(workspace_id);
        app.recompute_remote_connection_state();
        app.sync_primary_workspace_compatibility_fields();
        app.config_dirty = true;
    }
    drop(worker_lifecycle_guard);

    // Persistence and publication are committed at this point, so irreversible
    // cancellation and retained-output cleanup are now safe. Release the global
    // worker gate before potentially slow process cleanup; the active registry
    // remains the authorization fence. The command closing marker stays installed
    // until purge succeeds, preventing stale callers from creating orphaned jobs.
    let cleanup_error = command_jobs
        .finalize_workspace_removal(workspace_id)
        .await
        .err();
    let worker_cleanup_error = worker_broker.purge_workspace(workspace_id).await.err();
    let managed_chat_cleanup_error = managed_chat_broker
        .purge_workspace(workspace_id)
        .await
        .err();

    if let Some(initial_error) = cleanup_error {
        // The old workspace is already durably retired at this point. Keep its
        // command closing marker installed and retry cleanup without blocking the
        // workspace manager; runners that needed a little longer to terminate can
        // then be purged instead of leaking retained state until the host exits.
        let retry_state = state.clone();
        let retry_jobs = command_jobs.clone();
        let retry_workspace_id = workspace_id.clone();
        tokio::spawn(async move {
            let mut last_error = initial_error;
            for attempt in 1..=WORKSPACE_CLEANUP_RETRY_ATTEMPTS {
                tokio::time::sleep(WORKSPACE_CLEANUP_RETRY_DELAY).await;
                match retry_jobs
                    .finalize_workspace_removal(&retry_workspace_id)
                    .await
                {
                    Ok(()) => {
                        retry_state.lock().await.log(
                            "INFO",
                            format!(
                                "Finished deferred command cleanup for {workspace_outcome} workspace after {attempt} retry attempt(s)"
                            ),
                        );
                        return;
                    }
                    Err(error) => last_error = error,
                }
            }
            retry_state.lock().await.log(
                "WARN",
                format!(
                    "Workspace was {workspace_outcome}, but command cleanup is still incomplete after {WORKSPACE_CLEANUP_RETRY_ATTEMPTS} retries: {last_error}"
                ),
            );
        });
    }

    if worker_cleanup_error.is_some() || managed_chat_cleanup_error.is_some() {
        let retry_state = state.clone();
        let retry_worker_broker = worker_broker.clone();
        let retry_managed_chat_broker = managed_chat_broker.clone();
        let retry_workspace_id = workspace_id.clone();
        tokio::spawn(async move {
            let mut worker_error = worker_cleanup_error.map(|error| error.to_string());
            let mut managed_chat_error = managed_chat_cleanup_error.map(|error| error.to_string());
            for attempt in 1..=WORKSPACE_CLEANUP_RETRY_ATTEMPTS {
                tokio::time::sleep(WORKSPACE_CLEANUP_RETRY_DELAY).await;
                if worker_error.is_some() {
                    worker_error = retry_worker_broker
                        .purge_workspace(&retry_workspace_id)
                        .await
                        .err()
                        .map(|error| error.to_string());
                }
                if managed_chat_error.is_some() {
                    managed_chat_error = retry_managed_chat_broker
                        .purge_workspace(&retry_workspace_id)
                        .await
                        .err()
                        .map(|error| error.to_string());
                }
                if worker_error.is_none() && managed_chat_error.is_none() {
                    retry_state.lock().await.log(
                        "INFO",
                        format!(
                            "Finished deferred worker-state cleanup for {workspace_outcome} workspace after {attempt} retry attempt(s)"
                        ),
                    );
                    return;
                }
            }
            let worker_detail = worker_error.as_deref().unwrap_or("clean");
            let managed_detail = managed_chat_error.as_deref().unwrap_or("clean");
            retry_state.lock().await.log(
                "WARN",
                format!(
                    "Workspace was {workspace_outcome}, but worker-state cleanup is still incomplete after {WORKSPACE_CLEANUP_RETRY_ATTEMPTS} retries (workers: {worker_detail}; managed chats: {managed_detail})"
                ),
            );
        });
    }
    Ok(())
}

pub async fn flush_config(state: &SharedState, force: bool) -> std::io::Result<bool> {
    flush_config_with_commit_hook(state, force, || {}).await
}

async fn flush_config_with_commit_hook<F>(
    state: &SharedState,
    force: bool,
    before_commit: F,
) -> std::io::Result<bool>
where
    F: FnOnce() + Send + 'static,
{
    owned_config_operation(state, move |state| async move {
        flush_config_owned(&state, force, before_commit).await
    })
    .await
    .map_err(|error| std::io::Error::other(format!("config operation task failed: {error}")))?
}

async fn flush_config_owned<F>(
    state: &SharedState,
    force: bool,
    before_commit: F,
) -> std::io::Result<bool>
where
    F: FnOnce() + Send + 'static,
{
    // Serialize generic settings/usage flushes with workspace registry mutations.
    // Otherwise an older snapshot could finish after a secret/root update and
    // overwrite the newly persisted workspace registry.
    let config_missing = if force {
        false
    } else {
        let config_path = { state.lock().await.config_path.clone() };
        match fs::metadata(&config_path) {
            Ok(metadata) if metadata.is_file() => false,
            Ok(_) => {
                return Err(std::io::Error::other(format!(
                    "MoonDesk config path is not a regular file: {}",
                    config_path.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(error),
        }
    };
    let snapshot = {
        let mut app = state.lock().await;
        if config_missing {
            app.config_dirty = false;
            if !app.config_persistence_suspended {
                let path = app.config_path.to_string_lossy().into_owned();
                app.config_persistence_suspended = true;
                app.log(
                    "WARN",
                    format!(
                        "MoonDesk config was removed while running; automatic persistence is paused and will not recreate it: {path}"
                    ),
                );
            }
            None
        } else {
            app.take_config_snapshot(force)
        }
    };
    let Some((config, path)) = snapshot else {
        return Ok(false);
    };

    let write_result = match tokio::task::spawn_blocking(move || {
        if force {
            before_commit();
            config.save_to_path(&path)?;
            Ok(true)
        } else {
            config.save_to_path_if_present(&path, before_commit)
        }
    })
    .await
    {
        Ok(result) => result,
        Err(error) => {
            state.lock().await.config_dirty = true;
            return Err(std::io::Error::other(format!(
                "config persistence task failed: {error}"
            )));
        }
    };
    let committed = match write_result {
        Ok(committed) => committed,
        Err(error) => {
            state.lock().await.config_dirty = true;
            return Err(error);
        }
    };
    if !committed {
        let mut app = state.lock().await;
        app.config_dirty = false;
        if !app.config_persistence_suspended {
            let path = app.config_path.to_string_lossy().into_owned();
            app.config_persistence_suspended = true;
            app.log(
                "WARN",
                format!(
                    "MoonDesk config was removed while an automatic save was being prepared; persistence is paused and will not recreate it: {path}"
                ),
            );
        }
        return Ok(false);
    }
    state.lock().await.config_persistence_suspended = false;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEGACY_CONFIG_FIXTURE: &str = include_str!("../tests/fixtures/legacy_config.toml");

    #[cfg(windows)]
    #[test]
    fn windows_config_home_prefers_userprofile_over_conflicting_home() {
        let resolved = windows_config_home_from_candidates(
            Some(PathBuf::from(r"C:\Users\alice")),
            Some(PathBuf::from("C:")),
            Some(PathBuf::from(r"\Users\alice")),
            Some(PathBuf::from(r"D:\git-home")),
        )
        .expect("resolve canonical Windows config home");
        assert_eq!(resolved, PathBuf::from(r"C:\Users\alice"));

        let home_fallback = windows_config_home_from_candidates(
            None,
            None,
            None,
            Some(PathBuf::from(r"D:\git-home")),
        )
        .expect("resolve HOME fallback");
        assert_eq!(home_fallback, PathBuf::from(r"D:\git-home"));

        let relative_profile_is_ignored = windows_config_home_from_candidates(
            Some(PathBuf::from(".")),
            None,
            None,
            Some(PathBuf::from(r"D:\git-home")),
        )
        .expect("ignore relative USERPROFILE for persistent config");
        assert_eq!(relative_profile_is_ignored, PathBuf::from(r"D:\git-home"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_config_replace_retries_short_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let (mut app, workspace, config_path) = test_app("moondesk-config-replace-sharing-retry");
        app.theme = "paper".into();

        let held_config = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&config_path)
            .expect("open config without delete sharing");
        let worker_config = app.app_config();
        let worker_path = config_path.clone();
        let save = std::thread::spawn(move || worker_config.save_to_path(&worker_path));

        std::thread::sleep(Duration::from_millis(120));
        drop(held_config);

        save.join()
            .expect("join config save thread")
            .expect("direct config save should outwait a short sharing violation");

        let persisted = AppConfig::load_from_path(&config_path).expect("reload persisted config");
        assert_eq!(persisted.theme, "paper");

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn windows_config_save_retries_short_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let (mut app, workspace, config_path) = test_app("moondesk-config-sharing-retry");
        app.theme = "paper".into();
        app.mark_config_dirty();
        let state = Arc::new(Mutex::new(app));

        let held_config = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&config_path)
            .expect("open config without delete sharing");
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let worker_barrier = barrier.clone();
        let worker_state = state.clone();
        let flush = tokio::spawn(async move {
            flush_config_with_commit_hook(&worker_state, false, move || {
                worker_barrier.wait();
            })
            .await
        });

        barrier.wait();
        tokio::time::sleep(Duration::from_millis(120)).await;
        drop(held_config);

        assert!(
            flush
                .await
                .expect("join config flush task")
                .expect("automatic config flush should outwait a short sharing violation")
        );

        let persisted = AppConfig::load_from_path(&config_path).expect("reload persisted config");
        assert_eq!(persisted.theme, "paper");

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn legacy_config_migration_is_one_time_and_never_overwrites_canonical_state() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("moondesk-config-migration-{unique}"));
        let workspace_root = root.join("workspace");
        let secondary_workspace_root = root.join("workspace-secondary");
        let legacy_path = root.join("legacy").join(APP_CONFIG_FILE_NAME);
        let canonical_path = root.join("canonical").join(APP_CONFIG_FILE_NAME);
        std::fs::create_dir_all(&workspace_root).expect("create migration workspace");
        std::fs::create_dir_all(&secondary_workspace_root)
            .expect("create secondary migration workspace");

        let workspace = WorkspaceConfig::new(
            "Migrated Workspace",
            &workspace_root,
            workspaces::generate_mcp_slug(),
        )
        .expect("create migration workspace config");
        let secondary_workspace = WorkspaceConfig::new(
            "Migrated Secondary",
            &secondary_workspace_root,
            workspaces::generate_mcp_slug(),
        )
        .expect("create secondary migration workspace config");
        let expected_workspaces = vec![workspace.clone(), secondary_workspace.clone()];
        let legacy_config = AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            workspaces: expected_workspaces.clone(),
            ngrok_domain: Some("existing-user.ngrok-free.app".into()),
            theme: "neon".into(),
            ..AppConfig::default()
        };
        legacy_config
            .save_to_path(&legacy_path)
            .expect("save legacy config");

        let migration = migrate_config_file_if_needed(&canonical_path, &legacy_path)
            .expect("migrate legacy config")
            .expect("expected config migration");
        assert_eq!(migration.source, legacy_path);
        assert!(migration.cleanup_warning.is_none());
        assert!(
            !legacy_path.exists(),
            "legacy config must not remain to resurrect later"
        );
        let canonical = AppConfig::load_from_path(&canonical_path).expect("load canonical config");
        assert_eq!(canonical.theme, "neon");
        assert_eq!(
            canonical.ngrok_domain.as_deref(),
            Some("existing-user.ngrok-free.app")
        );
        assert_eq!(canonical.workspaces, expected_workspaces);

        let unrelated_launch_root = root.join("unrelated-launch-directory");
        std::fs::create_dir_all(&unrelated_launch_root)
            .expect("create unrelated post-upgrade launch directory");
        let upgraded_app = AppState::from_config_path(
            8787,
            unrelated_launch_root.to_string_lossy().into_owned(),
            canonical_path.clone(),
        )
        .expect("start upgraded MoonDesk from migrated config");
        assert_eq!(
            upgraded_app.workspaces, expected_workspaces,
            "the upgraded host must load every migrated workspace instead of bootstrapping from its launch directory"
        );
        assert!(upgraded_app.is_returning_user);

        let stale_legacy = AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            workspaces: vec![workspace, secondary_workspace],
            theme: "paper".into(),
            ..AppConfig::default()
        };
        stale_legacy
            .save_to_path(&legacy_path)
            .expect("save stale legacy config");
        assert!(
            migrate_config_file_if_needed(&canonical_path, &legacy_path)
                .expect("canonical config should win")
                .is_none()
        );
        let still_canonical =
            AppConfig::load_from_path(&canonical_path).expect("reload canonical config");
        assert_eq!(still_canonical.theme, "neon");
        assert!(
            legacy_path.exists(),
            "canonical state must not delete unrelated fallback state"
        );
        let migration_marker =
            legacy_config_migration_marker_path(&legacy_path).expect("resolve migration marker");
        assert!(
            migration_marker.is_file(),
            "successful migration must leave a marker that suppresses any stale legacy config that later reappears"
        );
        std::fs::remove_file(&canonical_path).expect("simulate a later canonical config reset");
        assert!(
            migrate_config_file_if_needed(&canonical_path, &legacy_path)
                .expect("stale legacy config should remain suppressed")
                .is_none(),
            "a stale legacy config must never be migrated again after a completed migration"
        );
        assert!(
            !canonical_path.exists(),
            "the migration marker must prevent stale legacy state from resurrecting the reset canonical config"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn migration_commit_never_overwrites_canonical_config_created_during_race() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("moondesk-config-migration-race-{unique}"));
        let legacy_workspace_root = root.join("legacy-workspace");
        let canonical_workspace_root = root.join("canonical-workspace");
        let legacy_path = root.join("legacy").join(APP_CONFIG_FILE_NAME);
        let canonical_path = root.join("canonical").join(APP_CONFIG_FILE_NAME);
        std::fs::create_dir_all(&legacy_workspace_root).expect("create legacy race workspace");
        std::fs::create_dir_all(&canonical_workspace_root)
            .expect("create canonical race workspace");

        let legacy_workspace = WorkspaceConfig::new(
            "Legacy Workspace",
            &legacy_workspace_root,
            workspaces::generate_mcp_slug(),
        )
        .expect("create legacy race workspace config");
        let canonical_workspace = WorkspaceConfig::new(
            "Canonical Workspace",
            &canonical_workspace_root,
            workspaces::generate_mcp_slug(),
        )
        .expect("create canonical race workspace config");
        let legacy_config = AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            workspaces: vec![legacy_workspace.clone()],
            theme: "neon".into(),
            ..AppConfig::default()
        };
        legacy_config
            .save_to_path(&legacy_path)
            .expect("save legacy race config");
        let canonical_config = AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            workspaces: vec![canonical_workspace.clone()],
            theme: "paper".into(),
            ..AppConfig::default()
        };

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let worker_barrier = barrier.clone();
        let worker_canonical = canonical_path.clone();
        let worker_legacy = legacy_path.clone();
        let migration = std::thread::spawn(move || {
            migrate_config_file_if_needed_with_hook(&worker_canonical, &worker_legacy, move || {
                worker_barrier.wait();
                worker_barrier.wait();
            })
        });

        barrier.wait();
        canonical_config
            .save_to_path(&canonical_path)
            .expect("create canonical config during migration race");
        barrier.wait();

        assert!(
            migration
                .join()
                .expect("join migration race thread")
                .expect("migration race should remain safe")
                .is_none(),
            "a racing canonical config must win without being overwritten"
        );
        let canonical =
            AppConfig::load_from_path(&canonical_path).expect("load winning canonical config");
        assert_eq!(canonical.theme, "paper");
        assert_eq!(canonical.workspaces, vec![canonical_workspace]);
        assert!(
            legacy_path.is_file(),
            "legacy state must be preserved when migration loses the create race"
        );
        let legacy =
            AppConfig::load_from_path(&legacy_path).expect("reload preserved legacy config");
        assert_eq!(legacy.theme, "neon");
        assert_eq!(legacy.workspaces, vec![legacy_workspace]);

        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn automatic_flush_does_not_resurrect_config_removed_while_running() {
        let (mut app, workspace, config_path) = test_app("moondesk-external-config-removal");
        app.mark_config_dirty();
        let state = Arc::new(Mutex::new(app));
        std::fs::remove_file(&config_path).expect("remove live config externally");

        assert!(
            !flush_config(&state, false)
                .await
                .expect("automatic flush should respect external removal")
        );
        assert!(!config_path.exists());
        {
            let app = state.lock().await;
            assert!(app.config_persistence_suspended);
            assert!(!app.config_dirty);
            assert_eq!(
                app.logs
                    .iter()
                    .filter(|entry| entry.message.contains("automatic persistence is paused"))
                    .count(),
                1
            );
        }

        state.lock().await.mark_config_dirty();
        assert!(
            !flush_config(&state, false)
                .await
                .expect("later automatic flush should remain suspended")
        );
        assert!(!config_path.exists());
        assert_eq!(
            state
                .lock()
                .await
                .logs
                .iter()
                .filter(|entry| entry.message.contains("automatic persistence is paused"))
                .count(),
            1,
            "external-removal warning should not spam the TUI"
        );

        assert!(
            flush_config(&state, true)
                .await
                .expect("explicit forced save should recreate config")
        );
        assert!(config_path.is_file());
        assert!(!state.lock().await.config_persistence_suspended);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    fn controlled_config_commit() -> (
        impl FnOnce() + Send + 'static,
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let hook = move || {
            let _ = started_tx.send(());
            release_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("release controlled writer");
        };
        (hook, started_rx, release_tx)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_rotation_finishes_publication_before_final_flush() {
        let (app, workspace, config_path) = test_app("cancelled-rotation");
        let workspace_id = app.workspaces[0].id.clone();
        let old_slug = app.workspaces[0].mcp_slug.clone();
        let state = Arc::new(Mutex::new(app));
        let (hook, started, release) = controlled_config_commit();
        let task_state = state.clone();
        let rotation = tokio::spawn(async move {
            rotate_workspace_secret_with_commit_hook(&task_state, &workspace_id, hook).await
        });
        tokio::time::timeout(Duration::from_secs(5), started)
            .await
            .unwrap()
            .unwrap();
        rotation.abort();
        assert!(rotation.await.unwrap_err().is_cancelled());
        let final_state = state.clone();
        let mut final_flush = tokio::spawn(async move { flush_config(&final_state, false).await });
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut final_flush)
                .await
                .is_err()
        );
        release.send(()).unwrap();
        assert!(final_flush.await.unwrap().unwrap());
        let slug = state.lock().await.workspaces[0].mcp_slug.clone();
        assert_ne!(slug, old_slug);
        assert_eq!(
            AppConfig::load_from_path(&config_path).unwrap().workspaces[0].mcp_slug,
            slug
        );
        let _ = fs::remove_file(config_path);
        let _ = fs::remove_dir_all(workspace);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_removal_drain_rolls_back_before_final_flush() {
        let (app, primary_root, config_path) = test_app("cancelled-removal-drain");
        let state = Arc::new(Mutex::new(app));
        let secondary_root = std::env::temp_dir().join(format!(
            "moondesk-cancelled-removal-drain-secondary-{}",
            Uuid::new_v4()
        ));
        fs::create_dir_all(&secondary_root).unwrap();
        let added = add_workspace(&state, "Secondary".into(), secondary_root.clone())
            .await
            .unwrap();
        let (runtime, manager) = {
            let mut app = state.lock().await;
            app.theme = "paper".into();
            app.mark_config_dirty();
            (
                app.workspace_runtimes.get(&added.id).unwrap().clone(),
                app.command_jobs.clone(),
            )
        };
        // Keep a foreground request leased throughout cancellation and the final
        // flush, reproducing a long Worker collect without waiting for its timer.
        let lease = runtime
            .try_acquire()
            .expect("hold a foreground request lease");
        let task_state = state.clone();
        let workspace_id = added.id.clone();
        let removal =
            tokio::spawn(async move { remove_workspace(&task_state, &workspace_id).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while runtime.accepting_requests() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("removal should enter its reversible drain");
        assert_eq!(runtime.in_flight_requests(), 1);

        removal.abort();
        assert!(removal.await.unwrap_err().is_cancelled());
        assert!(
            tokio::time::timeout(Duration::from_secs(5), flush_config(&state, false))
                .await
                .expect("cancelled drain must release final flush while the lease remains held")
                .unwrap()
        );
        assert_eq!(runtime.in_flight_requests(), 1);
        assert!(runtime.accepting_requests());
        let additional_lease = runtime
            .try_acquire()
            .expect("request admission was restored");
        drop(additional_lease);
        manager
            .begin_workspace_removal(&added.id)
            .await
            .expect("cancelled removal must clear the command admission marker");
        manager.abort_workspace_removal(&added.id).await;

        let saved = AppConfig::load_from_path(&config_path).unwrap();
        assert_eq!(saved.theme, "paper");
        assert!(
            saved
                .workspaces
                .iter()
                .any(|workspace| workspace.id == added.id)
        );
        assert!(
            state
                .lock()
                .await
                .workspaces
                .iter()
                .any(|workspace| workspace.id == added.id)
        );
        drop(lease);
        let _ = fs::remove_file(config_path);
        let _ = fs::remove_dir_all(secondary_root);
        let _ = fs::remove_dir_all(primary_root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_removal_commit_finishes_before_final_flush() {
        let (app, primary_root, config_path) = test_app("cancelled-removal-commit");
        let state = Arc::new(Mutex::new(app));
        let secondary_root = std::env::temp_dir().join(format!(
            "moondesk-cancelled-removal-commit-secondary-{}",
            Uuid::new_v4()
        ));
        fs::create_dir_all(&secondary_root).unwrap();
        let added = add_workspace(&state, "Secondary".into(), secondary_root.clone())
            .await
            .unwrap();
        let runtime = state
            .lock()
            .await
            .workspace_runtimes
            .get(&added.id)
            .unwrap()
            .clone();
        let (hook, started, release) = controlled_config_commit();
        let task_state = state.clone();
        let workspace_id = added.id.clone();
        let removal = tokio::spawn(async move {
            remove_workspace_with_commit_hook(&task_state, &workspace_id, hook).await
        });
        tokio::time::timeout(Duration::from_secs(5), started)
            .await
            .unwrap()
            .unwrap();
        assert!(!runtime.accepting_requests());
        removal.abort();
        assert!(removal.await.unwrap_err().is_cancelled());

        let final_state = state.clone();
        let mut final_flush = tokio::spawn(async move { flush_config(&final_state, false).await });
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut final_flush)
                .await
                .is_err(),
            "entered persistence retains ownership until commit and publication finish"
        );
        release.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(5), final_flush)
                .await
                .expect("final flush should finish after removal publication")
                .unwrap()
                .unwrap()
        );
        {
            let app = state.lock().await;
            assert!(
                !app.workspaces
                    .iter()
                    .any(|workspace| workspace.id == added.id)
            );
            assert!(!app.workspace_runtimes.contains_key(&added.id));
        }
        let saved = AppConfig::load_from_path(&config_path).unwrap();
        assert!(
            !saved
                .workspaces
                .iter()
                .any(|workspace| workspace.id == added.id)
        );
        assert_eq!(saved.workspaces.len(), 1);
        assert!(
            !runtime.accepting_requests(),
            "committed removal must stay revoked"
        );
        let _ = fs::remove_file(config_path);
        let _ = fs::remove_dir_all(secondary_root);
        let _ = fs::remove_dir_all(primary_root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_replacement_commit_finishes_before_final_flush() {
        let (app, broad_root, config_path) = test_app("cancelled-replacement-commit");
        let original = app.workspaces[0].clone();
        let replacement_root = broad_root.join("project");
        fs::create_dir_all(&replacement_root).unwrap();
        let runtime = app.workspace_runtimes[&original.id].clone();
        let state = Arc::new(Mutex::new(app));
        let (hook, started, release) = controlled_config_commit();
        let task_state = state.clone();
        let workspace_id = original.id.clone();
        let replacement = tokio::spawn(async move {
            replace_final_workspace_with_commit_hook(
                &task_state,
                &workspace_id,
                "Project".into(),
                replacement_root,
                hook,
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), started)
            .await
            .unwrap()
            .unwrap();
        assert!(!runtime.accepting_requests());
        replacement.abort();
        assert!(replacement.await.unwrap_err().is_cancelled());

        let final_state = state.clone();
        let mut final_flush = tokio::spawn(async move { flush_config(&final_state, false).await });
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut final_flush)
                .await
                .is_err(),
            "entered replacement persistence must retain ownership until publication finishes"
        );
        release.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(5), final_flush)
                .await
                .expect("final flush should finish after replacement publication")
                .unwrap()
                .unwrap()
        );
        let published = {
            let app = state.lock().await;
            assert_eq!(app.workspaces.len(), 1);
            let published = app.workspaces[0].clone();
            assert_ne!(published.id, original.id);
            assert_ne!(published.mcp_slug, original.mcp_slug);
            assert!(!app.workspace_runtimes.contains_key(&original.id));
            assert!(app.workspace_runtimes[&published.id].accepting_requests());
            published
        };
        let saved = AppConfig::load_from_path(&config_path).unwrap();
        assert_eq!(saved.workspaces, vec![published]);
        assert!(
            !runtime.accepting_requests(),
            "committed replacement must keep the retired runtime revoked"
        );
        let _ = fs::remove_dir_all(broad_root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_flush_cannot_overwrite_the_newer_final_snapshot() {
        let (mut app, workspace, config_path) = test_app("cancelled-config-flush");
        app.theme = "paper".into();
        app.mark_config_dirty();
        let state = Arc::new(Mutex::new(app));
        let (hook, started, release) = controlled_config_commit();
        let task_state = state.clone();
        let flush =
            tokio::spawn(
                async move { flush_config_with_commit_hook(&task_state, false, hook).await },
            );
        tokio::time::timeout(Duration::from_secs(5), started)
            .await
            .unwrap()
            .unwrap();
        flush.abort();
        assert!(flush.await.unwrap_err().is_cancelled());
        {
            let mut app = state.lock().await;
            app.theme = "neon".into();
            app.mark_config_dirty();
        }
        let final_state = state.clone();
        let mut final_flush = tokio::spawn(async move { flush_config(&final_state, false).await });
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut final_flush)
                .await
                .is_err()
        );
        release.send(()).unwrap();
        assert!(final_flush.await.unwrap().unwrap());
        assert_eq!(
            AppConfig::load_from_path(&config_path).unwrap().theme,
            "neon"
        );
        assert!(!state.lock().await.config_dirty);
        let _ = fs::remove_file(config_path);
        let _ = fs::remove_dir_all(workspace);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_failed_flush_restores_dirty_state_for_retry() {
        let (mut app, workspace, config_path) = test_app("cancelled-config-write-failure");
        app.theme = "paper".into();
        app.mark_config_dirty();
        let state = Arc::new(Mutex::new(app));
        let (hook, started, release) = controlled_config_commit();
        let task_state = state.clone();
        let flush = tokio::spawn(async move {
            flush_config_with_commit_hook(&task_state, false, move || {
                hook();
                panic!("controlled blocking writer failure");
            })
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), started)
            .await
            .unwrap()
            .unwrap();
        flush.abort();
        assert!(flush.await.unwrap_err().is_cancelled());
        release.send(()).unwrap();
        let mutation_lock = { state.lock().await.workspace_mutation_lock.clone() };
        let guard = mutation_lock.lock().await;
        assert!(state.lock().await.config_dirty);
        drop(guard);
        assert!(flush_config(&state, false).await.unwrap());
        assert_eq!(
            AppConfig::load_from_path(&config_path).unwrap().theme,
            "paper"
        );
        let _ = fs::remove_file(config_path);
        let _ = fs::remove_dir_all(workspace);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn automatic_flush_commit_does_not_recreate_config_removed_during_race() {
        let (mut app, workspace, config_path) = test_app("moondesk-config-flush-race");
        app.theme = "paper".into();
        app.mark_config_dirty();
        let state = Arc::new(Mutex::new(app));

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let worker_barrier = barrier.clone();
        let worker_state = state.clone();
        let flush = tokio::spawn(async move {
            flush_config_with_commit_hook(&worker_state, false, move || {
                worker_barrier.wait();
                worker_barrier.wait();
            })
            .await
        });

        barrier.wait();
        std::fs::remove_file(&config_path)
            .expect("remove config after automatic save has staged its replacement");
        barrier.wait();

        assert!(
            !flush
                .await
                .expect("join automatic flush race task")
                .expect("automatic flush race should fail closed")
        );
        assert!(
            !config_path.exists(),
            "automatic commit must not recreate a config removed after its precheck"
        );
        let app = state.lock().await;
        assert!(app.config_persistence_suspended);
        assert!(!app.config_dirty);
        assert!(app.logs.iter().any(|entry| {
            entry
                .message
                .contains("removed while an automatic save was being prepared")
        }));
        drop(app);

        let _ = std::fs::remove_dir_all(workspace);
    }

    #[tokio::test]
    async fn automatic_flush_does_not_treat_non_file_config_path_as_external_reset() {
        let (mut app, workspace, config_path) = test_app("moondesk-non-file-config-path");
        app.mark_config_dirty();
        let state = Arc::new(Mutex::new(app));
        std::fs::remove_file(&config_path)
            .expect("remove config before replacing it with directory");
        std::fs::create_dir(&config_path).expect("create directory at config path");

        let error = flush_config(&state, false)
            .await
            .expect_err("non-file config path must remain an explicit persistence error");
        assert!(error.to_string().contains("not a regular file"));
        let app = state.lock().await;
        assert!(!app.config_persistence_suspended);
        assert!(app.config_dirty);
        drop(app);

        let _ = std::fs::remove_dir_all(&config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn wall_clock_time_applies_local_offset_across_midnight() {
        let utc = time::macros::datetime!(2026-09-01 19:41:25 UTC);
        let ist = time::macros::offset!(+5:30);

        assert_eq!(format_hms_in_offset(utc, ist), "01:11:25");
    }

    #[test]
    fn ui_event_channel_is_bounded_and_reports_drops() {
        let (sender, mut receiver) = ui_event_channel();
        for index in 0..(UI_EVENT_QUEUE_CAPACITY + 50) {
            let _ = sender.send(ServerUiEvent::Log {
                workspace_id: None,
                level: "INFO",
                message: format!("event-{index}"),
            });
        }

        assert_eq!(sender.dropped_count(), 50);
        let mut queued = 0usize;
        while receiver.try_recv().is_ok() {
            queued += 1;
        }
        assert_eq!(queued, UI_EVENT_QUEUE_CAPACITY);
        assert_eq!(receiver.take_dropped_since_last_report(), 50);
        assert_eq!(receiver.take_dropped_since_last_report(), 0);
    }

    fn test_app(name: &str) -> (AppState, PathBuf, PathBuf) {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("{name}-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);
        let app = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        (app, workspace, config_path)
    }

    #[test]
    fn tests_use_isolated_home_directory() {
        let test_home = user_home_dir().expect("resolve test home");
        let process_home = std::env::var_os("HOME").map(PathBuf::from);

        assert!(test_home.starts_with(std::env::temp_dir()));
        assert_ne!(Some(test_home), process_home);
    }

    #[test]
    fn missing_workspace_registry_logs_launch_directory_bootstrap() {
        let (app, workspace, config_path) = test_app("moondesk-fresh-workspace-bootstrap");
        let expected = workspace.to_string_lossy();
        assert!(app.logs.iter().any(|entry| {
            entry
                .message
                .contains("No saved MoonDesk workspace registry was found")
                && entry.message.contains(expected.as_ref())
        }));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn app_state_logs_clippymoon_seed_for_reproduction() {
        let (app, workspace, config_path) = test_app("moondesk-clippymoon-seed-log");
        let seed_text = app
            .logs
            .iter()
            .find_map(|entry| entry.message.strip_prefix("ClippyMoon seed: "))
            .expect("startup should log the ClippyMoon seed");
        assert_eq!(seed_text.len(), 16);
        assert!(seed_text.chars().all(|ch| ch.is_ascii_hexdigit()));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn app_state_loads_persisted_config_file() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("moondesk-config-load-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);
        std::fs::write(&config_path, LEGACY_CONFIG_FIXTURE).expect("write legacy config fixture");

        let app = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("load app state");

        assert_eq!(app.theme, "neon");
        assert!(matches!(app.mode, Mode::Browser));
        assert!(matches!(app.tool_mode, ToolMode::MultiTools));
        assert_eq!(app.browser_presentation, BrowserPresentation::Headless);
        assert!(app.set_moondesk_as_co_author);
        let all_time_usage = app.all_time_usage_totals();
        assert_eq!(all_time_usage.tool_input_tokens, 120);
        assert_eq!(all_time_usage.tool_output_tokens, 34);
        assert_eq!(all_time_usage.total_tokens, 154);
        assert_eq!(all_time_usage.tool_call_count, 7);
        assert_eq!(app.session_usage_totals, UsageTotals::default());

        let migrated = std::fs::read_to_string(&config_path).expect("read migrated config");
        assert!(!migrated.contains("[usageTotals]"));
        assert!(migrated.contains("[usageByModel.\"through-gpt-5.6\"]"));
        assert!(migrated.contains("toolInputTokens = 120"));
        assert!(migrated.contains("toolOutputTokens = 34"));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_config_rejects_legacy_and_new_usage_formats_together() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace =
            std::env::temp_dir().join(format!("moondesk-config-usage-conflict-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);
        std::fs::write(
            &config_path,
            r#"theme = "neon"
mode = "both"
toolMode = "multiTools"

[usageTotals]
inputTokens = 1
outputTokens = 2
totalTokens = 3
toolCallCount = 1

[usageByModel."through-gpt-5.6"]
toolInputTokens = 1
toolOutputTokens = 2
totalTokens = 3
toolCallCount = 1
"#,
        )
        .expect("write conflicting config");

        let error = match AppConfig::load_from_path(&config_path) {
            Ok(_) => panic!("expected usage migration conflict"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("both legacy usageTotals and usageByModel")
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn missing_worker_limit_defaults_to_two() {
        assert_eq!(AppConfig::default().worker_target_count, 2);
        let mut value = toml::Value::try_from(AppConfig::default())
            .expect("serialize config with current defaults");
        value
            .as_table_mut()
            .expect("config is a table")
            .remove("workerTargetCount");
        let legacy = toml::to_string(&value).expect("serialize config without worker limit");
        let restored: AppConfig = toml::from_str(&legacy).expect("restore missing worker limit");
        assert_eq!(restored.worker_target_count, 2);
    }

    #[test]
    fn persist_state_writes_single_config_file() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("moondesk-config-save-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp workspace");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let mut app = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("create app state");
        app.theme = "neon".into();
        app.mode = Mode::Computer;
        app.tool_mode = ToolMode::ReadOnly;
        app.browser_presentation = BrowserPresentation::Visible;
        assert_eq!(app.worker_target_count, 2);
        app.worker_target_count = 8;
        app.usage_by_model
            .entry(CURRENT_USAGE_BUCKET.to_string())
            .or_default()
            .accumulate(12, 8, 3);
        app.session_usage_totals.accumulate(100, 200, 1);
        app.persist_state().expect("persist state");

        let saved = AppConfig::load_from_path(&config_path).expect("load config file");
        assert_eq!(saved.config_version, CURRENT_CONFIG_VERSION);
        assert!(saved.mcp_slug.is_none());
        assert_eq!(saved.workspaces.len(), 1);
        assert_eq!(saved.workspaces[0].mcp_slug, app.mcp_slug);
        assert_eq!(saved.theme, "neon");
        assert!(matches!(saved.mode, Mode::Computer));
        assert!(matches!(saved.tool_mode, ToolMode::ReadOnly));
        assert_eq!(saved.browser_presentation, BrowserPresentation::Visible);
        assert_eq!(saved.worker_target_count, 8);
        let saved_usage = saved
            .usage_by_model
            .get(CURRENT_USAGE_BUCKET)
            .expect("saved current usage bucket");
        assert_eq!(saved_usage.tool_input_tokens, 12);
        assert_eq!(saved_usage.tool_output_tokens, 8);
        assert_eq!(saved_usage.total_tokens, 20);
        assert_eq!(saved_usage.tool_call_count, 3);

        let reloaded = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("reload app state");
        assert_eq!(reloaded.browser_presentation, BrowserPresentation::Visible);
        assert_eq!(reloaded.worker_target_count, 8);
        assert_eq!(reloaded.all_time_usage_totals().total_tokens, 20);
        assert_eq!(reloaded.session_usage_totals, UsageTotals::default());

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_config_round_trips_ngrok_authtoken() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("moondesk-config-token-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp config dir");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let config = AppConfig {
            ngrok_authtoken: Some("test-token-123".into()),
            ..AppConfig::default()
        };
        config.save_to_path(&config_path).expect("save config");

        let saved = AppConfig::load_from_path(&config_path).expect("load config");
        assert_eq!(saved.ngrok_authtoken.as_deref(), Some("test-token-123"));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn app_config_round_trips_agents_path_mode() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("moondesk-config-agents-mode-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create temp config dir");
        let config_path = workspace.join(APP_CONFIG_FILE_NAME);

        let config = AppConfig {
            agents_path_mode: AgentsPathMode::Codex,
            ..AppConfig::default()
        };
        config.save_to_path(&config_path).expect("save config");

        let saved = AppConfig::load_from_path(&config_path).expect("load config");
        assert!(matches!(saved.agents_path_mode, AgentsPathMode::Codex));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir(workspace);
    }

    #[test]
    fn legacy_workspace_migration_preserves_slug_root_and_is_idempotent() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace = std::env::temp_dir().join(format!("moondesk-legacy-root-{unique}"));
        let other_workspace =
            std::env::temp_dir().join(format!("moondesk-legacy-other-root-{unique}"));
        let config_root = std::env::temp_dir().join(format!("moondesk-legacy-config-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create legacy workspace");
        std::fs::create_dir_all(&other_workspace).expect("create alternate workspace");
        std::fs::create_dir_all(&config_root).expect("create config root");
        let config_path = config_root.join(APP_CONFIG_FILE_NAME);
        let legacy_slug = "Ab3kL9xQ2pTm7VhC";
        std::fs::write(
            &config_path,
            format!(
                r#"mcpSlug = "{legacy_slug}"
ngrokDomain = "example.ngrok-free.dev"
theme = "neon"
mode = "both"
toolMode = "multiTools"
"#
            ),
        )
        .expect("write legacy config");

        let first = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("migrate legacy config");
        let expected_root = workspaces::canonicalize_existing_workspace_root(&workspace)
            .expect("canonicalize legacy root");
        assert_eq!(first.mcp_slug, legacy_slug);
        assert_eq!(first.mcp_path(), format!("/{legacy_slug}/mcp"));
        assert_eq!(
            first.public_mcp_url().as_deref(),
            Some("https://example.ngrok-free.dev/Ab3kL9xQ2pTm7VhC/mcp")
        );
        assert_eq!(first.workspace_root, expected_root.to_string_lossy());
        assert!(first.is_returning_user);
        assert_eq!(first.workspaces.len(), 1);
        let first_workspace_id = first.workspaces[0].id.clone();

        let saved = AppConfig::load_from_path(&config_path).expect("load migrated config");
        assert_eq!(saved.config_version, CURRENT_CONFIG_VERSION);
        assert!(saved.mcp_slug.is_none());
        assert_eq!(saved.workspaces.len(), 1);
        assert_eq!(saved.workspaces[0].id, first_workspace_id);
        assert_eq!(saved.workspaces[0].mcp_slug, legacy_slug);
        assert_eq!(saved.workspaces[0].root, expected_root);

        let reloaded = AppState::from_config_path(
            8787,
            other_workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("reload migrated config");
        assert_eq!(reloaded.mcp_slug, legacy_slug);
        assert_eq!(
            reloaded.public_mcp_url().as_deref(),
            first.public_mcp_url().as_deref()
        );
        assert_eq!(reloaded.workspaces[0].id, first_workspace_id);
        assert_eq!(reloaded.workspace_root, first.workspace_root);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(config_root);
        let _ = std::fs::remove_dir_all(other_workspace);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn legacy_workspace_without_domain_keeps_secret_when_domain_is_added() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let workspace =
            std::env::temp_dir().join(format!("moondesk-legacy-no-domain-root-{unique}"));
        let alternate_launch_root =
            std::env::temp_dir().join(format!("moondesk-legacy-no-domain-other-{unique}"));
        let config_root =
            std::env::temp_dir().join(format!("moondesk-legacy-no-domain-config-{unique}"));
        std::fs::create_dir_all(&workspace).expect("create legacy workspace");
        std::fs::create_dir_all(&alternate_launch_root).expect("create alternate launch root");
        std::fs::create_dir_all(&config_root).expect("create config root");
        let config_path = config_root.join(APP_CONFIG_FILE_NAME);
        let legacy_slug = "LegacyStableSlug1";
        std::fs::write(
            &config_path,
            format!(
                r#"mcpSlug = "{legacy_slug}"
theme = "neon"
mode = "both"
toolMode = "multiTools"
"#
            ),
        )
        .expect("write legacy config without domain");

        let mut migrated = AppState::from_config_path(
            8787,
            workspace.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("migrate legacy config without domain");
        assert_eq!(migrated.mcp_slug, legacy_slug);
        assert!(migrated.ngrok_domain.is_none());
        assert!(migrated.public_mcp_url().is_none());

        migrated.set_ngrok_domain(Some("stable-after-migration.ngrok-free.app".into()));
        migrated.persist_state().expect("persist static domain");

        let reloaded = AppState::from_config_path(
            8787,
            alternate_launch_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("reload migrated config with domain");
        assert_eq!(reloaded.mcp_slug, legacy_slug);
        assert_eq!(
            reloaded.public_mcp_url().as_deref(),
            Some("https://stable-after-migration.ngrok-free.app/LegacyStableSlug1/mcp")
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(config_root);
        let _ = std::fs::remove_dir_all(alternate_launch_root);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[cfg(unix)]
    #[test]
    fn config_v2_loads_noncanonical_existing_root_as_unavailable() {
        use std::os::unix::fs::symlink;

        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let config_root = std::env::temp_dir().join(format!("moondesk-v2-alias-config-{unique}"));
        let target = std::env::temp_dir().join(format!("moondesk-v2-alias-target-{unique}"));
        let alias = std::env::temp_dir().join(format!("moondesk-v2-alias-root-{unique}"));
        std::fs::create_dir_all(&config_root).expect("create config root");
        std::fs::create_dir_all(&target).expect("create target root");
        symlink(&target, &alias).expect("create root alias");
        let config_path = config_root.join(APP_CONFIG_FILE_NAME);
        let config = AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            workspaces: vec![WorkspaceConfig {
                id: workspaces::WorkspaceId::new(),
                name: "Alias".into(),
                root: alias.clone(),
                mcp_slug: "Ab3kL9xQ2pTm7VhC".into(),
            }],
            ..AppConfig::default()
        };
        std::fs::write(
            &config_path,
            toml::to_string_pretty(&config).expect("serialize alias config"),
        )
        .expect("write alias config");

        let loaded = AppConfig::load_from_path(&config_path)
            .expect("noncanonical root must not prevent config loading");
        assert_eq!(loaded.workspaces[0].root, alias);
        assert_eq!(
            workspaces::workspace_availability(&loaded.workspaces[0].root),
            workspaces::WorkspaceAvailability::Unavailable
        );

        let _ = std::fs::remove_file(&config_path);
        let _ = std::fs::remove_file(&loaded.workspaces[0].root);
        let _ = std::fs::remove_dir_all(target);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[test]
    fn config_v2_rejects_duplicate_workspace_secrets() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let config_root = std::env::temp_dir().join(format!("moondesk-v2-duplicate-{unique}"));
        std::fs::create_dir_all(&config_root).expect("create config root");
        let config_path = config_root.join(APP_CONFIG_FILE_NAME);
        let secret = "Ab3kL9xQ2pTm7VhC".to_string();
        let config = AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            workspaces: vec![
                WorkspaceConfig {
                    id: workspaces::WorkspaceId::new(),
                    name: "One".into(),
                    root: std::env::temp_dir().join(format!("moondesk-v2-one-{unique}")),
                    mcp_slug: secret.clone(),
                },
                WorkspaceConfig {
                    id: workspaces::WorkspaceId::new(),
                    name: "Two".into(),
                    root: std::env::temp_dir().join(format!("moondesk-v2-two-{unique}")),
                    mcp_slug: secret,
                },
            ],
            ..AppConfig::default()
        };
        let text = toml::to_string_pretty(&config).expect("serialize corrupt config");
        std::fs::write(&config_path, text).expect("write corrupt config");

        let error = match AppConfig::load_from_path(&config_path) {
            Ok(_) => panic!("duplicate secrets must fail closed"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("duplicate workspace MCP slug"));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[test]
    fn existing_v2_config_gets_one_stable_generalized_worker_slug_on_upgrade() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let config_root =
            std::env::temp_dir().join(format!("moondesk-v2-worker-gateway-upgrade-{unique}"));
        let workspace_root = config_root.join("workspace");
        std::fs::create_dir_all(&workspace_root).expect("create workspace root");
        let config_path = config_root.join(APP_CONFIG_FILE_NAME);
        let workspace = WorkspaceConfig::new(
            "Workspace",
            &workspace_root,
            workspaces::generate_mcp_slug(),
        )
        .expect("create workspace config");
        let config = AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            workspaces: vec![workspace],
            worker_mcp_slug: None,
            ..AppConfig::default()
        };
        std::fs::write(
            &config_path,
            toml::to_string_pretty(&config).expect("serialize pre-gateway v2 config"),
        )
        .expect("write pre-gateway v2 config");

        let first = AppState::from_config_path(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("upgrade current v2 config");
        assert!(!first.worker_mcp_slug.is_empty());
        let generated = first.worker_mcp_slug.clone();
        let persisted = AppConfig::load_from_path(&config_path).expect("reload upgraded config");
        assert_eq!(
            persisted.worker_mcp_slug.as_deref(),
            Some(generated.as_str())
        );

        let second = AppState::from_config_path(
            8787,
            workspace_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("reload upgraded config");
        assert_eq!(second.worker_mcp_slug, generated);

        let _ = std::fs::remove_dir_all(config_root);
    }

    #[test]
    fn config_rejects_unsupported_future_version() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let config_root = std::env::temp_dir().join(format!("moondesk-config-version-{unique}"));
        std::fs::create_dir_all(&config_root).expect("create config root");
        let config_path = config_root.join(APP_CONFIG_FILE_NAME);
        std::fs::write(
            &config_path,
            "configVersion = 999\ntheme = \"neon\"\nmode = \"both\"\ntoolMode = \"multiTools\"\n",
        )
        .expect("write future config");

        let error = match AppConfig::load_from_path(&config_path) {
            Ok(_) => panic!("future config version must fail closed"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("unsupported MoonDesk config version")
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[test]
    fn config_v2_rejects_legacy_mcp_slug_field() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let config_root = std::env::temp_dir().join(format!("moondesk-v2-legacy-slug-{unique}"));
        let workspace_root = config_root.join("workspace");
        std::fs::create_dir_all(&workspace_root).expect("create workspace root");
        let config_path = config_root.join(APP_CONFIG_FILE_NAME);
        let workspace = WorkspaceConfig::new(
            "Workspace",
            &workspace_root,
            workspaces::generate_mcp_slug(),
        )
        .expect("create workspace config");
        let config = AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            mcp_slug: Some("LegacySlug123456".into()),
            workspaces: vec![workspace],
            ..AppConfig::default()
        };
        std::fs::write(
            &config_path,
            toml::to_string_pretty(&config).expect("serialize invalid v2 config"),
        )
        .expect("write invalid v2 config");

        let error = AppConfig::load_from_path(&config_path)
            .err()
            .expect("legacy mcpSlug in config v2 must fail closed");
        assert!(
            error
                .to_string()
                .contains("config v2 must not contain the legacy mcpSlug field")
        );

        let _ = std::fs::remove_dir_all(config_root);
    }

    #[test]
    fn config_v2_rejects_empty_workspace_registry() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let config_root = std::env::temp_dir().join(format!("moondesk-v2-empty-registry-{unique}"));
        std::fs::create_dir_all(&config_root).expect("create config root");
        let config_path = config_root.join(APP_CONFIG_FILE_NAME);
        let config = AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            workspaces: Vec::new(),
            ..AppConfig::default()
        };
        std::fs::write(
            &config_path,
            toml::to_string_pretty(&config).expect("serialize empty v2 config"),
        )
        .expect("write empty v2 config");

        let error = AppConfig::load_from_path(&config_path)
            .err()
            .expect("empty config v2 workspace registry must fail closed");
        assert!(
            error
                .to_string()
                .contains("config v2 must contain at least one workspace")
        );

        let _ = std::fs::remove_dir_all(config_root);
    }

    #[test]
    fn flow_anim_lit_count_interpolates_between_endpoints() {
        let duration_ms = move_segment_duration_ms(
            FlowDirection::Forward,
            derive_flow_step_ms(),
            0,
            FLOW_ANIM_CELLS,
        );
        let seg = FlowAnimSegment {
            kind: FlowAnimKind::Move,
            direction: FlowDirection::Forward,
            started_ms: 100,
            ends_ms: 100 + duration_ms,
            step_ms: derive_flow_step_ms(),
            start_cells: 0,
            end_cells: FLOW_ANIM_CELLS,
        };

        assert_eq!(flow_anim_lit_count(seg, 100), 0);
        assert!(flow_anim_lit_count(seg, 100 + duration_ms / 2) > 0);
        assert!(flow_anim_lit_count(seg, 100 + duration_ms / 2) < FLOW_ANIM_CELLS);
        assert_eq!(flow_anim_lit_count(seg, 100 + duration_ms), FLOW_ANIM_CELLS);
    }

    #[test]
    fn backward_move_uses_longer_duration() {
        let forward = move_segment_duration_ms(
            FlowDirection::Forward,
            derive_flow_step_ms(),
            0,
            FLOW_ANIM_CELLS,
        );
        let backward = move_segment_duration_ms(
            FlowDirection::Backward,
            derive_flow_step_ms(),
            0,
            FLOW_ANIM_CELLS,
        );

        assert_eq!(forward, FLOW_FORWARD_ANIMATION_DURATION_MS as u128);
        assert_eq!(backward, FLOW_BACKWARD_ANIMATION_DURATION_MS as u128);
    }

    #[test]
    fn enqueue_flow_segment_preempts_inflight_move() {
        let mut queue = VecDeque::new();
        let step_ms = derive_flow_step_ms();
        enqueue_flow_segment(&mut queue, FlowDirection::Forward, 0, step_ms);
        assert_eq!(queue.len(), 1);

        enqueue_flow_segment(&mut queue, FlowDirection::Backward, 40, step_ms);
        assert_eq!(queue.len(), 2);
        assert!(matches!(queue[0].kind, FlowAnimKind::Turn));
        assert!(queue[0].direction == FlowDirection::Forward);
        assert!(queue[0].start_cells > 0);
        assert_eq!(queue[0].end_cells, 0);
        assert!(matches!(queue[1].kind, FlowAnimKind::Move));
        assert!(queue[1].direction == FlowDirection::Backward);
        assert_eq!(queue[1].start_cells, 0);
        assert_eq!(queue[1].end_cells, FLOW_ANIM_CELLS);
    }

    #[test]
    fn server_flow_records_owning_workspace() {
        let (mut app, workspace, config_path) = test_app("moondesk-flow-workspace-owner");
        let workspace_id = app.workspaces[0].id.clone();

        app.apply_server_ui_event(ServerUiEvent::RecordFlow {
            workspace_id: workspace_id.clone(),
            flow_id: "stateless".to_string(),
            events: vec!["tools/call:run_command".to_string()],
            direction: FlowDirection::Forward,
        });

        let flow = app.flows.first().expect("missing flow");
        assert_eq!(&flow.workspace_id, &workspace_id);
        assert_eq!(flow.flow_id, format!("{}:stateless", workspace_id.as_str()));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn record_flow_tool_call_does_not_activate_bootstrap_status() {
        let (mut app, workspace, config_path) = test_app("moondesk-flow-tool-call");

        app.record_flow(
            "stateless",
            &["tools/call:run_command".to_string()],
            FlowDirection::Forward,
        );

        let flow = app.flows.first().expect("missing flow");
        assert!(!flow.bootstrap_status_active);
        assert_eq!(flow.bootstrap_completed_steps, 0);
        assert!(flow.bootstrap_pending_steps.is_empty());

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn record_flow_initialize_activates_bootstrap_status() {
        let (mut app, workspace, config_path) = test_app("moondesk-flow-initialize");

        app.record_flow(
            "stateless",
            &["initialize".to_string()],
            FlowDirection::Forward,
        );

        let flow = app.flows.first().expect("missing flow");
        assert!(flow.bootstrap_status_active);
        assert_eq!(flow.bootstrap_completed_steps, 0);
        assert_eq!(flow.bootstrap_pending_steps.front(), Some(&0));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn record_flow_bootstrap_event_keeps_bootstrap_status_active() {
        let (mut app, workspace, config_path) = test_app("moondesk-flow-bootstrap-event");

        app.record_flow(
            "stateless",
            &["initialize".to_string()],
            FlowDirection::Forward,
        );
        app.record_flow(
            "stateless",
            &["tools/list".to_string()],
            FlowDirection::Forward,
        );

        let flow = app.flows.first().expect("missing flow");
        assert!(flow.bootstrap_status_active);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    fn complete_mcp_request(
        app: &mut AppState,
        workspace_id: &WorkspaceId,
        method: &str,
        successful: bool,
    ) {
        app.apply_server_ui_event(ServerUiEvent::RecordFlow {
            workspace_id: workspace_id.clone(),
            flow_id: "stateless".into(),
            events: vec![method.into()],
            direction: FlowDirection::Forward,
        });
        if !method.starts_with("notifications/") {
            app.apply_server_ui_event(ServerUiEvent::RecordFlow {
                workspace_id: workspace_id.clone(),
                flow_id: "stateless".into(),
                events: vec![method.into()],
                direction: FlowDirection::Backward,
            });
        }
        app.apply_server_ui_event(ServerUiEvent::McpRequestCompleted {
            workspace_id: workspace_id.clone(),
            method: method.into(),
            successful,
        });
    }

    #[test]
    fn one_legacy_handshake_establishes_readiness_without_a_tool_list() {
        let (mut app, workspace, config_path) = test_app("moondesk-single-handshake");
        let id = app.workspaces[0].id.clone();
        complete_mcp_request(&mut app, &id, "initialize", true);
        assert!(!app.workspace_connection_ready(&id));
        assert!(app.flows[0].bootstrap_status_active);
        assert_eq!(app.flows[0].bootstrap_completed_steps, 1);
        complete_mcp_request(&mut app, &id, "notifications/initialized", true);
        assert!(app.workspace_connection_ready(&id));
        assert!(!app.flows[0].bootstrap_status_active);
        assert_eq!(
            app.flows[0].bootstrap_completed_steps,
            flow_bootstrap_steps_total()
        );
        // A new HTTP request is not a new user connection, even when the client
        // repeats its handshake before every tool invocation.
        for _ in 0..5 {
            app.apply_server_ui_event(ServerUiEvent::RecordFlow {
                workspace_id: id.clone(),
                flow_id: "stateless".into(),
                events: vec!["initialize".into()],
                direction: FlowDirection::Forward,
            });
            assert!(!app.flows[0].bootstrap_status_active);
            complete_mcp_request(&mut app, &id, "initialize", true);
            assert!(
                app.workspace_connection_ready(&id),
                "repeated initialize must preserve READY before the notification"
            );
            complete_mcp_request(&mut app, &id, "notifications/initialized", true);
            assert!(app.workspace_connection_ready(&id));
            assert!(!app.flows[0].bootstrap_status_active);
        }
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn successful_cached_requests_establish_readiness() {
        for method in ["tools/list", "tools/call", "ping"] {
            let (mut app, workspace, config_path) = test_app("moondesk-request-ready");
            let id = app.workspaces[0].id.clone();
            complete_mcp_request(&mut app, &id, "initialize", false);
            assert!(!app.workspace_connection_ready(&id));
            assert!(!app.flows[0].bootstrap_status_active);
            complete_mcp_request(&mut app, &id, method, false);
            assert!(!app.workspace_connection_ready(&id));
            complete_mcp_request(&mut app, &id, method, true);
            assert!(app.workspace_connection_ready(&id));
            assert!(!app.flows[0].bootstrap_status_active);
            complete_mcp_request(&mut app, &id, "initialize", false);
            assert!(
                app.workspace_connection_ready(&id),
                "later errors do not erase an established connection"
            );
            assert!(!app.flows[0].bootstrap_status_active);
            let _ = std::fs::remove_file(config_path);
            let _ = std::fs::remove_dir_all(workspace);
        }
    }

    #[test]
    fn connection_readiness_and_resets_are_workspace_scoped() {
        let (mut app, workspace, config_path) = test_app("moondesk-readiness-a");
        let (other, other_workspace, other_config_path) = test_app("moondesk-readiness-b");
        let first = app.workspaces[0].id.clone();
        let second = other.workspaces[0].id.clone();
        app.workspaces.push(other.workspaces[0].clone());
        app.workspace_runtimes
            .insert(second.clone(), Arc::new(WorkspaceRuntime::default()));
        complete_mcp_request(&mut app, &first, "initialize", true);
        complete_mcp_request(&mut app, &second, "tools/call", true);
        assert!(!app.workspace_connection_ready(&first));
        assert!(app.workspace_connection_ready(&second));
        assert!(
            app.flows
                .iter()
                .any(|flow| flow.workspace_id == first && flow.bootstrap_status_active)
        );
        complete_mcp_request(&mut app, &first, "notifications/initialized", true);
        app.apply_server_ui_event(ServerUiEvent::SetRemoteConnected {
            workspace_id: first.clone(),
            connected: false,
        });
        assert!(!app.workspace_connection_ready(&first));
        assert!(app.workspace_connection_ready(&second));
        complete_mcp_request(&mut app, &first, "initialize", true);
        assert_eq!(
            app.flows[0].bootstrap_completed_steps, 1,
            "a real disconnect clears the old handshake transcript"
        );
        assert!(!app.workspace_connection_ready(&first));
        complete_mcp_request(&mut app, &first, "notifications/initialized", true);
        assert!(app.workspace_connection_ready(&first));
        app.purge_workspace_observability(&second);
        assert!(!app.workspace_connection_ready(&second));
        complete_mcp_request(&mut app, &first, "tools/list", true);
        complete_mcp_request(&mut app, &second, "tools/list", true);
        app.clear_remote_connection_state();
        assert!(!app.workspace_connection_ready(&first));
        assert!(!app.workspace_connection_ready(&second));
        assert!(app.flows.iter().all(|flow| !flow.bootstrap_status_active));
        for path in [config_path, other_config_path] {
            let _ = std::fs::remove_file(path);
        }
        for path in [workspace, other_workspace] {
            let _ = std::fs::remove_dir_all(path);
        }
    }

    #[test]
    fn abandoned_setup_overlay_expires_without_timing_out_connection_readiness() {
        let (mut app, workspace, config_path) = test_app("moondesk-setup-timeout");
        let id = app.workspaces[0].id.clone();
        complete_mcp_request(&mut app, &id, "initialize", true);
        assert!(app.flows[0].bootstrap_status_close_deadline_ms.is_some());
        app.flows[0].bootstrap_status_close_deadline_ms = Some(now_unix_millis().saturating_sub(1));
        app.prune_closed_flows();
        assert!(!app.flows[0].bootstrap_status_active);
        assert!(!app.workspace_connection_ready(&id));
        complete_mcp_request(&mut app, &id, "tools/call", true);
        app.last_remote_activity_ms = Some(0);
        app.prune_closed_flows();
        assert!(app.workspace_connection_ready(&id));
        assert!(!app.flows[0].bootstrap_status_active);
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn record_flow_tool_call_after_initialize_deactivates_bootstrap_status() {
        let (mut app, workspace, config_path) = test_app("moondesk-flow-tool-after-initialize");

        app.record_flow(
            "stateless",
            &["initialize".to_string()],
            FlowDirection::Forward,
        );
        app.record_flow(
            "stateless",
            &["tools/call:moondesk_instruction".to_string()],
            FlowDirection::Forward,
        );

        let flow = app.flows.first().expect("missing flow");
        assert!(!flow.bootstrap_status_active);
        assert!(flow.bootstrap_status_close_deadline_ms.is_none());

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn command_activity_tracks_background_job_without_poll_duplicates() {
        let (mut app, workspace, config_path) = test_app("moondesk-command-activity");
        let workspace_id = app.workspaces[0].id.clone();

        app.apply_server_ui_event(ServerUiEvent::CommandStarted {
            workspace_id: workspace_id.clone(),
            activity_id: "activity-a".into(),
            command: "cargo test".into(),
            background: true,
        });
        app.apply_server_ui_event(ServerUiEvent::CommandBoundToJob {
            workspace_id: workspace_id.clone(),
            activity_id: "activity-a".into(),
            job_id: "job-1".into(),
        });
        app.apply_server_ui_event(ServerUiEvent::CommandUpdated {
            workspace_id: workspace_id.clone(),
            activity_id: None,
            job_id: Some("job-1".into()),
            state: CommandActivityState::Running,
            exit_code: None,
            preview: Some("Compiling moondesk".into()),
        });
        app.apply_server_ui_event(ServerUiEvent::CommandUpdated {
            workspace_id: workspace_id.clone(),
            activity_id: None,
            job_id: Some("job-1".into()),
            state: CommandActivityState::Succeeded,
            exit_code: Some(0),
            preview: Some("109 passed; 0 failed".into()),
        });

        assert_eq!(app.command_activities.len(), 1);
        let activity = app.command_activities.front().expect("command activity");
        assert_eq!(activity.command, "cargo test");
        assert_eq!(activity.job_id.as_deref(), Some("job-1"));
        assert_eq!(activity.state, CommandActivityState::Succeeded);
        assert_eq!(activity.exit_code, Some(0));
        assert_eq!(activity.preview.as_deref(), Some("109 passed; 0 failed"));

        // A retried start_command can return the same deduplicated job. The TUI
        // should still show one actual execution, not a duplicate command row.
        app.apply_server_ui_event(ServerUiEvent::CommandStarted {
            workspace_id: workspace_id.clone(),
            activity_id: "activity-b".into(),
            command: "cargo test".into(),
            background: true,
        });
        app.apply_server_ui_event(ServerUiEvent::CommandBoundToJob {
            workspace_id: workspace_id.clone(),
            activity_id: "activity-b".into(),
            job_id: "job-1".into(),
        });
        assert_eq!(app.command_activities.len(), 1);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn observability_sequence_ids_are_monotonic_and_updates_preserve_command_sequence() {
        let (mut app, workspace, config_path) = test_app("moondesk-observability-sequences");
        let workspace_id = app.workspaces[0].id.clone();
        let initial_log_sequence = app.logs.last().map(|entry| entry.sequence).unwrap_or(0);

        app.log_workspace(workspace_id.clone(), "INFO", "first workspace log".into());
        app.log("INFO", "global log".into());
        let sequences = app
            .logs
            .iter()
            .rev()
            .take(2)
            .map(|entry| entry.sequence)
            .collect::<Vec<_>>();
        assert_eq!(
            sequences,
            vec![initial_log_sequence + 2, initial_log_sequence + 1]
        );

        app.apply_server_ui_event(ServerUiEvent::CommandStarted {
            workspace_id: workspace_id.clone(),
            activity_id: "activity-a".into(),
            command: "cargo test".into(),
            background: false,
        });
        let first_sequence = app
            .command_activities
            .back()
            .expect("first command activity")
            .sequence;
        app.apply_server_ui_event(ServerUiEvent::CommandUpdated {
            workspace_id: workspace_id.clone(),
            activity_id: Some("activity-a".into()),
            job_id: None,
            state: CommandActivityState::Succeeded,
            exit_code: Some(0),
            preview: Some("done".into()),
        });
        assert_eq!(
            app.command_activities
                .back()
                .expect("updated command activity")
                .sequence,
            first_sequence
        );

        app.apply_server_ui_event(ServerUiEvent::CommandStarted {
            workspace_id,
            activity_id: "activity-b".into(),
            command: "cargo fmt --check".into(),
            background: false,
        });
        assert_eq!(
            app.command_activities
                .back()
                .expect("second command activity")
                .sequence,
            first_sequence + 1
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn late_workspace_events_are_ignored_after_runtime_removal() {
        let (mut app, workspace, config_path) = test_app("moondesk-late-workspace-events");
        let workspace_id = app.workspaces[0].id.clone();
        let request_count_before = app.request_count;
        app.workspace_runtimes.remove(&workspace_id);
        app.purge_workspace_observability(&workspace_id);

        app.apply_server_ui_event(ServerUiEvent::Log {
            workspace_id: Some(workspace_id.clone()),
            level: "INFO",
            message: "late log".into(),
        });
        app.apply_server_ui_event(ServerUiEvent::CommandStarted {
            workspace_id: workspace_id.clone(),
            activity_id: "late-command".into(),
            command: "echo late".into(),
            background: false,
        });
        app.apply_server_ui_event(ServerUiEvent::RecordFlow {
            workspace_id: workspace_id.clone(),
            flow_id: "late-flow".into(),
            events: vec!["ping".into()],
            direction: FlowDirection::Forward,
        });
        app.apply_server_ui_event(ServerUiEvent::IncrementRequestCount {
            workspace_id: workspace_id.clone(),
        });

        assert_eq!(app.request_count, request_count_before);
        assert!(
            app.logs
                .iter()
                .all(|entry| entry.workspace_id.as_ref() != Some(&workspace_id))
        );
        assert!(
            app.command_activities
                .iter()
                .all(|activity| activity.workspace_id != workspace_id)
        );
        assert!(
            app.flows
                .iter()
                .all(|flow| !flow.flow_id.starts_with(workspace_id.as_str()))
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn command_activity_history_is_bounded() {
        let (mut app, workspace, config_path) = test_app("moondesk-command-history");

        let workspace_id = app.workspaces[0].id.clone();

        for index in 0..(MAX_COMMAND_ACTIVITIES + 20) {
            app.command_started(
                workspace_id.clone(),
                format!("activity-{index}"),
                format!("command-{index}"),
                false,
            );
        }

        assert_eq!(app.command_activities.len(), MAX_COMMAND_ACTIVITIES);
        assert_eq!(
            app.command_activities
                .front()
                .map(|activity| activity.command.as_str()),
            Some("command-20")
        );
        assert_eq!(
            app.command_activities
                .back()
                .map(|activity| activity.command.clone()),
            Some(format!("command-{}", MAX_COMMAND_ACTIVITIES + 19))
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn workspace_logs_keep_independent_history_limits() {
        let (mut app, workspace, config_path) = test_app("moondesk-workspace-log-history");
        let workspace_a = app.workspaces[0].id.clone();
        let workspace_b = WorkspaceId::new();

        for index in 0..520 {
            app.log_workspace(workspace_a.clone(), "INFO", format!("a-{index}"));
        }
        for index in 0..510 {
            app.log_workspace(workspace_b.clone(), "INFO", format!("b-{index}"));
        }

        let a = app
            .logs
            .iter()
            .filter(|entry| entry.workspace_id.as_ref() == Some(&workspace_a))
            .collect::<Vec<_>>();
        let b = app
            .logs
            .iter()
            .filter(|entry| entry.workspace_id.as_ref() == Some(&workspace_b))
            .collect::<Vec<_>>();
        assert_eq!(a.len(), 500);
        assert_eq!(b.len(), 500);
        assert_eq!(a.first().map(|entry| entry.message.as_str()), Some("a-20"));
        assert_eq!(b.first().map(|entry| entry.message.as_str()), Some("b-10"));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn workspace_command_history_limits_are_independent() {
        let (mut app, workspace, config_path) = test_app("moondesk-workspace-command-history");
        let workspace_a = app.workspaces[0].id.clone();
        let workspace_b = WorkspaceId::new();

        for index in 0..(MAX_COMMAND_ACTIVITIES + 20) {
            app.command_started(
                workspace_a.clone(),
                format!("a-{index}"),
                format!("a-command-{index}"),
                false,
            );
        }
        for index in 0..(MAX_COMMAND_ACTIVITIES + 10) {
            app.command_started(
                workspace_b.clone(),
                format!("b-{index}"),
                format!("b-command-{index}"),
                false,
            );
        }

        assert_eq!(
            app.command_activities
                .iter()
                .filter(|activity| activity.workspace_id == workspace_a)
                .count(),
            MAX_COMMAND_ACTIVITIES
        );
        assert_eq!(
            app.command_activities
                .iter()
                .filter(|activity| activity.workspace_id == workspace_b)
                .count(),
            MAX_COMMAND_ACTIVITIES
        );
        assert!(app.command_activities.iter().any(|activity| {
            activity.workspace_id == workspace_a && activity.command == "a-command-20"
        }));
        assert!(app.command_activities.iter().any(|activity| {
            activity.workspace_id == workspace_b && activity.command == "b-command-10"
        }));

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn workspace_flows_and_connection_status_are_isolated() {
        let (mut app, workspace, config_path) = test_app("moondesk-workspace-flow-isolation");
        let workspace_a = app.workspaces[0].id.clone();
        let workspace_b = WorkspaceId::new();
        app.workspace_runtimes
            .insert(workspace_b.clone(), Arc::new(WorkspaceRuntime::default()));

        app.apply_server_ui_event(ServerUiEvent::RecordFlow {
            workspace_id: workspace_a.clone(),
            flow_id: "stateless".into(),
            events: vec!["initialize".into()],
            direction: FlowDirection::Forward,
        });
        app.apply_server_ui_event(ServerUiEvent::RecordFlow {
            workspace_id: workspace_b.clone(),
            flow_id: "stateless".into(),
            events: vec!["tools/list".into()],
            direction: FlowDirection::Forward,
        });
        assert_eq!(app.flows.len(), 2);
        assert!(
            app.flows
                .iter()
                .any(|flow| flow.flow_id == format!("{}:stateless", workspace_a))
        );
        assert!(
            app.flows
                .iter()
                .any(|flow| flow.flow_id == format!("{}:stateless", workspace_b))
        );

        app.apply_server_ui_event(ServerUiEvent::SetRemoteConnected {
            workspace_id: workspace_a.clone(),
            connected: true,
        });
        app.apply_server_ui_event(ServerUiEvent::SetRemoteConnected {
            workspace_id: workspace_b.clone(),
            connected: true,
        });
        app.apply_server_ui_event(ServerUiEvent::SetRemoteConnected {
            workspace_id: workspace_b.clone(),
            connected: false,
        });
        assert!(app.remote_connected);
        assert!(
            app.workspace_runtimes
                .get(&workspace_a)
                .is_some_and(|runtime| runtime.remote_connected())
        );
        assert!(
            app.workspace_runtimes
                .get(&workspace_b)
                .is_some_and(|runtime| !runtime.remote_connected())
        );

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn clear_remote_connection_state_resets_every_workspace() {
        let (mut app, workspace, config_path) = test_app("moondesk-clear-remote-state");
        let workspace_a = app.workspaces[0].id.clone();
        let workspace_b = WorkspaceId::new();
        app.workspace_runtimes
            .insert(workspace_b.clone(), Arc::new(WorkspaceRuntime::default()));

        for workspace_id in [&workspace_a, &workspace_b] {
            let runtime = app
                .workspace_runtimes
                .get(workspace_id)
                .expect("workspace runtime");
            runtime.set_remote_connected(true);
            runtime.mark_remote_activity(99);
        }
        app.remote_connected = true;
        app.last_remote_activity_ms = Some(99);

        app.clear_remote_connection_state();

        assert!(!app.remote_connected);
        assert_eq!(app.last_remote_activity_ms, None);
        for runtime in app.workspace_runtimes.values() {
            assert!(!runtime.remote_connected());
            assert_eq!(runtime.last_remote_activity_ms(), None);
        }

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }

    #[test]
    fn record_flow_tool_call_after_close_does_not_reactivate_bootstrap_status() {
        let (mut app, workspace, config_path) = test_app("moondesk-flow-after-close");

        app.record_flow(
            "stateless",
            &["initialize".to_string()],
            FlowDirection::Forward,
        );
        app.begin_flow_close("stateless");
        app.record_flow(
            "stateless",
            &["tools/call:run_command".to_string()],
            FlowDirection::Forward,
        );

        let flow = app.flows.first().expect("missing flow");
        assert!(!flow.bootstrap_status_active);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(workspace);
    }
    #[tokio::test]
    async fn workspace_connector_identity_survives_persistence_and_reload() {
        let (mut app, primary_root, config_path) = test_app("moondesk-workspace-url-stability");
        let alternate_launch_root = std::env::temp_dir().join(format!(
            "moondesk-workspace-url-stability-launch-{}",
            Uuid::new_v4()
        ));
        let secondary_root = std::env::temp_dir().join(format!(
            "moondesk-workspace-url-stability-secondary-{}",
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(&alternate_launch_root).expect("create alternate launch root");
        std::fs::create_dir_all(&secondary_root).expect("create secondary workspace");

        app.set_ngrok_domain(Some("stable-test.ngrok-free.app".into()));
        app.persist_state().expect("persist stable ngrok domain");
        let primary_id = app.workspaces[0].id.clone();
        let primary_slug = app.workspaces[0].mcp_slug.clone();
        let primary_url = app.public_mcp_url().expect("primary connector URL");
        let worker_slug = app.worker_mcp_slug.clone();
        let worker_url = app
            .worker_public_mcp_url()
            .expect("generalized Worker connector URL");
        let state = Arc::new(Mutex::new(app));

        let secondary = add_workspace(&state, "Secondary".into(), secondary_root.clone())
            .await
            .expect("add secondary workspace");
        rename_workspace(&state, &secondary.id, "Secondary Renamed".into())
            .await
            .expect("rename secondary workspace");
        let secondary_slug = secondary.mcp_slug.clone();
        let secondary_url = format!("https://stable-test.ngrok-free.app/{secondary_slug}/mcp");
        drop(state);

        let reloaded = AppState::from_config_path(
            8787,
            alternate_launch_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("reload persisted workspace registry");

        assert_eq!(
            reloaded.ngrok_domain.as_deref(),
            Some("stable-test.ngrok-free.app")
        );
        assert_eq!(reloaded.workspaces[0].id, primary_id);
        assert_eq!(reloaded.workspaces[0].mcp_slug, primary_slug);
        assert_eq!(reloaded.worker_mcp_slug, worker_slug);
        assert_eq!(
            reloaded.public_mcp_url().as_deref(),
            Some(primary_url.as_str())
        );
        assert_eq!(
            reloaded.worker_public_mcp_url().as_deref(),
            Some(worker_url.as_str())
        );
        let reloaded_secondary = reloaded
            .workspaces
            .iter()
            .find(|workspace| workspace.id == secondary.id)
            .expect("reloaded secondary workspace");
        assert_eq!(reloaded_secondary.name, "Secondary Renamed");
        assert_eq!(reloaded_secondary.mcp_slug, secondary_slug);
        assert_eq!(
            format!(
                "https://{}/{}/mcp",
                reloaded.ngrok_domain.as_deref().expect("persisted domain"),
                reloaded_secondary.mcp_slug
            ),
            secondary_url
        );

        let _ = std::fs::remove_dir_all(secondary_root);
        let _ = std::fs::remove_dir_all(alternate_launch_root);
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(primary_root);
    }

    #[tokio::test]
    async fn workspace_lifecycle_mutations_persist_transactionally() {
        let (app, primary_root, config_path) = test_app("moondesk-workspace-lifecycle");
        let state = Arc::new(Mutex::new(app));
        let worker_slug = state.lock().await.worker_mcp_slug.clone();
        let secondary_root =
            std::env::temp_dir().join(format!("moondesk-workspace-secondary-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&secondary_root).expect("create secondary workspace");

        let added = add_workspace(&state, "Secondary".into(), secondary_root.clone())
            .await
            .expect("add workspace");
        assert_eq!(state.lock().await.workspaces.len(), 2);

        rename_workspace(&state, &added.id, "Renamed".into())
            .await
            .expect("rename workspace");
        let old_slug = added.mcp_slug.clone();
        let new_slug = rotate_workspace_secret(&state, &added.id)
            .await
            .expect("rotate workspace secret");
        assert_ne!(old_slug, new_slug);
        assert_eq!(state.lock().await.worker_mcp_slug, worker_slug);

        let saved = AppConfig::load_from_path(&config_path).expect("load persisted registry");
        let persisted = saved
            .workspaces
            .iter()
            .find(|workspace| workspace.id == added.id)
            .expect("persisted workspace");
        assert_eq!(persisted.name, "Renamed");
        assert_eq!(persisted.mcp_slug, new_slug);
        assert_eq!(saved.worker_mcp_slug.as_deref(), Some(worker_slug.as_str()));
        assert!(
            !saved
                .workspaces
                .iter()
                .any(|workspace| workspace.mcp_slug == old_slug)
        );

        let _ = std::fs::remove_dir_all(secondary_root);
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(primary_root);
    }

    #[tokio::test]
    async fn concurrent_workspace_additions_do_not_overwrite_each_other() {
        let (app, primary_root, config_path) = test_app("moondesk-workspace-concurrent-add");
        let state = Arc::new(Mutex::new(app));
        let root_a = std::env::temp_dir().join(format!(
            "moondesk-workspace-concurrent-a-{}",
            Uuid::new_v4()
        ));
        let root_b = std::env::temp_dir().join(format!(
            "moondesk-workspace-concurrent-b-{}",
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root_a).expect("create workspace A");
        std::fs::create_dir_all(&root_b).expect("create workspace B");

        let (added_a, added_b) = tokio::join!(
            add_workspace(&state, "Workspace A".into(), root_a.clone()),
            add_workspace(&state, "Workspace B".into(), root_b.clone())
        );
        let added_a = added_a.expect("add workspace A");
        let added_b = added_b.expect("add workspace B");
        assert_ne!(added_a.id, added_b.id);

        let app = state.lock().await;
        assert_eq!(app.workspaces.len(), 3);
        assert!(
            app.workspaces
                .iter()
                .any(|workspace| workspace.id == added_a.id)
        );
        assert!(
            app.workspaces
                .iter()
                .any(|workspace| workspace.id == added_b.id)
        );
        drop(app);

        let saved = AppConfig::load_from_path(&config_path).expect("load concurrent registry");
        assert_eq!(saved.workspaces.len(), 3);
        assert!(
            saved
                .workspaces
                .iter()
                .any(|workspace| workspace.id == added_a.id)
        );
        assert!(
            saved
                .workspaces
                .iter()
                .any(|workspace| workspace.id == added_b.id)
        );

        let _ = std::fs::remove_dir_all(root_a);
        let _ = std::fs::remove_dir_all(root_b);
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(primary_root);
    }

    #[tokio::test]
    async fn failed_workspace_persistence_does_not_publish_registry_changes() {
        let (mut app, primary_root, original_config_path) =
            test_app("moondesk-workspace-persist-failure");
        let blocked_parent = primary_root.join("blocked-config-parent");
        std::fs::write(&blocked_parent, "not a directory").expect("create blocked config parent");
        app.config_path = blocked_parent.join(APP_CONFIG_FILE_NAME);
        let original_workspace_id = app.workspaces[0].id.clone();
        let state = Arc::new(Mutex::new(app));
        let secondary_root = std::env::temp_dir().join(format!(
            "moondesk-workspace-persist-failure-secondary-{}",
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(&secondary_root).expect("create secondary workspace");

        let error = add_workspace(&state, "Secondary".into(), secondary_root.clone())
            .await
            .expect_err("failed registry persistence must reject workspace addition");
        assert!(matches!(error, AddWorkspaceError::Persistence(_)));
        assert!(
            error
                .to_string()
                .contains("failed to persist workspace registry")
        );

        let app = state.lock().await;
        assert_eq!(app.workspaces.len(), 1);
        assert_eq!(app.workspaces[0].id, original_workspace_id);
        assert_eq!(app.workspace_runtimes.len(), 1);
        assert!(
            !app.workspaces
                .iter()
                .any(|workspace| workspace.root == secondary_root)
        );
        drop(app);

        let _ = std::fs::remove_dir_all(secondary_root);
        let _ = std::fs::remove_file(original_config_path);
        let _ = std::fs::remove_file(blocked_parent);
        let _ = std::fs::remove_dir_all(primary_root);
    }

    #[tokio::test]
    async fn workspace_removal_revokes_cancels_drains_and_purges() {
        let (app, primary_root, config_path) = test_app("moondesk-workspace-remove");
        let state = Arc::new(Mutex::new(app));
        let secondary_root = std::env::temp_dir().join(format!(
            "moondesk-workspace-remove-secondary-{}",
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(&secondary_root).expect("create secondary workspace");
        let added = add_workspace(&state, "Secondary".into(), secondary_root.clone())
            .await
            .expect("add workspace");

        let (primary_id, worker_broker, managed_chat_broker) = {
            let app = state.lock().await;
            (
                app.workspaces[0].id.clone(),
                app.worker_broker.clone(),
                app.managed_chat_broker.clone(),
            )
        };
        let primary_anchor = crate::workers::types::ChatIdentity::from_openai_meta(
            Some("remove-test"),
            "primary-anchor",
        );
        let secondary_anchor = crate::workers::types::ChatIdentity::from_openai_meta(
            Some("remove-test"),
            "secondary-anchor",
        );
        worker_broker
            .spawn_worker(crate::workers::broker::SpawnWorkerRequest {
                operation_id: crate::workers::types::OperationId::new(),
                workspace_id: primary_id.clone(),
                anchor_identity: primary_anchor.clone(),
                label: "primary worker".into(),
                assignment: "survive workspace removal".into(),
                context: String::new(),
                execution_profile: crate::managed_chat::types::ChatExecutionProfile::default(),
            })
            .await
            .expect("seed primary worker family");
        worker_broker
            .spawn_worker(crate::workers::broker::SpawnWorkerRequest {
                operation_id: crate::workers::types::OperationId::new(),
                workspace_id: added.id.clone(),
                anchor_identity: secondary_anchor.clone(),
                label: "secondary worker".into(),
                assignment: "purge with workspace".into(),
                context: String::new(),
                execution_profile: crate::managed_chat::types::ChatExecutionProfile::default(),
            })
            .await
            .expect("seed secondary worker family");
        for (workspace_id, dedupe_key, marker) in [
            (primary_id.clone(), "remove-test-primary", "primary-marker"),
            (
                added.id.clone(),
                "remove-test-secondary",
                "secondary-marker",
            ),
        ] {
            managed_chat_broker
                .enqueue(crate::managed_chat::broker::EnqueueManagedChatRequest {
                    dedupe_key: dedupe_key.into(),
                    launch: crate::managed_chat::types::ManagedChatLaunch {
                        workspace_id,
                        purpose: crate::managed_chat::types::ManagedChatPurpose::Worker,
                        execution_profile:
                            crate::managed_chat::types::ChatExecutionProfile::default(),
                        opening_message: format!("workspace removal probe {marker}"),
                        task_marker: marker.into(),
                        thread_key: Some(format!("worker:{marker}")),
                        open_mode: crate::managed_chat::types::ManagedChatOpenMode::NewThread,
                        existing_conversation_url: None,
                        anchor_session_digest: None,
                    },
                })
                .await
                .expect("seed managed-chat command");
        }

        {
            let mut app = state.lock().await;
            let primary_id = app.workspaces[0].id.clone();
            app.log_workspace(primary_id.clone(), "INFO", "primary survives".into());
            app.log_workspace(added.id.clone(), "INFO", "secondary removed".into());
            app.apply_server_ui_event(ServerUiEvent::CommandStarted {
                workspace_id: added.id.clone(),
                activity_id: "secondary-command".into(),
                command: "echo secondary".into(),
                background: false,
            });
            app.apply_server_ui_event(ServerUiEvent::RecordFlow {
                workspace_id: added.id.clone(),
                flow_id: "stateless".into(),
                events: vec!["initialize".into()],
                direction: FlowDirection::Forward,
            });
            app.apply_server_ui_event(ServerUiEvent::IncrementRequestCount {
                workspace_id: added.id.clone(),
            });
            app.apply_server_ui_event(ServerUiEvent::SetRemoteConnected {
                workspace_id: added.id.clone(),
                connected: true,
            });
            assert!(app.remote_connected);
            assert!(app.last_remote_activity_ms.is_some());
        }

        let (runtime, manager) = {
            let app = state.lock().await;
            (
                app.workspace_runtimes
                    .get(&added.id)
                    .cloned()
                    .expect("workspace runtime"),
                app.command_jobs.clone(),
            )
        };
        let lease = runtime
            .try_acquire()
            .expect("acquire in-flight request lease");
        let command = if cfg!(windows) {
            "Start-Sleep -Seconds 5"
        } else {
            "sleep 5"
        };
        let started = manager
            .start_for_workspace(
                &added.id,
                command.to_string(),
                secondary_root.clone(),
                10_000,
                None,
            )
            .await
            .expect("start workspace job");

        let mut removal = Box::pin(remove_workspace(&state, &added.id));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut removal)
                .await
                .is_err(),
            "removal must wait for the existing request lease"
        );
        assert!(!runtime.accepting_requests());
        assert!(runtime.try_acquire().is_none());
        assert_eq!(runtime.in_flight_requests(), 1);
        let still_running = manager
            .poll_for_workspace(&added.id, &started.snapshot.job_id, 0, 0)
            .await
            .expect("existing job remains visible while removal is reversible");
        assert_eq!(
            still_running.state,
            crate::command_jobs::CommandJobState::Running
        );
        let late_start_error = manager
            .start_for_workspace(
                &added.id,
                command.to_string(),
                secondary_root.clone(),
                10_000,
                None,
            )
            .await
            .expect_err("pre-revocation request must not start a new job during removal");
        assert!(late_start_error.contains("workspace removal is in progress"));

        drop(lease);
        removal.await.expect("remove workspace after drain");

        {
            let app = state.lock().await;
            assert_eq!(app.workspaces.len(), 1);
            assert!(
                !app.workspaces
                    .iter()
                    .any(|workspace| workspace.id == added.id)
            );
            assert!(!app.workspace_runtimes.contains_key(&added.id));
            assert!(
                app.logs
                    .iter()
                    .all(|entry| entry.workspace_id.as_ref() != Some(&added.id)),
                "removed workspace logs must be purged"
            );
            assert!(
                app.logs
                    .iter()
                    .any(|entry| entry.message == "primary survives"),
                "other workspace logs must be preserved"
            );
            assert!(
                app.command_activities
                    .iter()
                    .all(|activity| activity.workspace_id != added.id),
                "removed workspace command history must be purged"
            );
            let removed_flow_prefix = format!("{}:", added.id.as_str());
            assert!(
                app.flows
                    .iter()
                    .all(|flow| !flow.flow_id.starts_with(&removed_flow_prefix)),
                "removed workspace flows must be purged"
            );
            assert!(
                app.flow_bootstrap_progress
                    .keys()
                    .all(|flow_id| !flow_id.starts_with(&removed_flow_prefix)),
                "removed workspace bootstrap state must be purged"
            );
            assert!(!app.remote_connected);
            assert_eq!(app.last_remote_activity_ms, None);
        }
        let worker_snapshot = worker_broker.snapshot().await;
        assert!(
            worker_snapshot
                .families
                .values()
                .any(|family| family.workspace_id == primary_id),
            "primary workspace worker family must survive secondary removal"
        );
        assert!(
            worker_snapshot
                .families
                .values()
                .all(|family| family.workspace_id != added.id),
            "removed workspace worker families must be purged"
        );
        let managed_snapshot = managed_chat_broker.snapshot().await;
        assert!(
            managed_snapshot
                .commands
                .values()
                .any(|command| command.launch.workspace_id == primary_id),
            "primary workspace managed-chat commands must survive secondary removal"
        );
        assert!(
            managed_snapshot
                .commands
                .values()
                .all(|command| command.launch.workspace_id != added.id),
            "removed workspace managed-chat commands must be purged"
        );
        assert!(
            manager
                .poll_for_workspace(&added.id, &started.snapshot.job_id, 0, 0)
                .await
                .is_err(),
            "removed workspace retained jobs must be purged"
        );
        let saved = AppConfig::load_from_path(&config_path).expect("load registry after remove");
        assert_eq!(saved.workspaces.len(), 1);
        assert!(
            !saved
                .workspaces
                .iter()
                .any(|workspace| workspace.id == added.id)
        );

        let _ = std::fs::remove_dir_all(secondary_root);
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(primary_root);
    }

    #[tokio::test]
    async fn failed_workspace_removal_persistence_keeps_running_jobs_and_reenables_workspace() {
        let (app, primary_root, original_config_path) =
            test_app("moondesk-workspace-remove-persist-failure");
        let state = Arc::new(Mutex::new(app));
        let secondary_root = std::env::temp_dir().join(format!(
            "moondesk-workspace-remove-persist-failure-secondary-{}",
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(&secondary_root).expect("create secondary workspace");
        let added = add_workspace(&state, "Secondary".into(), secondary_root.clone())
            .await
            .expect("add workspace");

        let blocked_parent = primary_root.join("blocked-remove-config-parent");
        std::fs::write(&blocked_parent, "not a directory").expect("create blocked config parent");
        {
            let mut app = state.lock().await;
            app.config_path = blocked_parent.join(APP_CONFIG_FILE_NAME);
        }

        let (runtime, manager) = {
            let app = state.lock().await;
            (
                app.workspace_runtimes
                    .get(&added.id)
                    .cloned()
                    .expect("workspace runtime"),
                app.command_jobs.clone(),
            )
        };
        let command = if cfg!(windows) {
            "Start-Sleep -Seconds 5"
        } else {
            "sleep 5"
        };
        let started = manager
            .start_for_workspace(
                &added.id,
                command.to_string(),
                secondary_root.clone(),
                10_000,
                None,
            )
            .await
            .expect("start workspace job");

        let error = remove_workspace(&state, &added.id)
            .await
            .expect_err("removal persistence must fail");
        assert!(error.contains("workspace removal was not persisted"));
        assert!(runtime.accepting_requests());
        assert!(runtime.try_acquire().is_some());
        let snapshot = manager
            .poll_for_workspace(&added.id, &started.snapshot.job_id, 0, 0)
            .await
            .expect("running job must survive failed removal");
        assert_eq!(
            snapshot.state,
            crate::command_jobs::CommandJobState::Running,
            "failed removal must not cancel an existing background job"
        );
        assert!(
            state
                .lock()
                .await
                .workspaces
                .iter()
                .any(|workspace| workspace.id == added.id),
            "failed removal must keep the workspace registered"
        );

        manager
            .cancel_workspace(&added.id)
            .await
            .expect("cancel surviving test job");
        let _ = std::fs::remove_file(original_config_path);
        let _ = std::fs::remove_file(blocked_parent);
        let _ = std::fs::remove_dir_all(secondary_root);
        let _ = std::fs::remove_dir_all(primary_root);
    }

    #[tokio::test]
    async fn primary_workspace_can_be_removed_and_secondary_is_promoted() {
        let (app, primary_root, config_path) = test_app("moondesk-primary-workspace-remove");
        let primary_id = app.workspaces[0].id.clone();
        let state = Arc::new(Mutex::new(app));
        let secondary_root = std::env::temp_dir().join(format!(
            "moondesk-primary-workspace-remove-secondary-{}",
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(&secondary_root).expect("create secondary workspace");
        let added = add_workspace(&state, "Secondary".into(), secondary_root.clone())
            .await
            .expect("add secondary workspace");

        remove_workspace(&state, &primary_id)
            .await
            .expect("remove primary workspace");

        {
            let app = state.lock().await;
            assert_eq!(app.workspaces.len(), 1);
            assert_eq!(app.workspaces[0].id, added.id);
            assert_eq!(app.mcp_slug, added.mcp_slug);
            assert_eq!(app.workspace_root, added.root.to_string_lossy());
        }
        let saved = AppConfig::load_from_path(&config_path).expect("reload persisted registry");
        assert_eq!(saved.workspaces.len(), 1);
        assert_eq!(saved.workspaces[0].id, added.id);

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(secondary_root);
        let _ = std::fs::remove_dir_all(primary_root);
    }

    #[test]
    fn fresh_registry_bootstrap_rejects_protected_launch_root() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let config_root =
            std::env::temp_dir().join(format!("moondesk-protected-bootstrap-{unique}"));
        std::fs::create_dir_all(&config_root).expect("create config root");
        let config_path = config_root.join(APP_CONFIG_FILE_NAME);
        let current = workspaces::canonicalize_existing_workspace_root(
            &std::env::current_dir().expect("resolve current directory"),
        )
        .expect("canonicalize current directory");
        let protected_root = current
            .ancestors()
            .last()
            .expect("current directory must have a filesystem root")
            .to_path_buf();

        let error = match AppState::from_config_path(
            8787,
            protected_root.to_string_lossy().into_owned(),
            config_path.clone(),
        ) {
            Ok(_) => panic!("protected launch root must not bootstrap a workspace registry"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains("protected operating-system directory")
        );
        assert!(!config_path.exists());

        let _ = std::fs::remove_dir_all(config_root);
    }

    #[test]
    fn persisted_protected_workspace_loads_for_removal_but_hides_primary_connector_url() {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let config_root =
            std::env::temp_dir().join(format!("moondesk-protected-workspace-recovery-{unique}"));
        std::fs::create_dir_all(&config_root).expect("create config root");
        let config_path = config_root.join(APP_CONFIG_FILE_NAME);
        let current = workspaces::canonicalize_existing_workspace_root(
            &std::env::current_dir().expect("resolve current directory"),
        )
        .expect("canonicalize current directory");
        let protected_root = current
            .ancestors()
            .last()
            .expect("current directory must have a filesystem root")
            .to_path_buf();
        let workspace = WorkspaceConfig {
            id: WorkspaceId::new(),
            name: "Protected".into(),
            root: protected_root.clone(),
            mcp_slug: workspaces::generate_mcp_slug(),
        };
        let config = AppConfig {
            config_version: CURRENT_CONFIG_VERSION,
            workspaces: vec![workspace],
            ngrok_domain: Some("protected-test.ngrok-free.dev".into()),
            ..AppConfig::default()
        };
        config
            .save_to_path(&config_path)
            .expect("save protected registry");

        let app = AppState::from_config_path(
            8787,
            config_root.to_string_lossy().into_owned(),
            config_path.clone(),
        )
        .expect("existing protected registry must load so the user can remove it");
        assert_eq!(
            workspaces::workspace_availability(&app.workspaces[0].root),
            workspaces::WorkspaceAvailability::Protected
        );
        assert!(app.public_mcp_url().is_none());

        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(config_root);
    }

    #[tokio::test]
    async fn final_workspace_can_be_replaced_with_nested_project_atomically() {
        let (mut app, broad_root, config_path) = test_app("moondesk-final-workspace-replace");
        let original = app.workspaces[0].clone();
        let project_root = broad_root.join("Downloads").join("GrindLens");
        std::fs::create_dir_all(&project_root).expect("create nested project workspace");
        let broad_sentinel = broad_root.join("keep-user-file.txt");
        let project_sentinel = project_root.join("keep-project-file.txt");
        std::fs::write(&broad_sentinel, "keep broad file").expect("write broad sentinel");
        std::fs::write(&project_sentinel, "keep project file").expect("write project sentinel");
        app.log_workspace(original.id.clone(), "INFO", "retired workspace log".into());
        let state = Arc::new(Mutex::new(app));

        let overlap = add_workspace(&state, "GrindLens".into(), project_root.clone())
            .await
            .expect_err("nested workspace addition must remain blocked");
        assert!(matches!(overlap, AddWorkspaceError::Validation(_)));
        assert!(
            overlap
                .to_string()
                .contains("workspace roots must not overlap")
        );

        let replacement = replace_final_workspace(
            &state,
            &original.id,
            "GrindLens".into(),
            project_root.clone(),
        )
        .await
        .expect("replace final broad workspace with nested project");
        let canonical_project = workspaces::canonicalize_existing_workspace_root(&project_root)
            .expect("canonicalize replacement project");

        assert_ne!(replacement.id, original.id);
        assert_ne!(replacement.mcp_slug, original.mcp_slug);
        assert_eq!(replacement.root, canonical_project);
        {
            let app = state.lock().await;
            assert_eq!(app.workspaces, vec![replacement.clone()]);
            assert_eq!(app.mcp_slug, replacement.mcp_slug);
            assert_eq!(app.workspace_root, canonical_project.to_string_lossy());
            assert!(!app.workspace_runtimes.contains_key(&original.id));
            assert!(
                app.workspace_runtimes[&replacement.id].accepting_requests(),
                "replacement workspace must start with an accepting runtime"
            );
            assert!(
                app.logs
                    .iter()
                    .all(|entry| entry.workspace_id.as_ref() != Some(&original.id)),
                "retired workspace observability must be purged"
            );
        }

        let saved = AppConfig::load_from_path(&config_path).expect("reload replaced registry");
        assert_eq!(saved.workspaces, vec![replacement]);
        assert!(
            broad_sentinel.is_file(),
            "replacement must not delete user files"
        );
        assert!(
            project_sentinel.is_file(),
            "replacement must not delete project files"
        );

        let _ = std::fs::remove_dir_all(broad_root);
    }

    #[tokio::test]
    async fn replacement_fences_retired_companion_commands_until_deferred_purge() {
        let (app, broad_root, _config_path) =
            test_app("moondesk-final-workspace-replace-command-fence");
        let original = app.workspaces[0].clone();
        let managed_chat_broker = app.managed_chat_broker.clone();
        let state = Arc::new(Mutex::new(app));
        let project_root = broad_root.join("project");
        std::fs::create_dir_all(&project_root).expect("create replacement project");

        let launch = |marker: &str| crate::managed_chat::types::ManagedChatLaunch {
            workspace_id: original.id.clone(),
            purpose: crate::managed_chat::types::ManagedChatPurpose::Worker,
            execution_profile: crate::managed_chat::types::ChatExecutionProfile::default(),
            opening_message: format!("replacement fence probe {marker}"),
            task_marker: marker.into(),
            thread_key: Some(format!("worker:{marker}")),
            open_mode: crate::managed_chat::types::ManagedChatOpenMode::NewThread,
            existing_conversation_url: None,
            anchor_session_digest: None,
        };
        let leased = managed_chat_broker
            .enqueue(crate::managed_chat::broker::EnqueueManagedChatRequest {
                dedupe_key: "replacement-fence-leased".into(),
                launch: launch("leased"),
            })
            .await
            .expect("enqueue leased retired-workspace command");
        let offer = managed_chat_broker
            .redeem("extension-a", 100)
            .await
            .expect("redeem retired-workspace probe")
            .expect("retired-workspace probe lease");
        assert_eq!(offer.command.id, leased.id);
        let lease_id = offer
            .command
            .lease
            .as_ref()
            .expect("retired-workspace probe lease id")
            .lease_id
            .clone();
        managed_chat_broker
            .enqueue(crate::managed_chat::broker::EnqueueManagedChatRequest {
                dedupe_key: "replacement-fence-queued".into(),
                launch: launch("queued"),
            })
            .await
            .expect("enqueue queued retired-workspace command");

        managed_chat_broker.fail_next_commit_for_test();
        let replacement =
            replace_final_workspace(&state, &original.id, "Project".into(), project_root)
                .await
                .expect("replace workspace despite deferred managed-chat cleanup");
        let active_workspace_ids = std::collections::HashSet::from([replacement.id]);

        assert!(
            managed_chat_broker
                .redeem_for_scope("extension-b", 200, None, Some(&active_workspace_ids),)
                .await
                .expect("scope-filter retired commands")
                .is_none(),
            "queued commands from the retired workspace must not be offered"
        );
        let error = managed_chat_broker
            .mark_send_started_for_scope(
                &leased.id,
                &lease_id,
                "extension-a",
                Some(&active_workspace_ids),
            )
            .await
            .expect_err("leased retired-workspace command must not cross Send");
        assert_eq!(
            error.to_string(),
            "managed chat command belongs to a retired workspace"
        );
        assert_eq!(
            managed_chat_broker.snapshot().await.commands.len(),
            2,
            "injected purge failure must leave stale commands for retry coverage"
        );

        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if managed_chat_broker.snapshot().await.commands.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("deferred managed-chat purge must eventually finish");

        let _ = std::fs::remove_dir_all(broad_root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_replacement_waiting_for_worker_lifecycle_restores_original() {
        let (app, broad_root, config_path) =
            test_app("moondesk-final-workspace-replace-lifecycle-cancel");
        let original = app.workspaces[0].clone();
        let runtime = app.workspace_runtimes[&original.id].clone();
        let state = Arc::new(Mutex::new(app));
        let project_root = broad_root.join("project");
        std::fs::create_dir_all(&project_root).expect("create replacement project");

        let lifecycle_guard = workers::WORKER_LIFECYCLE_LOCK.lock().await;
        let task_state = state.clone();
        let workspace_id = original.id.clone();
        let replacement = tokio::spawn(async move {
            replace_final_workspace(&task_state, &workspace_id, "Project".into(), project_root)
                .await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while runtime.accepting_requests() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("replacement must revoke the runtime before waiting for lifecycle ownership");

        replacement.abort();
        assert!(
            replacement
                .await
                .expect_err("caller task must abort")
                .is_cancelled()
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while !runtime.accepting_requests() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("caller cancellation must restore the original runtime without the lifecycle lock");
        {
            let app = state.lock().await;
            assert_eq!(app.workspaces, vec![original.clone()]);
            assert!(app.workspace_runtimes.contains_key(&original.id));
        }
        assert_eq!(
            AppConfig::load_from_path(&config_path)
                .expect("reload unchanged registry")
                .workspaces,
            vec![original]
        );

        drop(lifecycle_guard);
        let _ = std::fs::remove_dir_all(broad_root);
    }

    #[tokio::test]
    async fn failed_final_workspace_replacement_persistence_preserves_original() {
        let (mut app, broad_root, original_config_path) =
            test_app("moondesk-final-workspace-replace-persist-failure");
        let original = app.workspaces[0].clone();
        let project_root = broad_root.join("project");
        std::fs::create_dir_all(&project_root).expect("create replacement project");
        let blocked_parent = broad_root.join("blocked-replacement-config-parent");
        std::fs::write(&blocked_parent, "not a directory").expect("create blocked config parent");
        app.config_path = blocked_parent.join(APP_CONFIG_FILE_NAME);
        let runtime = app.workspace_runtimes[&original.id].clone();
        let state = Arc::new(Mutex::new(app));

        let error = replace_final_workspace(&state, &original.id, "Project".into(), project_root)
            .await
            .expect_err("replacement persistence must fail safely");
        assert!(error.contains("workspace replacement was not persisted"));
        assert!(runtime.accepting_requests());
        assert!(runtime.try_acquire().is_some());
        {
            let app = state.lock().await;
            assert_eq!(app.workspaces, vec![original.clone()]);
            assert_eq!(app.workspace_runtimes.len(), 1);
            assert!(app.workspace_runtimes.contains_key(&original.id));
        }
        let saved =
            AppConfig::load_from_path(&original_config_path).expect("reload original registry");
        assert_eq!(saved.workspaces, vec![original]);

        let _ = std::fs::remove_file(blocked_parent);
        let _ = std::fs::remove_dir_all(broad_root);
    }

    #[tokio::test]
    async fn final_workspace_replacement_rejects_same_folder() {
        let (app, root, config_path) = test_app("moondesk-final-workspace-replace-same");
        let original = app.workspaces[0].clone();
        let runtime = app.workspace_runtimes[&original.id].clone();
        let state = Arc::new(Mutex::new(app));

        let error =
            replace_final_workspace(&state, &original.id, "Renamed only".into(), root.join("."))
                .await
                .expect_err("same folder must not be treated as a replacement");
        assert_eq!(error, "replacement workspace must use a different folder");
        assert!(runtime.accepting_requests());
        assert_eq!(state.lock().await.workspaces, vec![original.clone()]);
        assert_eq!(
            AppConfig::load_from_path(&config_path)
                .expect("reload unchanged registry")
                .workspaces,
            vec![original]
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn final_workspace_replacement_requires_exactly_one_workspace() {
        let (app, primary_root, config_path) = test_app("moondesk-final-workspace-replace-count");
        let primary_id = app.workspaces[0].id.clone();
        let state = Arc::new(Mutex::new(app));
        let secondary_root = std::env::temp_dir().join(format!(
            "moondesk-final-workspace-replace-count-secondary-{}",
            Uuid::new_v4()
        ));
        let replacement_root = std::env::temp_dir().join(format!(
            "moondesk-final-workspace-replace-count-target-{}",
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(&secondary_root).expect("create secondary workspace");
        std::fs::create_dir_all(&replacement_root).expect("create replacement target");
        add_workspace(&state, "Secondary".into(), secondary_root.clone())
            .await
            .expect("add secondary workspace");

        let error = replace_final_workspace(
            &state,
            &primary_id,
            "Replacement".into(),
            replacement_root.clone(),
        )
        .await
        .expect_err("replacement must be limited to the final workspace");
        assert_eq!(
            error,
            "final workspace replacement requires exactly one registered workspace"
        );
        assert_eq!(state.lock().await.workspaces.len(), 2);
        assert_eq!(
            AppConfig::load_from_path(&config_path)
                .expect("reload unchanged multi-workspace registry")
                .workspaces
                .len(),
            2
        );

        let _ = std::fs::remove_dir_all(replacement_root);
        let _ = std::fs::remove_dir_all(secondary_root);
        let _ = std::fs::remove_dir_all(primary_root);
    }

    #[tokio::test]
    async fn final_workspace_cannot_be_removed() {
        let (app, root, config_path) = test_app("moondesk-final-workspace-remove");
        let workspace_id = app.workspaces[0].id.clone();
        let state = Arc::new(Mutex::new(app));
        assert_eq!(
            remove_workspace(&state, &workspace_id)
                .await
                .expect_err("final workspace removal must fail"),
            "cannot remove the final workspace"
        );
        assert!(state.lock().await.workspace_runtimes[&workspace_id].accepting_requests());
        let _ = std::fs::remove_file(config_path);
        let _ = std::fs::remove_dir_all(root);
    }
}
