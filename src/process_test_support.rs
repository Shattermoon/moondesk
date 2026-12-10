//! Synthetic Unix descendants for lifecycle regressions. Never uses user processes.
use std::os::unix::fs::DirBuilderExt;
use std::{
    ffi::OsStr,
    fs,
    io::{self, Read},
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ENV_DIR: &str = "MOON_TEST_DESCENDANT_DIR";
const ENV_NONCE: &str = "MOON_TEST_DESCENDANT_NONCE";
const POLL_LIMIT: Duration = Duration::from_secs(3);
static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

const ROOT_SCRIPT: &str = r#"
printf '%s\n' "$$" > "$MOON_TEST_DESCENDANT_DIR/root.pid"
/bin/sh -c '
    printf "%s\n" "$$" > "$MOON_TEST_DESCENDANT_DIR/child.pid"
    while :; do /bin/sleep 1; done
' "$MOON_TEST_DESCENDANT_NONCE" &
fixture_child=$!
while [ ! -s "$MOON_TEST_DESCENDANT_DIR/child.pid" ]; do
    kill -0 "$fixture_child" 2>/dev/null || exit 91
    /bin/sleep 0.01
done
printf '%s\n' "$MOON_TEST_DESCENDANT_READY_OUTPUT"
if [ "$MOON_TEST_DESCENDANT_EXIT_ROOT" = 1 ]; then exit 0; fi
wait "$fixture_child"
"#;

pub(crate) struct DescendantFixture {
    directory: PathBuf,
    nonce: String,
    owns_directory: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DescendantWitness {
    pub(crate) root_pid: u32,
    pub(crate) child_pid: u32,
}

struct ProcessIdentity {
    pgid: u32,
    zombie: bool,
    description: String,
}

impl DescendantFixture {
    pub(crate) fn new(label: &str) -> Self {
        let label: String = label
            .chars()
            .take(48)
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("fixture clock")
            .as_nanos();
        loop {
            let serial = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
            let nonce = format!(
                "moondesk-descendant-{}-{serial}-{stamp}-{label}",
                std::process::id()
            );
            let directory = std::env::temp_dir().join(&nonce);
            match fs::DirBuilder::new().mode(0o700).create(&directory) {
                Ok(()) => {
                    return Self {
                        directory,
                        nonce,
                        owns_directory: true,
                    };
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create private descendant fixture: {error}"),
            }
        }
    }

    pub(crate) fn from_environment() -> io::Result<Self> {
        let directory = std::env::var_os(ENV_DIR)
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, ENV_DIR))?;
        let nonce = std::env::var(ENV_NONCE)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        if !nonce.starts_with("moondesk-descendant-")
            || directory.file_name() != Some(OsStr::new(&nonce))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid fixture identity",
            ));
        }
        Ok(Self {
            directory,
            nonce,
            owns_directory: false,
        })
    }

    pub(crate) fn configure_environment(&self, command: &mut Command) {
        command
            .env(ENV_DIR, &self.directory)
            .env(ENV_NONCE, &self.nonce);
    }

    pub(crate) fn command(&self, exit_after_ready: bool) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", ROOT_SCRIPT]).arg(&self.nonce);
        self.configure_environment(&mut command);
        command
            .env(
                "MOON_TEST_DESCENDANT_EXIT_ROOT",
                if exit_after_ready { "1" } else { "0" },
            )
            .env("MOON_TEST_DESCENDANT_READY_OUTPUT", "ready");
        // Only the production owner under test establishes the process group.
        command
    }

    fn observer(&self) -> Self {
        Self {
            directory: self.directory.clone(),
            nonce: self.nonce.clone(),
            owns_directory: false,
        }
    }

    fn marker_pid(&self, name: &str) -> Option<u32> {
        fs::read_to_string(self.directory.join(name))
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|pid| *pid > 1 && *pid <= i32::MAX as u32)
    }

    fn witness(&self) -> Option<DescendantWitness> {
        let root_pid = self.marker_pid("root.pid")?;
        let child_pid = self.marker_pid("child.pid")?;
        (root_pid != child_pid && root_pid != std::process::id() && child_pid != std::process::id())
            .then_some(DescendantWitness {
                root_pid,
                child_pid,
            })
    }

    pub(crate) fn wait_ready(&self) -> DescendantWitness {
        let deadline = Instant::now() + POLL_LIMIT;
        loop {
            if let Some(witness) = self.witness()
                && let Ok(Some(identity)) = self.inspect_process(witness.child_pid)
                && identity.pgid == witness.root_pid
                && !identity.zombie
                && identity.description.contains(&self.nonce)
            {
                return witness;
            }
            assert!(
                Instant::now() < deadline,
                "descendant did not establish distinct live identity in its root group: {}",
                self.nonce
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub(crate) async fn wait_ready_async(&self) -> DescendantWitness {
        let observer = self.observer();
        tokio::task::spawn_blocking(move || observer.wait_ready())
            .await
            .expect("descendant readiness observer panicked")
    }

    fn stopped(&self, witness: DescendantWitness) -> io::Result<bool> {
        for pid in [witness.root_pid, witness.child_pid] {
            if let Some(identity) = self.inspect_process(pid)?
                && !identity.zombie
                && identity.description.contains(&self.nonce)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn assert_stopped(&self, witness: DescendantWitness) {
        let deadline = Instant::now() + POLL_LIMIT;
        loop {
            let observation = self.stopped(witness);
            if matches!(observation, Ok(true)) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "owned root/descendant still running or unobservable: {witness:?}, {observation:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub(crate) async fn assert_stopped_async(&self, witness: DescendantWitness) {
        let observer = self.observer();
        tokio::task::spawn_blocking(move || observer.assert_stopped(witness))
            .await
            .expect("descendant shutdown observer panicked");
    }

    fn inspect_process(&self, pid: u32) -> io::Result<Option<ProcessIdentity>> {
        // A regular private file avoids inherited pipe-reader threads altogether.
        let serial = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = self
            .directory
            .join(format!("ps-{}-{serial}.txt", std::process::id()));
        let output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let result = (|| {
            let mut child = Command::new("/bin/ps")
                .args([
                    "-ww",
                    "-p",
                    &pid.to_string(),
                    "-o",
                    "pgid=",
                    "-o",
                    "stat=",
                    "-o",
                    "args=",
                ])
                .stdin(Stdio::null())
                .stdout(output)
                .stderr(Stdio::null())
                .spawn()?;
            let deadline = Instant::now() + Duration::from_millis(500);
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    outcome => {
                        let _ = child.kill();
                        let reap_deadline = Instant::now() + Duration::from_millis(500);
                        while matches!(child.try_wait(), Ok(None)) && Instant::now() < reap_deadline
                        {
                            thread::sleep(Duration::from_millis(5));
                        }
                        return Err(outcome.err().unwrap_or_else(|| {
                            io::Error::new(io::ErrorKind::TimedOut, "bounded ps inspection")
                        }));
                    }
                }
            };
            let mut bytes = Vec::new();
            fs::File::open(&path)?
                .take(32 * 1024)
                .read_to_end(&mut bytes)?;
            let description = String::from_utf8_lossy(&bytes).trim().to_owned();
            if description.is_empty() {
                if status.success() || status.code() == Some(1) {
                    return Ok(None);
                }
                return Err(io::Error::other(format!("ps failed: {status}")));
            }
            if !status.success() {
                return Err(io::Error::other(format!("ps failed: {status}")));
            }
            let mut fields = description.split_whitespace();
            let pgid = fields
                .next()
                .and_then(|field| field.parse().ok())
                .ok_or_else(|| io::Error::other("ps omitted process group"))?;
            let state = fields
                .next()
                .ok_or_else(|| io::Error::other("ps omitted process state"))?;
            let zombie = state.starts_with('Z');
            Ok(Some(ProcessIdentity {
                pgid,
                zombie,
                description,
            }))
        })();
        let _ = fs::remove_file(path);
        result
    }
}

impl Drop for DescendantFixture {
    fn drop(&mut self) {
        if !self.owns_directory {
            return;
        }
        if let Some(root_pid) = self.marker_pid("root.pid")
            && root_pid != std::process::id()
        {
            let candidates = [Some(root_pid), self.marker_pid("child.pid")];
            let owned_group = candidates.into_iter().flatten().any(|pid| {
                self.inspect_process(pid)
                    .ok()
                    .flatten()
                    .is_some_and(|identity| {
                        identity.pgid == root_pid
                            && !identity.zombie
                            && identity.description.contains(&self.nonce)
                    })
            });
            if owned_group {
                // Current nonce-labelled process identity proves group ownership.
                unsafe {
                    libc::kill(-(root_pid as i32), libc::SIGKILL);
                }
            }
        }
        let _ = fs::remove_dir_all(&self.directory);
    }
}
