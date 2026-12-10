use crate::command;

mod move_fs;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod move_long_path_tests;
use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use regex::{Regex, RegexBuilder};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};

pub const DEFAULT_READ_LINES: usize = 200;
pub const MAX_READ_LINES: usize = 1000;
pub const MAX_READ_BYTES: usize = 128 * 1024;
const MAX_WRITE_BYTES: usize = 512 * 1024;
const DEFAULT_LIST_LIMIT: usize = 200;
const HARD_LIST_LIMIT: usize = 1000;
const DEFAULT_SEARCH_LIMIT: usize = 50;
const HARD_SEARCH_LIMIT: usize = 500;
const HARD_SEARCH_CONTEXT_LINES: usize = 20;
const MAX_SEARCH_RESPONSE_BYTES: usize = 128 * 1024;
const MAX_SEARCH_LINE_BYTES: usize = 4 * 1024;
const MAX_SEARCH_SCAN_LINE_BYTES: usize = 1024 * 1024;
const MAX_SEARCH_CANDIDATE_FILES: usize = 100_000;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListFilesEntry {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub depth: usize,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListFilesOutput {
    pub path: String,
    pub item_count: usize,
    pub directory_count: usize,
    pub file_count: usize,
    pub other_count: usize,
    pub truncated: bool,
    pub limit: usize,
    pub entries: Vec<ListFilesEntry>,
}

impl ListFilesOutput {
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("path: {}\n", self.path));
        out.push_str(&format!("items: {}\n\n", self.item_count));
        out.push_str(
            &self
                .entries
                .iter()
                .map(|entry| match entry.kind.as_str() {
                    "dir" => format!("dir  {}/", entry.path),
                    "file" => format!("file {}", entry.path),
                    _ => format!("other {}", entry.path),
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
        if self.truncated {
            out.push_str(&format!("\n\n[truncated at {} items]", self.limit));
        }
        out
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadFileOutput {
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
    pub start_byte: Option<u64>,
    pub end_byte: Option<u64>,
    pub text: String,
    pub next_start_line: Option<usize>,
    pub next_start_byte: Option<u64>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchTextEntry {
    pub path: String,
    pub line: usize,
    pub text: String,
    pub is_context: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchTextOutput {
    pub pattern: String,
    pub path: String,
    pub backend: String,
    pub backend_note: String,
    pub match_count: usize,
    pub truncated: bool,
    pub limit: usize,
    pub results: Vec<SearchTextEntry>,
}

impl SearchTextOutput {
    pub fn render_text(&self) -> (String, bool) {
        if self.results.is_empty() {
            return ("(no matches)".to_string(), self.truncated);
        }

        let mut out = String::new();
        let mut current_path: Option<&str> = None;
        let mut truncated = self.truncated;

        for entry in &self.results {
            let mut chunk = String::new();
            let path_changed = current_path != Some(entry.path.as_str());
            if path_changed {
                if !out.is_empty() {
                    chunk.push('\n');
                }
                chunk.push_str(&entry.path);
                chunk.push('\n');
            }

            let (entry_text, line_truncated) =
                truncate_utf8_bytes(&entry.text, MAX_SEARCH_LINE_BYTES);
            truncated |= line_truncated;
            let separator = if entry.is_context { '-' } else { ':' };
            chunk.push_str(&format!("{}{} {}\n", entry.line, separator, entry_text));

            if out.len().saturating_add(chunk.len()) > MAX_SEARCH_RESPONSE_BYTES {
                truncated = true;
                break;
            }
            out.push_str(&chunk);
            if path_changed {
                current_path = Some(entry.path.as_str());
            }
        }

        if truncated {
            let marker = "[truncated; narrow the search or request more specific results]\n";
            if out.len().saturating_add(marker.len()) <= MAX_SEARCH_RESPONSE_BYTES {
                out.push_str(marker);
            }
        }
        (out.trim_end().to_string(), truncated)
    }
}

fn truncate_utf8_bytes(value: &str, max_bytes: usize) -> (&str, bool) {
    if value.len() <= max_bytes {
        return (value, false);
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    (&value[..end], true)
}

pub struct SearchTextOptions<'a> {
    pub pattern: &'a str,
    pub path: Option<&'a str>,
    pub glob: Option<&'a str>,
    pub fixed_strings: bool,
    pub case_insensitive: bool,
    pub context: Option<usize>,
    pub before: Option<usize>,
    pub after: Option<usize>,
    pub max_matches: Option<usize>,
    pub max_matches_per_file: Option<usize>,
    pub include_hidden: bool,
    pub no_ignore: bool,
}

#[derive(Clone, Copy)]
struct ResolvedSearchTextOptions<'a> {
    pattern: &'a str,
    glob: Option<&'a str>,
    fixed_strings: bool,
    case_insensitive: bool,
    before: usize,
    after: usize,
    max_matches: usize,
    max_matches_per_file: Option<usize>,
    include_hidden: bool,
    no_ignore: bool,
}

#[derive(Debug)]
enum SearchBackendError {
    Unavailable,
    Failed(String),
    CleanupFailed(String),
}

fn preserve_search_error(
    primary: SearchBackendError,
    cleanup: std::io::Result<()>,
) -> SearchBackendError {
    match cleanup {
        Ok(()) => primary,
        Err(cleanup) => {
            let message = match primary {
                SearchBackendError::Unavailable => "Search program unavailable".into(),
                SearchBackendError::Failed(message)
                | SearchBackendError::CleanupFailed(message) => message,
            };
            SearchBackendError::CleanupFailed(format!("{message}; cleanup also failed: {cleanup}"))
        }
    }
}

enum SearchMatcher {
    Fixed {
        pattern: String,
        case_insensitive: bool,
    },
    Regex(Regex),
}

impl SearchMatcher {
    fn new(options: ResolvedSearchTextOptions<'_>) -> Result<Self, String> {
        if options.fixed_strings {
            let pattern = if options.case_insensitive {
                options.pattern.to_lowercase()
            } else {
                options.pattern.to_string()
            };
            return Ok(Self::Fixed {
                pattern,
                case_insensitive: options.case_insensitive,
            });
        }

        let regex = RegexBuilder::new(options.pattern)
            .case_insensitive(options.case_insensitive)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self::Regex(regex))
    }

    fn is_match(&self, line: &str) -> bool {
        match self {
            Self::Fixed {
                pattern,
                case_insensitive,
            } => {
                if *case_insensitive {
                    line.to_lowercase().contains(pattern)
                } else {
                    line.contains(pattern)
                }
            }
            Self::Regex(regex) => regex.is_match(line),
        }
    }
}

fn workspace_root_path(workspace_root: &str) -> Result<PathBuf, String> {
    Path::new(workspace_root)
        .canonicalize()
        .map(command::normalize_windows_verbatim_path)
        .map_err(|e| e.to_string())
}

fn to_workspace_relative(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".into(),
        Ok(rel) => tool_path_string(rel),
        Err(_) => tool_path_string(path),
    }
}

fn tool_path_string(path: &Path) -> String {
    let path = path.display().to_string();
    #[cfg(windows)]
    {
        path.replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        path
    }
}

fn safe_limit(value: Option<usize>, default_value: usize, hard_max: usize) -> usize {
    value.unwrap_or(default_value).clamp(1, hard_max)
}

fn resolve_target_path(workspace_root: &str, path: &str) -> Result<PathBuf, String> {
    command::resolve_workspace_path(workspace_root, Some(path))
}

fn resolve_read_target_path(workspace_root: &str, path: &str) -> Result<PathBuf, String> {
    let requested = Path::new(path);
    if requested.is_absolute() {
        return requested
            .canonicalize()
            .map(command::normalize_windows_verbatim_path)
            .map_err(|e| e.to_string());
    }
    resolve_target_path(workspace_root, path)
}

pub fn read_file(
    workspace_root: &str,
    path: &str,
    start_line: usize,
    max_lines: usize,
) -> Result<ReadFileOutput, String> {
    if start_line == 0 {
        return Err("start_line must be at least 1".into());
    }
    if !(1..=MAX_READ_LINES).contains(&max_lines) {
        return Err(format!("max_lines must be between 1 and {MAX_READ_LINES}"));
    }

    let target = resolve_read_target_path(workspace_root, path)?;
    if !target.exists() {
        return Err(format!("File not found: {}", target.display()));
    }
    if !target.is_file() {
        return Err(format!("Not a file: {}", target.display()));
    }

    let file = fs::File::open(&target).map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(file);
    let mut current_line = 1_usize;
    let mut returned_lines = 0_usize;
    let mut end_line = start_line.saturating_sub(1);
    let mut next_start_line = None;
    let mut text = String::new();
    let mut line = String::new();
    let mut byte_offset = 0_u64;

    loop {
        line.clear();
        let line_start_byte = byte_offset;
        let read_n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if read_n == 0 {
            break;
        }
        byte_offset = byte_offset.saturating_add(read_n as u64);
        if current_line < start_line {
            current_line += 1;
            continue;
        }
        if returned_lines >= max_lines {
            next_start_line = Some(current_line);
            break;
        }
        if line.len() > MAX_READ_BYTES && returned_lines == 0 {
            let mut output =
                read_file_byte_chunk_from_target(&target, line_start_byte, MAX_READ_BYTES)?;
            output.start_line = Some(current_line);
            output.end_line = Some(current_line);
            return Ok(output);
        }
        if text.len().saturating_add(line.len()) > MAX_READ_BYTES {
            next_start_line = Some(current_line);
            break;
        }

        text.push_str(&line);
        returned_lines += 1;
        end_line = current_line;
        current_line += 1;
    }

    if returned_lines == 0 && next_start_line.is_none() && start_line > 1 {
        return Err(format!(
            "start_line {start_line} is past the end of the file"
        ));
    }

    Ok(ReadFileOutput {
        start_line: Some(start_line),
        end_line: Some(end_line),
        start_byte: None,
        end_byte: None,
        text,
        next_start_line,
        next_start_byte: None,
    })
}

pub fn read_file_bytes(
    workspace_root: &str,
    path: &str,
    start_byte: u64,
    max_bytes: usize,
) -> Result<ReadFileOutput, String> {
    if !(4..=MAX_READ_BYTES).contains(&max_bytes) {
        return Err(format!("max_bytes must be between 4 and {MAX_READ_BYTES}"));
    }

    let target = resolve_read_target_path(workspace_root, path)?;
    if !target.exists() {
        return Err(format!("File not found: {}", target.display()));
    }
    if !target.is_file() {
        return Err(format!("Not a file: {}", target.display()));
    }

    read_file_byte_chunk_from_target(&target, start_byte, max_bytes)
}

fn read_file_byte_chunk_from_target(
    target: &Path,
    start_byte: u64,
    max_bytes: usize,
) -> Result<ReadFileOutput, String> {
    let size_bytes = target.metadata().map_err(|e| e.to_string())?.len();
    if start_byte > size_bytes {
        return Err(format!(
            "start_byte {start_byte} is past the end of the file ({size_bytes} bytes)"
        ));
    }

    let mut file = fs::File::open(target).map_err(|e| e.to_string())?;
    file.seek(SeekFrom::Start(start_byte))
        .map_err(|e| e.to_string())?;
    let mut data = Vec::with_capacity(max_bytes);
    file.take(max_bytes as u64)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;

    let consumed = readable_utf8_prefix_len(&data);
    let text = String::from_utf8_lossy(&data[..consumed]).into_owned();
    let end_byte = start_byte.saturating_add(consumed as u64);
    let next_start_byte = (end_byte < size_bytes).then_some(end_byte);

    Ok(ReadFileOutput {
        start_line: None,
        end_line: None,
        start_byte: Some(start_byte),
        end_byte: Some(end_byte),
        text,
        next_start_line: None,
        next_start_byte,
    })
}

fn readable_utf8_prefix_len(data: &[u8]) -> usize {
    match std::str::from_utf8(data) {
        Ok(_) => data.len(),
        Err(error) if error.error_len().is_none() && error.valid_up_to() > 0 => error.valid_up_to(),
        Err(_) => data.len(),
    }
}

pub fn write_file(
    workspace_root: &str,
    path: &str,
    content: &str,
    create_dirs: bool,
) -> Result<String, String> {
    if content.len() > MAX_WRITE_BYTES {
        return Err(format!(
            "Content too large: {} bytes (max {})",
            content.len(),
            MAX_WRITE_BYTES
        ));
    }

    let root = workspace_root_path(workspace_root)?;
    let target = resolve_target_path(workspace_root, path)?;
    if let Some(parent) = target.parent()
        && !parent.exists()
    {
        if create_dirs {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        } else {
            return Err(format!(
                "Parent directory does not exist: {} (set create_dirs=true)",
                parent.display()
            ));
        }
    }

    fs::write(&target, content).map_err(|e| e.to_string())?;
    Ok(format!(
        "wrote {} bytes to {}",
        content.len(),
        to_workspace_relative(&root, &target)
    ))
}

pub fn list_files_filtered(
    workspace_root: &str,
    path: Option<&str>,
    include_hidden: bool,
    limit: Option<usize>,
    filter: command::FileListingFilter,
) -> Result<ListFilesOutput, String> {
    let root = workspace_root_path(workspace_root)?;
    let start = command::resolve_workspace_path(workspace_root, path)?;
    if !start.exists() {
        return Err(format!("Path not found: {}", start.display()));
    }
    if !start.is_dir() {
        return Err(format!("Not a directory: {}", start.display()));
    }

    let max_items = safe_limit(limit, DEFAULT_LIST_LIMIT, HARD_LIST_LIMIT);
    let mut queue = VecDeque::new();
    queue.push_back(start.clone());

    let mut entries: Vec<ListFilesEntry> = Vec::new();
    let mut directory_count: usize = 0;
    let mut file_count: usize = 0;
    let mut other_count: usize = 0;
    let mut truncated = false;

    while let Some(dir) = queue.pop_front() {
        let mut dir_entries = fs::read_dir(&dir)
            .map_err(|e| e.to_string())?
            .map(|entry_res| {
                let entry = entry_res.map_err(|e| e.to_string())?;
                let name = entry.file_name().to_string_lossy().to_string();
                Ok((name, entry))
            })
            .collect::<Result<Vec<_>, String>>()?;
        dir_entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, entry) in dir_entries {
            if !include_hidden && name.starts_with('.') {
                continue;
            }

            let path = entry.path();
            let ft = entry.file_type().map_err(|e| e.to_string())?;
            let rel = to_workspace_relative(&root, &path);
            let rel_from_start = path.strip_prefix(&start).unwrap_or(path.as_path());
            let depth = rel_from_start.components().count().saturating_sub(1);

            if ft.is_dir() {
                if matches!(
                    filter,
                    command::FileListingFilter::All | command::FileListingFilter::DirectoriesOnly
                ) {
                    directory_count += 1;
                    entries.push(ListFilesEntry {
                        path: rel,
                        name,
                        kind: "dir".into(),
                        depth,
                    });
                }
                queue.push_back(path);
            } else if ft.is_file() {
                if matches!(
                    filter,
                    command::FileListingFilter::All | command::FileListingFilter::FilesOnly
                ) {
                    file_count += 1;
                    entries.push(ListFilesEntry {
                        path: rel,
                        name,
                        kind: "file".into(),
                        depth,
                    });
                }
            } else {
                if matches!(filter, command::FileListingFilter::All) {
                    other_count += 1;
                    entries.push(ListFilesEntry {
                        path: rel,
                        name,
                        kind: "other".into(),
                        depth,
                    });
                }
            }

            if entries.len() >= max_items {
                truncated = true;
                break;
            }
        }

        if truncated {
            break;
        }
    }

    Ok(ListFilesOutput {
        path: to_workspace_relative(&root, &start),
        item_count: entries.len(),
        directory_count,
        file_count,
        other_count,
        truncated,
        limit: max_items,
        entries,
    })
}

pub fn search_text(
    workspace_root: &str,
    options: SearchTextOptions<'_>,
) -> Result<SearchTextOutput, String> {
    if options.pattern.trim().is_empty() {
        return Err("Pattern must not be empty".into());
    }

    let root = workspace_root_path(workspace_root)?;
    let start = command::resolve_workspace_path(workspace_root, options.path)?;
    if !start.exists() {
        return Err(format!("Path not found: {}", start.display()));
    }
    if !start.is_dir() && !start.is_file() {
        return Err(format!("Not a file or directory: {}", start.display()));
    }

    validate_search_context(options.context, "context")?;
    validate_search_context(options.before, "before")?;
    validate_search_context(options.after, "after")?;
    let max_matches =
        validate_search_limit(options.max_matches, "max_matches", DEFAULT_SEARCH_LIMIT)?;
    let max_matches_per_file =
        validate_optional_search_limit(options.max_matches_per_file, "max_matches_per_file")?;
    let (before, after) = match options.context {
        Some(value) => (value, value),
        None => (options.before.unwrap_or(0), options.after.unwrap_or(0)),
    };
    let resolved = ResolvedSearchTextOptions {
        pattern: options.pattern,
        glob: options.glob.filter(|value| !value.trim().is_empty()),
        fixed_strings: options.fixed_strings,
        case_insensitive: options.case_insensitive,
        before,
        after,
        max_matches,
        max_matches_per_file,
        include_hidden: options.include_hidden,
        no_ignore: options.no_ignore,
    };

    if command_available("rg")? {
        return search_text_rg(&root, &start, resolved).map_err(|e| match e {
            SearchBackendError::Unavailable => "ripgrep disappeared while running search".into(),
            SearchBackendError::Failed(message) | SearchBackendError::CleanupFailed(message) => {
                message
            }
        });
    }
    if command_available("grep")? {
        match search_text_grep(&root, &start, resolved) {
            Ok(output) => return Ok(output),
            Err(SearchBackendError::Unavailable) => {}
            // Do not turn incomplete process cleanup into a successful fallback.
            Err(SearchBackendError::CleanupFailed(message)) => return Err(message),
            Err(SearchBackendError::Failed(message)) => {
                return search_text_rust(
                    &root,
                    &start,
                    resolved,
                    format!("rg not found; grep failed ({message}); used built-in search"),
                );
            }
        }
    }

    search_text_rust(
        &root,
        &start,
        resolved,
        "rg and grep not found; used built-in search".into(),
    )
}

const SEARCH_PROGRAM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug)]
struct SearchProgramOutput {
    status: std::process::ExitStatus,
    stderr: Vec<u8>,
}

fn finish_search_before_deadline<T>(
    deadline: std::time::Instant,
    result: Result<T, SearchBackendError>,
) -> Result<T, SearchBackendError> {
    // Cleanup can finish after the deadline even when parsing failed before it.
    // Only a successful operation may become a timeout at this final boundary.
    if result.is_ok() && std::time::Instant::now() >= deadline {
        Err(SearchBackendError::Failed(
            "Search process timed out".into(),
        ))
    } else {
        result
    }
}

async fn search_before_deadline<T>(
    deadline: std::time::Instant,
    operation: impl std::future::Future<Output = Result<T, SearchBackendError>>,
) -> Result<T, SearchBackendError> {
    let result = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), operation)
        .await
        .unwrap_or_else(|_| {
            Err(SearchBackendError::Failed(
                "Search process timed out".into(),
            ))
        });
    // Tokio accepts an immediately ready future even after its deadline.
    // Its successful result still has to satisfy this operation's total budget.
    finish_search_before_deadline(deadline, result)
}

fn run_search_program(
    command: ProcessCommand,
    deadline: std::time::Instant,
    mut on_line: impl FnMut(String, bool, bool) -> Result<bool, SearchBackendError> + Send,
) -> Result<SearchProgramOutput, SearchBackendError> {
    if std::time::Instant::now() >= deadline {
        return Err(SearchBackendError::Failed(
            "Search process timed out".into(),
        ));
    }
    // The public search API is synchronous. A scoped worker keeps its borrowed
    // streaming callback valid without nesting a runtime on an async caller.
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| SearchBackendError::Failed(error.to_string()))?;
                runtime.block_on(async {
                    if std::time::Instant::now() >= deadline {
                        return Err(SearchBackendError::Failed(
                            "Search process timed out".into(),
                        ));
                    }
                    let mut child = crate::process_runner::spawn_owned_program(
                        tokio::process::Command::from(command),
                    )
                    .map_err(|error| {
                        if error.kind() == std::io::ErrorKind::NotFound {
                            SearchBackendError::Unavailable
                        } else {
                            SearchBackendError::Failed(error.to_string())
                        }
                    })?;
                    if std::time::Instant::now() >= deadline {
                        return Err(preserve_search_error(
                            SearchBackendError::Failed("Search process timed out".into()),
                            crate::process_runner::terminate_owned_program(&mut child).await,
                        ));
                    }
                    drop(child.take_stdin());
                    let stdout = child.take_stdout().ok_or_else(|| {
                        SearchBackendError::Failed("Search stdout unavailable".into())
                    })?;
                    let stderr = child.take_stderr().ok_or_else(|| {
                        SearchBackendError::Failed("Search stderr unavailable".into())
                    })?;
                    let result = search_before_deadline(deadline, async {
                        let consume_stdout = async {
                            let mut reader = tokio::io::BufReader::new(stdout);
                            while let Some((line, binary, truncated)) =
                                read_bounded_search_line_async(&mut reader)
                                    .await
                                    .map_err(SearchBackendError::Failed)?
                            {
                                if !on_line(line, binary, truncated)? {
                                    child.terminate_tree().await;
                                    break;
                                }
                            }
                            child
                                .wait()
                                .await
                                .map_err(|error| SearchBackendError::Failed(error.to_string()))
                        };
                        let consume_stderr = async {
                            crate::process_runner::read_program_output(
                                stderr,
                                crate::process_runner::ProgramOutputLimit::Truncate(
                                    MAX_SEARCH_RESPONSE_BYTES,
                                ),
                            )
                            .await
                            .map(|(bytes, _)| bytes)
                            .map_err(|error| SearchBackendError::Failed(error.to_string()))
                        };
                        let (status, stderr) = tokio::try_join!(consume_stdout, consume_stderr)?;
                        Ok(SearchProgramOutput { status, stderr })
                    })
                    .await;
                    let result = match result {
                        Err(primary) => Err(preserve_search_error(
                            primary,
                            crate::process_runner::terminate_owned_program(&mut child).await,
                        )),
                        Ok(output) => {
                            child.disarm().await;
                            Ok(output)
                        }
                    };
                    finish_search_before_deadline(deadline, result)
                })
            })
            .join()
            .map_err(|_| SearchBackendError::Failed("Search process worker failed".into()))?
    })
}

async fn read_bounded_search_line_async<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<(String, bool, bool)>, String> {
    use tokio::io::AsyncBufReadExt as _;
    let mut kept = Vec::with_capacity(MAX_SEARCH_LINE_BYTES);
    let mut saw_any = false;
    let mut binary = false;
    let mut scan_truncated = false;
    loop {
        let available = reader.fill_buf().await.map_err(|error| error.to_string())?;
        if available.is_empty() {
            break;
        }
        saw_any = true;
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consume_len = newline.map_or(available.len(), |index| index + 1);
        let chunk = &available[..consume_len];
        binary |= chunk.contains(&0);
        let content = if newline.is_some() {
            &chunk[..chunk.len().saturating_sub(1)]
        } else {
            chunk
        };
        let remaining = MAX_SEARCH_SCAN_LINE_BYTES.saturating_sub(kept.len());
        let copy_len = remaining.min(content.len());
        kept.extend_from_slice(&content[..copy_len]);
        scan_truncated |= copy_len < content.len();
        reader.consume(consume_len);
        if newline.is_some() {
            break;
        }
    }
    if !saw_any {
        return Ok(None);
    }
    if kept.last() == Some(&b'\r') {
        kept.pop();
    }
    Ok(Some((
        String::from_utf8_lossy(&kept).into_owned(),
        binary,
        scan_truncated,
    )))
}

fn command_probe_available<T>(result: std::io::Result<T>) -> Result<bool, String> {
    match result {
        Ok(_) => Ok(true),
        Err(error) if crate::process_runner::program_cleanup_failed(&error) => {
            Err(format!("Search program probe failed: {error}"))
        }
        Err(_) => Ok(false),
    }
}

fn command_available(program: &str) -> Result<bool, String> {
    let mut command = ProcessCommand::new(program);
    command.arg("--version");
    command_probe_available(crate::process_runner::capture_owned_program_blocking(
        command,
        std::time::Duration::from_secs(5),
        crate::process_runner::ProgramOutputLimit::Truncate(0),
    ))
}

fn search_text_rg(
    root: &Path,
    start: &Path,
    options: ResolvedSearchTextOptions<'_>,
) -> Result<SearchTextOutput, SearchBackendError> {
    // Keep the fast ripgrep backend under the same candidate-file ceiling as
    // the grep and Rust fallbacks so a broad search cannot bypass the bound.
    collect_search_files(root, start, options).map_err(SearchBackendError::Failed)?;

    let mut command = ProcessCommand::new("rg");
    command
        .current_dir(root)
        .arg("--json")
        .arg("--line-number")
        .arg("--with-filename")
        .arg("--no-heading")
        .arg("--no-messages")
        .arg("--color")
        .arg("never");
    if options.fixed_strings {
        command.arg("--fixed-strings");
    }
    if options.case_insensitive {
        command.arg("--ignore-case");
    }
    if options.include_hidden {
        command.arg("--hidden");
    }
    if options.no_ignore {
        command.arg("--no-ignore");
    }
    if let Some(glob) = options.glob {
        command.arg("--glob").arg(glob);
    }
    if let Some(value) = options.max_matches_per_file {
        command.arg("--max-count").arg(value.to_string());
    }
    if options.before == options.after && options.before > 0 {
        command.arg("--context").arg(options.before.to_string());
    } else {
        if options.before > 0 {
            command
                .arg("--before-context")
                .arg(options.before.to_string());
        }
        if options.after > 0 {
            command
                .arg("--after-context")
                .arg(options.after.to_string());
        }
    }
    let include_context = options.before > 0 || options.after > 0;
    command.arg("--regexp").arg(options.pattern).arg(start);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut results: Vec<SearchTextEntry> = Vec::new();
    let mut returned_matches = 0_usize;
    let mut truncated = false;
    let mut killed_early = false;
    let mut oversized_record_seen = false;
    let output = run_search_program(
        command,
        std::time::Instant::now() + SEARCH_PROGRAM_TIMEOUT,
        |line, _, scan_truncated| {
            if scan_truncated {
                oversized_record_seen = true;
                truncated = true;
                return Ok(true);
            }
            let event: Value = serde_json::from_str(line.trim_end()).map_err(|error| {
                SearchBackendError::Failed(format!("Failed to parse ripgrep JSON output: {error}"))
            })?;
            match event.get("type").and_then(Value::as_str) {
                Some("match") => {
                    if returned_matches >= options.max_matches {
                        truncated = true;
                        killed_early = true;
                        return Ok(false);
                    }
                    results.push(
                        parse_rg_search_entry(root, &event, false)
                            .map_err(SearchBackendError::Failed)?,
                    );
                    returned_matches += 1;
                }
                Some("context") if include_context => {
                    results.push(
                        parse_rg_search_entry(root, &event, true)
                            .map_err(SearchBackendError::Failed)?,
                    );
                }
                _ => {}
            }
            Ok(true)
        },
    )?;
    let status_code = output.status.code().unwrap_or(2);
    if !killed_early && status_code != 0 && status_code != 1 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        return Err(SearchBackendError::Failed(if message.is_empty() {
            format!("ripgrep exited with status {status_code}")
        } else {
            message.to_string()
        }));
    }

    let backend_note = if oversized_record_seen {
        "oversized ripgrep JSON records were skipped after a bounded 1 MiB prefix".into()
    } else {
        String::new()
    };
    Ok(SearchTextOutput {
        pattern: options.pattern.to_string(),
        path: to_workspace_relative(root, start),
        backend: "rg".into(),
        backend_note,
        match_count: returned_matches,
        truncated,
        limit: options.max_matches,
        results,
    })
}

fn search_text_grep(
    root: &Path,
    start: &Path,
    options: ResolvedSearchTextOptions<'_>,
) -> Result<SearchTextOutput, SearchBackendError> {
    let files = collect_search_files(root, start, options)
        .map_err(|e| SearchBackendError::Failed(e.to_string()))?;
    let mut results = Vec::new();
    let mut returned_matches = 0_usize;
    let mut truncated = false;
    let mut bounded_long_line_seen = false;
    let deadline = std::time::Instant::now() + SEARCH_PROGRAM_TIMEOUT;

    for file in files.iter() {
        let remaining_matches = options.max_matches.saturating_sub(returned_matches);
        let probe_limit = remaining_matches.saturating_add(1);
        let file_match_limit = options
            .max_matches_per_file
            .map(|value| value.min(probe_limit))
            .unwrap_or(probe_limit);
        let mut command = ProcessCommand::new("grep");
        command
            .current_dir(root)
            .arg("-n")
            .arg("-I")
            .arg("-m")
            .arg(file_match_limit.to_string());
        if options.fixed_strings {
            command.arg("-F");
        } else {
            command.arg("-E");
        }
        if options.case_insensitive {
            command.arg("-i");
        }
        if options.before == options.after && options.before > 0 {
            command.arg("-C").arg(options.before.to_string());
        } else {
            if options.before > 0 {
                command.arg("-B").arg(options.before.to_string());
            }
            if options.after > 0 {
                command.arg("-A").arg(options.after.to_string());
            }
        }
        command.arg("--").arg(options.pattern).arg(file);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut file_matches = 0_usize;
        let output = run_search_program(command, deadline, |line, _, scan_truncated| {
            bounded_long_line_seen |= scan_truncated;
            if line == "--" {
                return Ok(true);
            }
            let Some(entry) = parse_grep_search_entry(root, file, &line) else {
                return Ok(true);
            };
            if !entry.is_context {
                if returned_matches >= options.max_matches {
                    truncated = true;
                    return Ok(false);
                }
                if options
                    .max_matches_per_file
                    .is_some_and(|limit| file_matches >= limit)
                {
                    return Ok(true);
                }
                file_matches = file_matches.saturating_add(1);
                returned_matches = returned_matches.saturating_add(1);
            }
            results.push(entry);
            Ok(true)
        })?;
        let status = output.status;
        let stderr = output.stderr;
        let status_code = status.code().unwrap_or(2);
        if !truncated && status_code != 0 && status_code != 1 {
            let stderr = String::from_utf8_lossy(&stderr);
            let message = stderr.trim();
            return Err(SearchBackendError::Failed(if message.is_empty() {
                format!("grep exited with status {status_code}")
            } else {
                message.to_string()
            }));
        }
        if truncated {
            break;
        }
    }

    let mut backend_note = "rg not found; used grep".to_string();
    if bounded_long_line_seen {
        backend_note.push_str("; very long lines are scanned through a bounded 1 MiB prefix");
    }
    Ok(SearchTextOutput {
        pattern: options.pattern.to_string(),
        path: to_workspace_relative(root, start),
        backend: "grep".into(),
        backend_note,
        match_count: returned_matches,
        truncated: truncated || bounded_long_line_seen,
        limit: options.max_matches,
        results,
    })
}

fn read_bounded_search_line<R: BufRead>(
    reader: &mut R,
) -> Result<Option<(String, bool, bool)>, String> {
    let mut kept = Vec::with_capacity(MAX_SEARCH_LINE_BYTES);
    let mut saw_any = false;
    let mut binary = false;
    let mut scan_truncated = false;

    loop {
        let available = reader.fill_buf().map_err(|error| error.to_string())?;
        if available.is_empty() {
            break;
        }
        saw_any = true;
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consume_len = newline.map_or(available.len(), |index| index + 1);
        let chunk = &available[..consume_len];
        binary |= chunk.contains(&0);
        let content = if newline.is_some() {
            &chunk[..chunk.len().saturating_sub(1)]
        } else {
            chunk
        };
        let remaining = MAX_SEARCH_SCAN_LINE_BYTES.saturating_sub(kept.len());
        let copy_len = remaining.min(content.len());
        kept.extend_from_slice(&content[..copy_len]);
        scan_truncated |= copy_len < content.len();
        reader.consume(consume_len);
        if newline.is_some() {
            break;
        }
    }

    if !saw_any {
        return Ok(None);
    }
    if kept.last() == Some(&b'\r') {
        kept.pop();
    }
    Ok(Some((
        String::from_utf8_lossy(&kept).into_owned(),
        binary,
        scan_truncated,
    )))
}

fn search_text_rust(
    root: &Path,
    start: &Path,
    options: ResolvedSearchTextOptions<'_>,
    mut backend_note: String,
) -> Result<SearchTextOutput, String> {
    let matcher = SearchMatcher::new(options)?;
    let files = collect_search_files(root, start, options)?;
    let mut results = Vec::new();
    let mut returned_matches = 0_usize;
    let mut truncated = false;
    let mut bounded_long_line_seen = false;

    'files: for file in &files {
        let mut reader = BufReader::new(fs::File::open(file).map_err(|error| error.to_string())?);
        let rel = to_workspace_relative(root, file);
        let mut before_lines: VecDeque<(usize, String)> = VecDeque::new();
        let mut selected: BTreeMap<usize, (String, bool)> = BTreeMap::new();
        let mut file_matches = 0usize;
        let mut after_remaining = 0usize;
        let mut line_number = 0usize;
        let mut binary_file = false;

        while let Some((line, binary, scan_truncated)) = read_bounded_search_line(&mut reader)? {
            line_number = line_number.saturating_add(1);
            bounded_long_line_seen |= scan_truncated;
            if binary {
                binary_file = true;
                break;
            }

            let per_file_available = options
                .max_matches_per_file
                .is_none_or(|limit| file_matches < limit);
            let matched = per_file_available && matcher.is_match(&line);
            if matched {
                if returned_matches >= options.max_matches {
                    truncated = true;
                    break;
                }
                for (context_line, context_text) in &before_lines {
                    selected
                        .entry(*context_line)
                        .or_insert_with(|| (context_text.clone(), true));
                }
                selected.insert(line_number, (line.clone(), false));
                file_matches = file_matches.saturating_add(1);
                returned_matches = returned_matches.saturating_add(1);
                after_remaining = options.after;
            } else if after_remaining > 0 {
                selected
                    .entry(line_number)
                    .or_insert_with(|| (line.clone(), true));
                after_remaining -= 1;
            }

            if options.before > 0 {
                before_lines.push_back((line_number, line));
                while before_lines.len() > options.before {
                    before_lines.pop_front();
                }
            }

            if options
                .max_matches_per_file
                .is_some_and(|limit| file_matches >= limit)
                && after_remaining == 0
            {
                break;
            }
        }

        if binary_file {
            continue;
        }
        results.extend(
            selected
                .into_iter()
                .map(|(line, (text, is_context))| SearchTextEntry {
                    path: rel.clone(),
                    line,
                    text,
                    is_context,
                }),
        );
        if truncated {
            break 'files;
        }
    }

    if bounded_long_line_seen {
        if !backend_note.is_empty() {
            backend_note.push_str("; ");
        }
        backend_note.push_str("very long lines are scanned through a bounded 1 MiB prefix");
    }

    Ok(SearchTextOutput {
        pattern: options.pattern.to_string(),
        path: to_workspace_relative(root, start),
        backend: "rust".into(),
        backend_note,
        match_count: returned_matches,
        truncated: truncated || bounded_long_line_seen,
        limit: options.max_matches,
        results,
    })
}

fn validate_search_limit(
    value: Option<usize>,
    name: &str,
    default_value: usize,
) -> Result<usize, String> {
    match value {
        Some(value) if value == 0 || value > HARD_SEARCH_LIMIT => {
            Err(format!("{name} must be between 1 and {HARD_SEARCH_LIMIT}"))
        }
        Some(value) => Ok(value),
        None => Ok(default_value),
    }
}

fn validate_optional_search_limit(
    value: Option<usize>,
    name: &str,
) -> Result<Option<usize>, String> {
    match value {
        Some(value) if value == 0 || value > HARD_SEARCH_LIMIT => {
            Err(format!("{name} must be between 1 and {HARD_SEARCH_LIMIT}"))
        }
        Some(value) => Ok(Some(value)),
        None => Ok(None),
    }
}

fn validate_search_context(value: Option<usize>, name: &str) -> Result<(), String> {
    if let Some(value) = value
        && value > HARD_SEARCH_CONTEXT_LINES
    {
        return Err(format!(
            "{name} must be between 0 and {HARD_SEARCH_CONTEXT_LINES}"
        ));
    }
    Ok(())
}

fn parse_rg_search_entry(
    root: &Path,
    event: &Value,
    is_context: bool,
) -> Result<SearchTextEntry, String> {
    let data = event
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| "ripgrep JSON event is missing data".to_string())?;
    let raw_path = data
        .get("path")
        .and_then(|path| path.get("text"))
        .and_then(Value::as_str)
        .ok_or_else(|| "ripgrep JSON event is missing path text".to_string())?;
    let line = data
        .get("line_number")
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| "ripgrep JSON event is missing line number".to_string())?;
    let text = data
        .get("lines")
        .and_then(|lines| lines.get("text"))
        .and_then(Value::as_str)
        .ok_or_else(|| "ripgrep JSON event is missing line text".to_string())?
        .trim_end_matches(['\r', '\n'])
        .to_string();
    let path = PathBuf::from(raw_path);
    let absolute_path = if path.is_absolute() {
        path
    } else {
        root.join(path)
    };

    Ok(SearchTextEntry {
        path: to_workspace_relative(root, &absolute_path),
        line,
        text,
        is_context,
    })
}

fn parse_grep_search_entry(root: &Path, file: &Path, line: &str) -> Option<SearchTextEntry> {
    let (line_number, separator, text) = parse_grep_line_prefix(line)?;
    Some(SearchTextEntry {
        path: to_workspace_relative(root, file),
        line: line_number,
        text: text.to_string(),
        is_context: separator == '-',
    })
}

fn parse_grep_line_prefix(line: &str) -> Option<(usize, char, &str)> {
    let mut digits_end = 0_usize;
    for (idx, ch) in line.char_indices() {
        if ch.is_ascii_digit() {
            digits_end = idx + ch.len_utf8();
            continue;
        }
        if digits_end == 0 || (ch != ':' && ch != '-') {
            return None;
        }
        let line_number = line[..digits_end].parse::<usize>().ok()?;
        let text_start = idx + ch.len_utf8();
        return Some((line_number, ch, &line[text_start..]));
    }
    None
}

fn collect_search_files(
    root: &Path,
    start: &Path,
    options: ResolvedSearchTextOptions<'_>,
) -> Result<Vec<PathBuf>, String> {
    let glob = compile_search_glob(options.glob)?;
    let mut builder = WalkBuilder::new(start);
    builder
        .hidden(!options.include_hidden)
        .parents(!options.no_ignore)
        .ignore(!options.no_ignore)
        .git_global(!options.no_ignore)
        .git_ignore(!options.no_ignore)
        .git_exclude(!options.no_ignore);

    let mut files = Vec::new();
    for entry_result in builder.build() {
        let entry = entry_result.map_err(|e| e.to_string())?;
        let path = entry.path();
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        if let Some(glob) = glob.as_ref() {
            let rel = path.strip_prefix(root).unwrap_or(path);
            let rel_for_glob = rel.to_string_lossy().replace('\\', "/");
            if !glob.is_match(&rel_for_glob) {
                continue;
            }
        }
        if files.len() >= MAX_SEARCH_CANDIDATE_FILES {
            return Err(format!(
                "search matched more than {MAX_SEARCH_CANDIDATE_FILES} candidate files; narrow path or glob"
            ));
        }
        files.push(path.to_path_buf());
    }
    files.sort();
    Ok(files)
}

fn compile_search_glob(glob: Option<&str>) -> Result<Option<GlobSet>, String> {
    let Some(glob) = glob else {
        return Ok(None);
    };
    let mut builder = GlobSetBuilder::new();
    builder.add(Glob::new(glob).map_err(|e| e.to_string())?);
    if !glob.contains('/') && !glob.contains('\\') {
        builder.add(Glob::new(&format!("**/{glob}")).map_err(|e| e.to_string())?);
    }
    builder.build().map(Some).map_err(|e| e.to_string())
}

pub fn delete_path(workspace_root: &str, path: &str, recursive: bool) -> Result<String, String> {
    let root = workspace_root_path(workspace_root)?;
    let target = resolve_target_path(workspace_root, path)?;

    if target == root {
        return Err(
            "Refusing to delete the workspace root. Delete an explicit child path instead."
                .to_string(),
        );
    }

    if !target.exists() {
        return Err(format!("Path not found: {}", target.display()));
    }

    let meta = fs::symlink_metadata(&target).map_err(|e| e.to_string())?;
    let ft = meta.file_type();
    if ft.is_dir() {
        if recursive {
            fs::remove_dir_all(&target).map_err(|e| e.to_string())?;
            Ok(format!(
                "deleted directory recursively: {}",
                to_workspace_relative(&root, &target)
            ))
        } else {
            fs::remove_dir(&target).map_err(|e| e.to_string())?;
            Ok(format!(
                "deleted empty directory: {}",
                to_workspace_relative(&root, &target)
            ))
        }
    } else {
        fs::remove_file(&target).map_err(|e| e.to_string())?;
        Ok(format!(
            "deleted file: {}",
            to_workspace_relative(&root, &target)
        ))
    }
}

fn copy_file(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        move_fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    move_fs::copy(src, dst).map_err(|e| e.to_string())?;
    Ok(())
}

fn copy_symlink(src: &Path, dst: &Path) -> Result<(), String> {
    let target = fs::read_link(src).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        move_fs::symlink(&target, dst).map_err(|error| error.to_string())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt as _;
        let file_type = fs::symlink_metadata(src)
            .map_err(|error| error.to_string())?
            .file_type();
        if file_type.is_symlink_dir() {
            std::os::windows::fs::symlink_dir(target, dst)
        } else {
            std::os::windows::fs::symlink_file(target, dst)
        }
        .map_err(|error| error.to_string())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, dst);
        Err("Copying symbolic links is unsupported on this platform".into())
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    move_fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry_res in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry_res.map_err(|e| e.to_string())?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            // Copy the entry, not bytes from a possibly out-of-workspace target.
            copy_symlink(&src_path, &dst_path)?;
        } else if ft.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            copy_file(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

fn copy_move_entry(src: &Path, dst: &Path) -> Result<(), String> {
    let file_type = fs::symlink_metadata(src)
        .map_err(|error| error.to_string())?
        .file_type();
    if file_type.is_symlink() {
        copy_symlink(src, dst)
    } else if file_type.is_dir() {
        copy_dir_recursive(src, dst)
    } else {
        copy_file(src, dst)
    }
}

struct MoveRecoveryDirectory {
    path: PathBuf,
    preserve: bool,
}

impl MoveRecoveryDirectory {
    fn create(destination: &Path) -> Result<Self, String> {
        let parent = destination
            .parent()
            .ok_or_else(|| "Destination has no parent directory".to_string())?;
        for _ in 0..8 {
            let path = parent.join(format!(".moondesk-move-{}", uuid::Uuid::new_v4()));
            match move_fs::create_private_dir(&path) {
                Ok(()) => {
                    return Ok(Self {
                        path,
                        preserve: false,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.to_string()),
            }
        }
        Err("Could not create move recovery directory".into())
    }

    fn preserve_destination(
        &mut self,
        destination: &Path,
        rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
    ) -> Result<(), String> {
        // A filesystem may report failure after completing the rename. Only
        // removing an empty directory proves that no backup is being discarded.
        self.preserve = true;
        if let Err(error) = rename(destination, &self.path.join("previous")) {
            let recovery_note = if move_fs::remove_dir(&self.path).is_ok() {
                String::new()
            } else {
                format!(" Inspect recovery at {}", self.path.display())
            };
            return Err(format!(
                "Could not preserve the previous destination: {error}.{recovery_note}"
            ));
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        self.preserve = true;
        move_fs::remove_dir_all(&self.path).map_err(|error| {
            format!(
                "Move completed, but recovery cleanup failed: {error}. Inspect {}",
                self.path.display()
            )
        })
    }
}

impl Drop for MoveRecoveryDirectory {
    fn drop(&mut self) {
        if !self.preserve {
            let _ = move_fs::remove_dir_all(&self.path);
        }
    }
}

// Rollback must not replace an entry that appeared while the move was failing.
// This stricter operation is only for recovery; ordinary directory moves keep
// their existing native-rename support even on filesystems without rename flags.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
))]
fn restore_move_backup(backup: &Path, destination: &Path) -> std::io::Result<()> {
    match move_fs::rename_noreplace(backup, destination) {
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
            ) =>
        {
            restore_move_backup_with_link(backup, destination)
        }
        other => other,
    }
}

#[cfg(not(windows))]
fn restore_move_backup_with_link(backup: &Path, destination: &Path) -> std::io::Result<()> {
    if !move_fs::is_regular_file(backup)? {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "This filesystem cannot exclusively restore this entry type; recovery is retained",
        ));
    }
    move_fs::hard_link(backup, destination)?;
    move_fs::remove_file(backup)
}

#[cfg(windows)]
fn restore_move_backup(backup: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    fn wide_path(path: &Path) -> std::io::Result<Vec<u16>> {
        let mut wide = std::path::absolute(path)?
            .as_os_str()
            .encode_wide()
            .collect::<Vec<_>>();
        if wide.contains(&0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Move path contains NUL",
            ));
        }
        if !wide.starts_with(&[92, 92, 63, 92]) && !wide.starts_with(&[92, 92, 46, 92]) {
            wide = if wide.starts_with(&[92, 92]) {
                let mut prefix = r"\\?\UNC\".encode_utf16().collect::<Vec<_>>();
                prefix.extend_from_slice(&wide[2..]);
                prefix
            } else {
                let mut prefix = r"\\?\".encode_utf16().collect::<Vec<_>>();
                prefix.extend_from_slice(&wide);
                prefix
            };
        }
        wide.push(0);
        Ok(wide)
    }
    let from = wide_path(backup)?;
    let to = wide_path(destination)?;
    // SAFETY: both paths are NUL-terminated and remain live. No replacing flags.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios"
)))]
fn restore_move_backup(backup: &Path, destination: &Path) -> std::io::Result<()> {
    restore_move_backup_with_link(backup, destination)
}

fn move_entry_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

type WorkspaceMoveLock = std::sync::Mutex<()>;
type WorkspaceMoveLocks = std::collections::HashMap<PathBuf, std::sync::Weak<WorkspaceMoveLock>>;

fn workspace_move_lock(root: &Path) -> Result<std::sync::Arc<WorkspaceMoveLock>, String> {
    static LOCKS: std::sync::LazyLock<std::sync::Mutex<WorkspaceMoveLocks>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(WorkspaceMoveLocks::new()));
    let mut locks = LOCKS
        .lock()
        .map_err(|_| "Move lock registry failed".to_string())?;
    locks.retain(|_, lock| lock.strong_count() > 0);
    let entry = locks.entry(root.to_path_buf()).or_default();
    if let Some(lock) = entry.upgrade() {
        return Ok(lock);
    }
    let lock = std::sync::Arc::new(WorkspaceMoveLock::new(()));
    *entry = std::sync::Arc::downgrade(&lock);
    Ok(lock)
}

#[cfg(test)]
pub(crate) fn workspace_move_lock_for_test(
    workspace_root: &str,
) -> Result<std::sync::Arc<std::sync::Mutex<()>>, String> {
    workspace_move_lock(&workspace_root_path(workspace_root)?)
}

pub fn move_path(
    workspace_root: &str,
    from: &str,
    to: &str,
    overwrite: bool,
    create_dirs: bool,
) -> Result<String, String> {
    move_path_with_operations(
        workspace_root,
        from,
        to,
        overwrite,
        create_dirs,
        move_fs::rename,
        copy_move_entry,
    )
}

fn move_path_with_operations(
    workspace_root: &str,
    from: &str,
    to: &str,
    overwrite: bool,
    create_dirs: bool,
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    mut copy: impl FnMut(&Path, &Path) -> Result<(), String>,
) -> Result<String, String> {
    // Serialize this workspace's moves without blocking unrelated workspaces
    // or making promises about mutations by other programs.
    let root = workspace_root_path(workspace_root)?;
    let move_lock = workspace_move_lock(&root)?;
    let _operation = move_lock
        .lock()
        .map_err(|_| "Move operation lock failed".to_string())?;
    let src = resolve_target_path(workspace_root, from)?;
    let dst = resolve_target_path(workspace_root, to)?;

    if src == root {
        return Err("Refusing to move the workspace root.".to_string());
    }
    if dst == root {
        return Err("Refusing to overwrite the workspace root.".to_string());
    }
    if !src.exists() {
        return Err(format!("Source path not found: {}", src.display()));
    }
    if src == dst {
        return Ok("source and destination are the same path".into());
    }
    if src.starts_with(&dst) || dst.starts_with(&src) {
        return Err(
            "Source and destination paths overlap; neither directory can contain the other.".into(),
        );
    }
    if let Some(parent) = dst.parent()
        && !parent.exists()
    {
        if create_dirs {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        } else {
            return Err(format!(
                "Destination parent does not exist: {} (set create_dirs=true)",
                parent.display()
            ));
        }
    }
    let destination_exists = move_entry_exists(&dst)?;
    if destination_exists && !overwrite {
        return Err(format!(
            "Destination already exists: {} (set overwrite=true)",
            dst.display()
        ));
    }
    let cross_device = if !destination_exists {
        match rename(&src, &dst) {
            Ok(()) => {
                return Ok(format!(
                    "moved {} -> {}",
                    to_workspace_relative(&root, &src),
                    to_workspace_relative(&root, &dst)
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => true,
            Err(error) => return Err(error.to_string()),
        }
    } else {
        false
    };
    let source_is_directory = fs::symlink_metadata(&src)
        .map_err(|error| error.to_string())?
        .file_type()
        .is_dir();
    let mut recovery = MoveRecoveryDirectory::create(&dst)?;
    let backup = recovery.path.join("previous");
    let candidate = recovery.path.join("entry");
    if destination_exists {
        recovery.preserve_destination(&dst, move_fs::rename)?;
    }

    let mut copy_published = false;
    let result = (|| -> Result<(), String> {
        if !cross_device {
            match rename(&src, &dst) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        // Partial copies stay private, leaving the source and backup complete.
        copy(&src, &candidate)?;
        if !overwrite && move_entry_exists(&dst)? {
            return Err(format!("Destination already exists: {}", dst.display()));
        }
        rename(&candidate, &dst).map_err(|error| error.to_string())?;
        copy_published = true;
        if source_is_directory {
            move_fs::remove_dir_all(&src).map_err(|error| error.to_string())
        } else {
            move_fs::remove_file(&src).map_err(|error| error.to_string())
        }
    })();
    if let Err(error) = result {
        if copy_published {
            recovery.preserve = destination_exists;
            let recovery_note = if destination_exists {
                format!("; previous destination retained at {}", backup.display())
            } else {
                String::new()
            };
            return Err(format!(
                "Destination contains the complete copy, but source cleanup failed: {error}. Inspect source {}; destination {}{recovery_note}",
                src.display(),
                dst.display()
            ));
        }
        if destination_exists && let Err(restore_error) = restore_move_backup(&backup, &dst) {
            recovery.preserve = true;
            return Err(format!(
                "Move failed: {error}; could not restore the previous destination: {restore_error}. Recovery retained at {} (previous destination: {}; copied source: {})",
                recovery.path.display(),
                backup.display(),
                candidate.display()
            ));
        }
        recovery.preserve = false;
        return Err(error);
    }
    recovery.finish()?;
    Ok(format!(
        "moved {} -> {}",
        to_workspace_relative(&root, &src),
        to_workspace_relative(&root, &dst)
    ))
}

pub fn edit_file(
    workspace_root: &str,
    path: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> Result<usize, String> {
    if old_string.is_empty() {
        return Err("old_string must not be empty".into());
    }
    if old_string == new_string {
        return Err("old_string and new_string must be different".into());
    }

    let root = workspace_root_path(workspace_root)?;
    let target = resolve_target_path(workspace_root, path)?;
    if !target.exists() {
        return Err(format!("File not found: {}", target.display()));
    }
    if !target.is_file() {
        return Err(format!("Not a file: {}", target.display()));
    }

    let content = fs::read_to_string(&target).map_err(|e| e.to_string())?;
    let replaced_count = content.matches(old_string).count();

    if replaced_count == 0 {
        return Err(format!(
            "old_string not found in {}",
            to_workspace_relative(&root, &target)
        ));
    }
    if replaced_count > 1 && !replace_all {
        return Err(format!(
            "old_string matched {} occurrences in {}. Set replace_all=true to replace every occurrence, or provide more context to make old_string unique.",
            replaced_count,
            to_workspace_relative(&root, &target)
        ));
    }

    let replaced_content = if replace_all {
        content.replace(old_string, new_string)
    } else {
        content.replacen(old_string, new_string, 1)
    };

    fs::write(&target, replaced_content).map_err(|e| e.to_string())?;
    Ok(replaced_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn test_workspace(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "moondesk-workspace-tools-{name}-{}",
            Uuid::new_v4()
        ))
    }

    fn synthetic_search_command(script: &str) -> ProcessCommand {
        #[cfg(windows)]
        {
            let mut command = ProcessCommand::new("powershell.exe");
            command.args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ]);
            command
        }
        #[cfg(not(windows))]
        {
            let mut command = ProcessCommand::new("/bin/sh");
            command.args(["-c", script]);
            command
        }
    }

    #[test]
    fn search_command_probe_preserves_availability_and_cleanup_failures() {
        assert!(command_probe_available(Ok(())).unwrap());
        assert!(
            !command_probe_available(Err::<(), _>(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "backend missing"
            )))
            .unwrap()
        );
        let primary = std::io::Error::new(std::io::ErrorKind::NotFound, "backend missing");
        let error = crate::process_runner::preserve_program_error(
            primary,
            Err(std::io::Error::other("secondary cleanup failure")),
        );
        let message = command_probe_available(Err::<(), _>(error)).unwrap_err();
        assert_eq!(
            message,
            "Search program probe failed: backend missing; cleanup also failed: secondary cleanup failure"
        );
    }

    #[test]
    fn search_stream_drains_large_stderr_before_stdout_eof() {
        #[cfg(windows)]
        let script = "[Console]::Error.Write(('x' * 262144)); [Console]::WriteLine('ready')";
        #[cfg(not(windows))]
        let script = "head -c 262144 /dev/zero >&2; printf 'ready\\n'";
        let mut lines = Vec::new();
        let output = run_search_program(
            synthetic_search_command(script),
            std::time::Instant::now() + std::time::Duration::from_secs(10),
            |line, _, _| {
                lines.push(line);
                Ok(true)
            },
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(lines, vec!["ready"]);
        assert_eq!(output.stderr.len(), MAX_SEARCH_RESPONSE_BYTES);
    }

    #[test]
    fn search_stream_stops_owned_process_at_callback_limit() {
        #[cfg(windows)]
        let script = "[Console]::WriteLine('first'); [Console]::WriteLine('second'); Start-Sleep -Seconds 30";
        #[cfg(not(windows))]
        let script = "printf 'first\\nsecond\\n'; sleep 30";
        let mut lines = Vec::new();
        let started = std::time::Instant::now();
        let output = run_search_program(
            synthetic_search_command(script),
            std::time::Instant::now() + std::time::Duration::from_secs(10),
            |line, _, _| {
                lines.push(line);
                Ok(false)
            },
        )
        .unwrap();
        assert_eq!(lines, vec!["first"]);
        assert!(!output.status.success());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn search_stream_deadline_covers_inherited_pipes() {
        let fixture = crate::process_test_support::DescendantFixture::new("search-inherited");
        let command = fixture.command(true);
        let started = std::time::Instant::now();
        let deadline = started + std::time::Duration::from_secs(4);
        let (completed, receive) = std::sync::mpsc::sync_channel(1);
        let operation = std::thread::spawn(move || {
            let result = run_search_program(command, deadline, |_, _, _| Ok(true));
            let _ = completed.send(result);
        });
        let witness = fixture.wait_ready();
        // An independent observer must be able to fail even if a synchronous
        // pipe read or the worker's runtime is stuck.
        let watchdog = started + std::time::Duration::from_secs(8);
        let error = receive
            .recv_timeout(watchdog.saturating_duration_since(std::time::Instant::now()))
            .expect("search must return before its independent inherited-pipe watchdog")
            .unwrap_err();
        operation.join().expect("search worker");
        assert!(
            matches!(error, SearchBackendError::Failed(message) if message.contains("timed out"))
        );
        fixture.assert_stopped(witness);
        assert!(started.elapsed() < std::time::Duration::from_secs(8));
    }

    #[cfg(unix)]
    #[test]
    fn search_stream_cutoff_reaps_a_distinct_live_descendant() {
        let fixture = crate::process_test_support::DescendantFixture::new("search-cutoff");
        let started = std::time::Instant::now();
        let mut witness = None;
        let output = run_search_program(
            fixture.command(false),
            started + std::time::Duration::from_secs(5),
            |line, _, _| {
                assert_eq!(line, "ready");
                witness = Some(fixture.wait_ready());
                Ok(false)
            },
        )
        .unwrap();
        assert!(!output.status.success());
        fixture.assert_stopped(witness.expect("cutoff must observe a live descendant"));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[tokio::test]
    async fn search_deadline_rejects_ready_result_after_expiry() {
        let deadline = std::time::Instant::now();
        let error = search_before_deadline(
            deadline,
            std::future::ready(Ok::<_, SearchBackendError>("ready")),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(error, SearchBackendError::Failed(message) if message.contains("timed out"))
        );
        assert_eq!(
            search_before_deadline(
                std::time::Instant::now() + std::time::Duration::from_secs(5),
                std::future::ready(Ok::<_, SearchBackendError>("ready")),
            )
            .await
            .unwrap(),
            "ready"
        );
    }

    #[tokio::test]
    async fn search_failure_survives_a_deadline_reached_during_cleanup() {
        let result = search_before_deadline(
            std::time::Instant::now() + std::time::Duration::from_secs(5),
            std::future::ready(Err::<(), _>(SearchBackendError::Failed(
                "invalid search result".into(),
            ))),
        )
        .await;
        // Feed the already-failed operation through the same final boundary
        // used after child cleanup, with an elapsed deadline and no timing race.
        let error = finish_search_before_deadline(std::time::Instant::now(), result).unwrap_err();
        assert!(
            matches!(error, SearchBackendError::Failed(message) if message == "invalid search result")
        );

        let error = search_before_deadline(
            std::time::Instant::now(),
            std::future::ready(Err::<(), _>(SearchBackendError::Failed(
                "reader failed".into(),
            ))),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, SearchBackendError::Failed(message) if message == "reader failed"));
    }

    #[test]
    fn search_failure_retains_primary_error_and_failed_cleanup() {
        let error = preserve_search_error(
            SearchBackendError::Failed("invalid search result".into()),
            Err(std::io::Error::other("secondary cleanup failure")),
        );
        let error =
            finish_search_before_deadline::<()>(std::time::Instant::now(), Err(error)).unwrap_err();
        assert!(matches!(error, SearchBackendError::CleanupFailed(message)
                if message == "invalid search result; cleanup also failed: secondary cleanup failure"));

        let error =
            preserve_search_error(SearchBackendError::Failed("reader failed".into()), Ok(()));
        assert!(matches!(error, SearchBackendError::Failed(message) if message == "reader failed"));
        assert!(matches!(
            preserve_search_error(SearchBackendError::Unavailable, Ok(())),
            SearchBackendError::Unavailable
        ));
    }

    #[test]
    fn expired_search_deadline_does_not_launch_a_program() {
        let marker = test_workspace("expired-search-marker");
        #[cfg(windows)]
        let script = "[System.IO.File]::WriteAllText($env:MOON_SEARCH_START_MARKER, 'started')";
        #[cfg(not(windows))]
        let script = "printf started > \"$MOON_SEARCH_START_MARKER\"";
        let mut command = synthetic_search_command(script);
        command.env("MOON_SEARCH_START_MARKER", &marker);
        let error = run_search_program(command, std::time::Instant::now(), |_, _, _| {
            panic!("expired search must not invoke its callback");
        })
        .unwrap_err();
        assert!(
            matches!(error, SearchBackendError::Failed(message) if message.contains("timed out"))
        );
        assert!(!marker.exists(), "expired work must not start a subprocess");
    }

    #[test]
    fn delete_path_refuses_workspace_root() {
        let workspace_root = test_workspace("delete-root-guard");
        fs::create_dir_all(&workspace_root).expect("create workspace");
        fs::write(workspace_root.join("sentinel.txt"), "keep").expect("write sentinel");
        let workspace_root_str = workspace_root.to_string_lossy().into_owned();

        let error = delete_path(&workspace_root_str, ".", true)
            .expect_err("workspace root deletion must be refused");
        assert!(error.contains("workspace root"));
        assert!(workspace_root.join("sentinel.txt").exists());

        let _ = fs::remove_dir_all(workspace_root);
    }

    #[cfg(windows)]
    const NATIVE_CROSS_DEVICE_ERROR: i32 = 17; // ERROR_NOT_SAME_DEVICE
    #[cfg(unix)]
    const NATIVE_CROSS_DEVICE_ERROR: i32 = libc::EXDEV;

    #[cfg(any(windows, unix))]
    fn aliased_move_workspace(name: &str) -> PathBuf {
        let root = test_workspace(name);
        fs::create_dir_all(&root).unwrap();
        // Exercise path normalization even when the host's temp directory is canonical.
        root.join("..").join(root.file_name().unwrap())
    }

    fn retained_move_recovery(root: &Path) -> PathBuf {
        let paths = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(".moondesk-move-"))
            })
            .collect::<Vec<_>>();
        assert_eq!(paths.len(), 1);
        paths[0].clone()
    }

    #[test]
    fn failed_move_backup_removes_empty_recovery_directory() {
        let root = test_workspace("failed-move-backup-empty-recovery");
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("destination");
        fs::write(&destination, b"previous destination").unwrap();
        let mut recovery = MoveRecoveryDirectory::create(&destination).unwrap();
        let recovery_path = recovery.path.clone();

        let error = recovery
            .preserve_destination(&destination, |_, _| {
                Err(std::io::ErrorKind::PermissionDenied.into())
            })
            .unwrap_err();

        assert!(error.contains("Could not preserve the previous destination"));
        assert!(!error.contains("Inspect recovery"));
        assert!(!recovery_path.exists(), "empty recovery must be removed");
        drop(recovery);
        assert_eq!(fs::read(destination).unwrap(), b"previous destination");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn uncertain_move_backup_error_retains_nonempty_recovery_directory() {
        let root = test_workspace("failed-move-backup-retained-recovery");
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("destination");
        fs::write(&destination, b"previous destination").unwrap();
        let mut recovery = MoveRecoveryDirectory::create(&destination).unwrap();
        let recovery_path = recovery.path.clone();

        let error = recovery
            .preserve_destination(&destination, |from, to| {
                fs::rename(from, to)?;
                Err(std::io::Error::other(
                    "failure after completed backup rename",
                ))
            })
            .unwrap_err();

        assert!(error.contains("failure after completed backup rename"));
        assert!(error.contains("Inspect recovery"));
        assert!(error.contains(&recovery_path.display().to_string()));
        assert!(!destination.exists());
        drop(recovery);
        assert_eq!(
            fs::read(recovery_path.join("previous")).unwrap(),
            b"previous destination",
            "an ambiguous rename error must retain the actual backup"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn cross_device_file_move_copies_before_removing_source() {
        for existing_destination in [false, true] {
            let root = aliased_move_workspace("cross-device-file-move");
            fs::create_dir_all(&root).unwrap();
            let source = root.join("source");
            let destination = root.join("destination");
            fs::write(&source, b"file payload").unwrap();
            if existing_destination {
                fs::write(&destination, b"previous destination").unwrap();
            }
            let canonical_source =
                command::normalize_windows_verbatim_path(source.canonicalize().unwrap());
            assert_ne!(
                source, canonical_source,
                "fixture must exercise a path alias"
            );
            let mut rename_calls = 0;
            let mut copy_calls = 0;
            move_path_with_operations(
                &root.to_string_lossy(),
                "source",
                "destination",
                existing_destination,
                false,
                |from, to| {
                    rename_calls += 1;
                    if from == canonical_source {
                        Err(std::io::Error::from_raw_os_error(NATIVE_CROSS_DEVICE_ERROR))
                    } else {
                        fs::rename(from, to)
                    }
                },
                |from, to| {
                    copy_calls += 1;
                    copy_move_entry(from, to)
                },
            )
            .unwrap();
            assert_eq!(
                rename_calls, 2,
                "must attempt source rename and candidate publication"
            );
            assert_eq!(copy_calls, 1, "must exercise the cross-device copy");
            assert!(!source.exists());
            assert_eq!(fs::read(&destination).unwrap(), b"file payload");
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn cross_device_directory_move_copies_nested_contents_before_removing_source() {
        for existing_destination in [false, true] {
            let root = aliased_move_workspace("cross-device-directory-move");
            let source = root.join("source");
            let destination = root.join("destination");
            fs::create_dir_all(source.join("nested")).unwrap();
            fs::write(source.join("nested/payload"), b"directory payload").unwrap();
            if existing_destination {
                fs::create_dir_all(&destination).unwrap();
                fs::write(destination.join("previous"), b"previous destination").unwrap();
            }
            let canonical_source =
                command::normalize_windows_verbatim_path(source.canonicalize().unwrap());
            assert_ne!(
                source, canonical_source,
                "fixture must exercise a path alias"
            );
            let mut rename_calls = 0;
            let mut copy_calls = 0;
            move_path_with_operations(
                &root.to_string_lossy(),
                "source",
                "destination",
                existing_destination,
                false,
                |from, to| {
                    rename_calls += 1;
                    if from == canonical_source {
                        Err(std::io::Error::from_raw_os_error(NATIVE_CROSS_DEVICE_ERROR))
                    } else {
                        fs::rename(from, to)
                    }
                },
                |from, to| {
                    copy_calls += 1;
                    copy_move_entry(from, to)
                },
            )
            .unwrap();
            assert_eq!(
                rename_calls, 2,
                "must attempt source rename and candidate publication"
            );
            assert_eq!(copy_calls, 1, "must exercise the cross-device copy");
            assert!(!source.exists());
            assert_eq!(
                fs::read(destination.join("nested/payload")).unwrap(),
                b"directory payload"
            );
            assert!(!destination.join("previous").exists());
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn native_directory_move_preserves_overwrite_and_no_overwrite_behavior() {
        let root = test_workspace("native-directory-move");
        fs::create_dir_all(root.join("source/nested")).unwrap();
        fs::create_dir_all(root.join("destination")).unwrap();
        fs::write(root.join("source/nested/payload"), b"source contents").unwrap();
        fs::write(root.join("destination/previous"), b"previous contents").unwrap();
        assert!(
            move_path(
                &root.to_string_lossy(),
                "source",
                "destination",
                false,
                false
            )
            .is_err()
        );
        assert_eq!(
            fs::read(root.join("destination/previous")).unwrap(),
            b"previous contents"
        );
        move_path(
            &root.to_string_lossy(),
            "source",
            "destination",
            true,
            false,
        )
        .unwrap();
        assert!(!root.join("source").exists());
        assert!(!root.join("destination/previous").exists());
        assert_eq!(
            fs::read(root.join("destination/nested/payload")).unwrap(),
            b"source contents"
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn non_cross_device_rename_error_preserves_existing_source_and_destination() {
        let root = test_workspace("move-unrelated-rename-error");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source");
        let destination = root.join("destination");
        fs::write(&source, b"source payload").unwrap();
        fs::write(&destination, b"previous destination").unwrap();
        let error = move_path_with_operations(
            &root.to_string_lossy(),
            "source",
            "destination",
            true,
            false,
            |_, _| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected rename denial",
                ))
            },
            copy_move_entry,
        )
        .unwrap_err();
        assert_eq!(error, "injected rename denial");
        assert_eq!(fs::read(&source).unwrap(), b"source payload");
        assert_eq!(fs::read(&destination).unwrap(), b"previous destination");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn failed_cross_device_copy_preserves_existing_source_and_destination() {
        let root = test_workspace("move-copy-failure");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("source"), b"complete source").unwrap();
        fs::write(root.join("destination"), b"previous destination").unwrap();
        let error = move_path_with_operations(
            &root.to_string_lossy(),
            "source",
            "destination",
            true,
            false,
            |_, _| Err(std::io::Error::from_raw_os_error(NATIVE_CROSS_DEVICE_ERROR)),
            |_, candidate| {
                fs::write(candidate, b"partial copy").map_err(|error| error.to_string())?;
                Err("injected copy failure".into())
            },
        )
        .unwrap_err();
        assert_eq!(error, "injected copy failure");
        assert_eq!(fs::read(root.join("source")).unwrap(), b"complete source");
        assert_eq!(
            fs::read(root.join("destination")).unwrap(),
            b"previous destination"
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn failed_move_publication_retains_backup_when_destination_becomes_occupied() {
        let root = aliased_move_workspace("move-publication-collision");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source");
        let destination = root.join("destination");
        fs::write(&source, b"complete source").unwrap();
        fs::write(&destination, b"previous destination").unwrap();
        let canonical_source =
            command::normalize_windows_verbatim_path(source.canonicalize().unwrap());
        assert_ne!(
            source, canonical_source,
            "fixture must exercise a path alias"
        );
        let mut rename_calls = 0;
        let mut copy_calls = 0;
        let error = move_path_with_operations(
            &root.to_string_lossy(),
            "source",
            "destination",
            true,
            false,
            |from, to| {
                rename_calls += 1;
                if from == canonical_source {
                    Err(std::io::Error::from_raw_os_error(NATIVE_CROSS_DEVICE_ERROR))
                } else {
                    fs::write(to, b"concurrent destination")?;
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "injected publication failure",
                    ))
                }
            },
            |from, to| {
                copy_calls += 1;
                copy_move_entry(from, to)
            },
        )
        .unwrap_err();
        assert_eq!(
            rename_calls, 2,
            "must attempt source rename and candidate publication"
        );
        assert_eq!(copy_calls, 1, "must exercise the cross-device copy");
        assert!(error.contains("Recovery retained"));
        assert_eq!(fs::read(&source).unwrap(), b"complete source");
        assert_eq!(fs::read(&destination).unwrap(), b"concurrent destination");
        let recovery = retained_move_recovery(&root);
        assert_eq!(
            fs::read(recovery.join("previous")).unwrap(),
            b"previous destination"
        );
        assert_eq!(
            fs::read(recovery.join("entry")).unwrap(),
            b"complete source"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_directory_move_does_not_replace_new_empty_directory_during_rollback() {
        let root = test_workspace("move-directory-rollback-collision");
        fs::create_dir_all(root.join("source")).unwrap();
        fs::create_dir_all(root.join("destination")).unwrap();
        fs::write(root.join("source/payload"), b"source contents").unwrap();
        fs::write(root.join("destination/previous"), b"previous contents").unwrap();
        let error = move_path_with_operations(
            &root.to_string_lossy(),
            "source",
            "destination",
            true,
            false,
            |_, destination| {
                fs::create_dir(destination)?;
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected rename failure",
                ))
            },
            copy_move_entry,
        )
        .unwrap_err();
        assert!(error.contains("Recovery retained"));
        assert_eq!(
            fs::read(root.join("source/payload")).unwrap(),
            b"source contents"
        );
        assert_eq!(fs::read_dir(root.join("destination")).unwrap().count(), 0);
        let recovery = retained_move_recovery(&root);
        assert_eq!(
            fs::read(recovery.join("previous/previous")).unwrap(),
            b"previous contents"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn backup_link_fallback_refuses_symlinks_without_following_the_target() {
        use std::os::unix::fs::symlink;
        let root = test_workspace("move-link-recovery-symlink");
        fs::create_dir_all(&root).unwrap();
        let outside = root.join("outside");
        let backup = root.join("backup");
        let destination = root.join("destination");
        fs::write(&outside, b"outside contents").unwrap();
        symlink(&outside, &backup).unwrap();
        let error = restore_move_backup_with_link(&backup, &destination).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert!(
            fs::symlink_metadata(&backup)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!destination.exists());
        assert_eq!(fs::read(&outside).unwrap(), b"outside contents");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cross_device_directory_move_preserves_external_symlink_without_copying_target() {
        use std::os::unix::fs::symlink;
        let root = aliased_move_workspace("move-copy-symlink");
        let workspace = root.join("workspace");
        let source = workspace.join("source");
        fs::create_dir_all(&source).unwrap();
        let outside = root.join("outside");
        fs::write(&outside, b"outside contents").unwrap();
        symlink(&outside, source.join("link")).unwrap();
        let canonical_source =
            command::normalize_windows_verbatim_path(source.canonicalize().unwrap());
        assert_ne!(
            source, canonical_source,
            "fixture must exercise a path alias"
        );
        let mut rename_calls = 0;
        let mut copy_calls = 0;
        move_path_with_operations(
            &workspace.to_string_lossy(),
            "source",
            "destination",
            false,
            false,
            |from, to| {
                rename_calls += 1;
                if from == canonical_source {
                    Err(std::io::Error::from_raw_os_error(NATIVE_CROSS_DEVICE_ERROR))
                } else {
                    fs::rename(from, to)
                }
            },
            |from, to| {
                copy_calls += 1;
                copy_move_entry(from, to)
            },
        )
        .unwrap();
        assert_eq!(
            rename_calls, 2,
            "must attempt source rename and candidate publication"
        );
        assert_eq!(copy_calls, 1, "must exercise the cross-device copy");
        let copied_link = workspace.join("destination/link");
        assert!(
            fs::symlink_metadata(&copied_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(copied_link).unwrap(), outside);
        assert_eq!(fs::read(&outside).unwrap(), b"outside contents");
        assert!(!source.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn failed_cross_device_source_cleanup_retains_complete_copy_and_previous_destination() {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let root = aliased_move_workspace("move-source-cleanup-failure");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source");
        fs::write(&source, b"complete source").unwrap();
        fs::write(root.join("destination"), b"previous destination").unwrap();
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&source)
            .unwrap();
        let canonical_source =
            command::normalize_windows_verbatim_path(source.canonicalize().unwrap());
        assert_ne!(
            source, canonical_source,
            "fixture must exercise a path alias"
        );
        let mut rename_calls = 0;
        let mut copy_calls = 0;
        let error = move_path_with_operations(
            &root.to_string_lossy(),
            "source",
            "destination",
            true,
            false,
            |from, to| {
                rename_calls += 1;
                if from == canonical_source {
                    Err(std::io::Error::from_raw_os_error(NATIVE_CROSS_DEVICE_ERROR))
                } else {
                    fs::rename(from, to)
                }
            },
            |from, to| {
                copy_calls += 1;
                copy_move_entry(from, to)
            },
        )
        .unwrap_err();
        assert_eq!(
            rename_calls, 2,
            "must attempt source rename and candidate publication"
        );
        assert_eq!(copy_calls, 1, "must exercise the cross-device copy");
        assert!(error.contains("source cleanup failed"));
        assert_eq!(fs::read(&source).unwrap(), b"complete source");
        assert_eq!(
            fs::read(root.join("destination")).unwrap(),
            b"complete source"
        );
        let recovery = retained_move_recovery(&root);
        assert_eq!(
            fs::read(recovery.join("previous")).unwrap(),
            b"previous destination"
        );
        drop(locked);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_blocked_in_one_workspace_does_not_block_another_workspace() {
        use std::sync::mpsc;
        use std::time::Duration;
        let root = test_workspace("move-workspace-isolation");
        let workspace_a = root.join("workspace-a");
        let workspace_b = root.join("workspace-b");
        fs::create_dir_all(&workspace_a).unwrap();
        fs::create_dir_all(&workspace_b).unwrap();
        fs::write(workspace_a.join("source"), b"workspace a").unwrap();
        fs::write(workspace_b.join("source"), b"workspace b").unwrap();
        let (entered, ready) = mpsc::sync_channel(1);
        let (release, resume) = mpsc::sync_channel(1);
        let (complete, finished) = mpsc::sync_channel(1);
        let independent = std::thread::scope(|scope| {
            let workspace_a = &workspace_a;
            let slow = scope.spawn(move || {
                move_path_with_operations(
                    &workspace_a.to_string_lossy(),
                    "source",
                    "destination",
                    false,
                    false,
                    |from, to| {
                        entered.send(()).map_err(std::io::Error::other)?;
                        resume
                            .recv_timeout(Duration::from_secs(30))
                            .map_err(std::io::Error::other)?;
                        fs::rename(from, to)
                    },
                    copy_move_entry,
                )
            });
            ready.recv_timeout(Duration::from_secs(10)).unwrap();
            let workspace_b = &workspace_b;
            let other = scope.spawn(move || {
                let result = move_path(
                    &workspace_b.to_string_lossy(),
                    "source",
                    "destination",
                    false,
                    false,
                );
                let _ = complete.send(result);
            });
            let independent = finished.recv_timeout(Duration::from_secs(10));
            // Release before asserting, so a failed isolation check cannot hang.
            release.send(()).unwrap();
            slow.join().unwrap().unwrap();
            other.join().unwrap();
            independent
        });
        independent
            .expect("an unrelated workspace must complete while the first move is blocked")
            .unwrap();
        assert_eq!(
            fs::read(workspace_a.join("destination")).unwrap(),
            b"workspace a"
        );
        assert_eq!(
            fs::read(workspace_b.join("destination")).unwrap(),
            b"workspace b"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn simultaneous_moondesk_moves_preserve_no_overwrite_behavior() {
        use std::sync::{Arc, Barrier};
        let root = test_workspace("move-concurrent-requests");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("first"), b"first source").unwrap();
        fs::write(root.join("second"), b"second source").unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let outcomes = std::thread::scope(|scope| {
            let first_barrier = Arc::clone(&barrier);
            let first_root = &root;
            let first = scope.spawn(move || {
                first_barrier.wait();
                move_path(
                    &first_root.to_string_lossy(),
                    "first",
                    "destination",
                    false,
                    false,
                )
            });
            let second_barrier = Arc::clone(&barrier);
            let second_root = &root;
            let second = scope.spawn(move || {
                second_barrier.wait();
                move_path(
                    &second_root.to_string_lossy(),
                    "second",
                    "destination",
                    false,
                    false,
                )
            });
            barrier.wait();
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_ne!(outcomes.0.is_ok(), outcomes.1.is_ok());
        if outcomes.0.is_ok() {
            assert!(!root.join("first").exists());
            assert_eq!(fs::read(root.join("second")).unwrap(), b"second source");
            assert_eq!(fs::read(root.join("destination")).unwrap(), b"first source");
        } else {
            assert!(!root.join("second").exists());
            assert_eq!(fs::read(root.join("first")).unwrap(), b"first source");
            assert_eq!(
                fs::read(root.join("destination")).unwrap(),
                b"second source"
            );
        }
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_path_rejects_overlapping_directories_without_removing_data() {
        for (source, destination) in [("parent", "parent/child"), ("parent/child", "parent")] {
            let root = test_workspace("move-overlapping-directories");
            fs::create_dir_all(root.join("parent/child")).unwrap();
            fs::write(root.join("parent/keep"), b"parent contents").unwrap();
            fs::write(root.join("parent/child/payload"), b"child contents").unwrap();

            assert!(move_path(&root.to_string_lossy(), source, destination, true, false).is_err());
            assert_eq!(
                fs::read(root.join("parent/keep")).unwrap(),
                b"parent contents"
            );
            assert_eq!(
                fs::read(root.join("parent/child/payload")).unwrap(),
                b"child contents"
            );
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn move_path_preserves_existing_destination_when_source_is_locked() {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let root = test_workspace("move-locked-source");
        fs::create_dir_all(&root).unwrap();
        let source = root.join("source");
        let destination = root.join("destination");
        fs::write(&source, b"source contents").unwrap();
        fs::write(&destination, b"previous destination").unwrap();
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&source)
            .unwrap();

        assert!(
            move_path(
                &root.to_string_lossy(),
                "source",
                "destination",
                true,
                false
            )
            .is_err()
        );
        assert_eq!(fs::read(&source).unwrap(), b"source contents");
        assert_eq!(fs::read(&destination).unwrap(), b"previous destination");
        drop(locked);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn move_path_refuses_workspace_root_source_or_destination() {
        let workspace_root = test_workspace("move-root-guard");
        fs::create_dir_all(workspace_root.join("child")).expect("create workspace");
        fs::write(workspace_root.join("child/file.txt"), "keep").expect("write sentinel");
        let workspace_root_str = workspace_root.to_string_lossy().into_owned();

        assert!(
            move_path(&workspace_root_str, ".", "child/root", true, true)
                .expect_err("workspace root source must be refused")
                .contains("workspace root")
        );
        assert!(
            move_path(&workspace_root_str, "child/file.txt", ".", true, false)
                .expect_err("workspace root destination must be refused")
                .contains("workspace root")
        );
        assert!(workspace_root.join("child/file.txt").exists());

        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn byte_chunk_read_preserves_utf8_boundaries() {
        let workspace_root = test_workspace("read-byte-utf8");
        fs::create_dir_all(&workspace_root).expect("create workspace");
        let text = "ééééé";
        fs::write(workspace_root.join("utf8.txt"), text).expect("write file");
        let workspace_root_str = workspace_root.to_string_lossy().into_owned();

        let first = read_file_bytes(&workspace_root_str, "utf8.txt", 0, 5).expect("first chunk");
        assert_eq!(first.text, "éé");
        assert_eq!(first.start_byte, Some(0));
        assert_eq!(first.end_byte, Some(4));
        assert_eq!(first.next_start_byte, Some(4));

        let second = read_file_bytes(
            &workspace_root_str,
            "utf8.txt",
            first.next_start_byte.expect("continuation"),
            MAX_READ_BYTES,
        )
        .expect("second chunk");
        assert_eq!(format!("{}{}", first.text, second.text), text);
        assert!(second.next_start_byte.is_none());

        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn compact_search_render_groups_paths_and_caps_large_lines() {
        let oversized = "x".repeat(MAX_SEARCH_LINE_BYTES + 100);
        let output = SearchTextOutput {
            pattern: "x".into(),
            path: ".".into(),
            backend: "test".into(),
            backend_note: String::new(),
            match_count: 2,
            truncated: false,
            limit: 50,
            results: vec![
                SearchTextEntry {
                    path: "src/main.rs".into(),
                    line: 10,
                    text: oversized,
                    is_context: false,
                },
                SearchTextEntry {
                    path: "src/main.rs".into(),
                    line: 11,
                    text: "second".into(),
                    is_context: false,
                },
            ],
        };

        let (text, truncated) = output.render_text();
        assert!(truncated);
        assert!(text.len() <= MAX_SEARCH_RESPONSE_BYTES);
        assert_eq!(text.matches("src/main.rs").count(), 1);
        assert!(text.contains("10: "));
        assert!(text.contains("11: second"));
    }

    #[test]
    fn rust_search_backend_supports_regex_glob_and_context() {
        let workspace_root = test_workspace("search-rust");
        fs::create_dir_all(workspace_root.join("src")).expect("create workspace");
        fs::write(workspace_root.join("notes.txt"), "alpha1\n").expect("write notes");
        fs::write(
            workspace_root.join("src").join("main.rs"),
            "before\nalpha1\nafter\nalpha2\n",
        )
        .expect("write source");

        let output = search_text_rust(
            &workspace_root,
            &workspace_root,
            ResolvedSearchTextOptions {
                pattern: "alpha[0-9]",
                glob: Some("*.rs"),
                fixed_strings: false,
                case_insensitive: false,
                before: 1,
                after: 1,
                max_matches: 1,
                max_matches_per_file: None,
                include_hidden: false,
                no_ignore: false,
            },
            "test rust backend".into(),
        )
        .expect("search");

        assert_eq!(output.backend, "rust");
        assert_eq!(output.match_count, 1);
        assert!(output.truncated);
        assert_eq!(
            output
                .results
                .iter()
                .filter(|entry| !entry.is_context)
                .map(|entry| (entry.path.as_str(), entry.line, entry.text.as_str()))
                .collect::<Vec<_>>(),
            vec![("src/main.rs", 2, "alpha1")]
        );
        assert!(output.results.iter().any(|entry| entry.is_context));

        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn rust_search_backend_does_not_mark_exact_limit_as_truncated() {
        let workspace_root = test_workspace("search-rust-exact-limit");
        fs::create_dir_all(workspace_root.join("src")).expect("create workspace");
        fs::write(workspace_root.join("src").join("a.rs"), "alpha1\n").expect("write match");
        fs::write(workspace_root.join("src").join("b.rs"), "beta\n").expect("write non-match");

        let output = search_text_rust(
            &workspace_root,
            &workspace_root,
            ResolvedSearchTextOptions {
                pattern: "alpha[0-9]",
                glob: Some("*.rs"),
                fixed_strings: false,
                case_insensitive: false,
                before: 0,
                after: 0,
                max_matches: 1,
                max_matches_per_file: None,
                include_hidden: false,
                no_ignore: false,
            },
            "test rust backend".into(),
        )
        .expect("search");

        assert_eq!(output.backend, "rust");
        assert_eq!(output.match_count, 1);
        assert!(!output.truncated);
        assert_eq!(
            output
                .results
                .iter()
                .filter(|entry| !entry.is_context)
                .map(|entry| (entry.path.as_str(), entry.line, entry.text.as_str()))
                .collect::<Vec<_>>(),
            vec![("src/a.rs", 1, "alpha1")]
        );

        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn grep_search_backend_marks_truncated_when_an_extra_match_exists() {
        if !command_available("grep").expect("probe grep availability") {
            return;
        }

        let workspace_root = test_workspace("search-grep-truncated");
        fs::create_dir_all(workspace_root.join("src")).expect("create workspace");
        fs::write(
            workspace_root.join("src").join("main.rs"),
            "alpha1\nbeta\nalpha2\n",
        )
        .expect("write source");

        let output = search_text_grep(
            &workspace_root,
            &workspace_root,
            ResolvedSearchTextOptions {
                pattern: "alpha[0-9]",
                glob: Some("*.rs"),
                fixed_strings: false,
                case_insensitive: false,
                before: 0,
                after: 0,
                max_matches: 1,
                max_matches_per_file: None,
                include_hidden: false,
                no_ignore: false,
            },
        )
        .unwrap_or_else(|_| panic!("search"));

        assert_eq!(output.backend, "grep");
        assert_eq!(output.match_count, 1);
        assert!(output.truncated);
        assert_eq!(
            output
                .results
                .iter()
                .filter(|entry| !entry.is_context)
                .map(|entry| (entry.path.as_str(), entry.line, entry.text.as_str()))
                .collect::<Vec<_>>(),
            vec![("src/main.rs", 1, "alpha1")]
        );

        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn grep_search_backend_marks_bounded_long_lines_as_truncated() {
        if !command_available("grep").expect("probe grep availability") {
            return;
        }

        let workspace_root = test_workspace("search-grep-long-line");
        fs::create_dir_all(workspace_root.join("src")).expect("create workspace");
        let long_line = format!(
            "needle{}tail\n",
            "x".repeat(MAX_SEARCH_SCAN_LINE_BYTES + 256)
        );
        fs::write(workspace_root.join("src").join("main.rs"), long_line)
            .expect("write long source line");

        let output = search_text_grep(
            &workspace_root,
            &workspace_root,
            ResolvedSearchTextOptions {
                pattern: "needle",
                glob: Some("*.rs"),
                fixed_strings: true,
                case_insensitive: false,
                before: 0,
                after: 0,
                max_matches: 10,
                max_matches_per_file: None,
                include_hidden: false,
                no_ignore: false,
            },
        )
        .unwrap_or_else(|_| panic!("search"));

        assert_eq!(output.match_count, 1);
        assert!(output.truncated);
        assert!(output.backend_note.contains("bounded 1 MiB prefix"));

        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn grep_search_backend_does_not_mark_exact_limit_as_truncated() {
        if !command_available("grep").expect("probe grep availability") {
            return;
        }

        let workspace_root = test_workspace("search-grep-exact-limit");
        fs::create_dir_all(workspace_root.join("src")).expect("create workspace");
        fs::write(workspace_root.join("src").join("a.rs"), "alpha1\n").expect("write match");
        fs::write(workspace_root.join("src").join("b.rs"), "beta\n").expect("write non-match");

        let output = search_text_grep(
            &workspace_root,
            &workspace_root,
            ResolvedSearchTextOptions {
                pattern: "alpha[0-9]",
                glob: Some("*.rs"),
                fixed_strings: false,
                case_insensitive: false,
                before: 0,
                after: 0,
                max_matches: 1,
                max_matches_per_file: None,
                include_hidden: false,
                no_ignore: false,
            },
        )
        .unwrap_or_else(|_| panic!("search"));

        assert_eq!(output.backend, "grep");
        assert_eq!(output.match_count, 1);
        assert!(!output.truncated);
        assert_eq!(
            output
                .results
                .iter()
                .filter(|entry| !entry.is_context)
                .map(|entry| (entry.path.as_str(), entry.line, entry.text.as_str()))
                .collect::<Vec<_>>(),
            vec![("src/a.rs", 1, "alpha1")]
        );

        let _ = fs::remove_dir_all(workspace_root);
    }
}
