//! Graceful Unix service shutdown, separate from interactive Ctrl+C confirmation.
use std::io;

pub struct TerminationSignals {
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(unix)]
    hangup: tokio::signal::unix::Signal,
}

impl TerminationSignals {
    pub fn install() -> io::Result<Self> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            Ok(Self {
                terminate: signal(SignalKind::terminate())?,
                hangup: signal(SignalKind::hangup())?,
            })
        }
        #[cfg(not(unix))]
        {
            Ok(Self {})
        }
    }

    pub async fn recv(&mut self) {
        #[cfg(unix)]
        tokio::select! {
            _ = self.terminate.recv() => {},
            _ = self.hangup.recv() => {},
        }
        #[cfg(not(unix))]
        std::future::pending::<()>().await;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tokio::time::{Duration, timeout};

    const FIXTURE_ENV: &str = "MOONDESK_TEST_TERMINATION_FIXTURE";

    // This test is inert in the ordinary suite. The parent test invokes only
    // this exact test in a disposable process before sending it a real signal.
    #[tokio::test]
    async fn termination_fixture() {
        let Some(directory) = std::env::var_os(FIXTURE_ENV) else {
            return;
        };
        let directory = PathBuf::from(directory);
        let mut signals = TerminationSignals::install().unwrap();
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", "sleep 30"]);
        let mut worker = crate::process_runner::spawn_owned_program(command).unwrap();
        std::fs::write(directory.join("ready"), worker.pid().unwrap().to_string()).unwrap();

        // A termination request wins even while the application's foreground
        // future is idle; cleanup follows without a confirmation keystroke.
        tokio::select! {
            _ = signals.recv() => {},
            _ = tokio::time::sleep(Duration::from_secs(20)) => panic!("signal was not handled"),
        }
        worker.terminate_tree().await;
        timeout(Duration::from_secs(3), worker.wait())
            .await
            .unwrap()
            .unwrap();
        worker.disarm().await;
        std::fs::write(directory.join("cleaned"), "done").unwrap();
    }

    struct FixtureCleanup {
        directory: PathBuf,
        armed: bool,
    }

    impl Drop for FixtureCleanup {
        fn drop(&mut self) {
            if self.armed
                && let Ok(value) = std::fs::read_to_string(self.directory.join("ready"))
                && let Ok(pid) = value.parse::<i32>()
                && pid > 1
            {
                // This PID is written only by our disposable fixture and owns
                // its own group. Never signal the running MoonDesk host.
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
            }
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    #[tokio::test]
    async fn term_and_hup_run_owned_process_cleanup_before_exiting() {
        for signal in [libc::SIGTERM, libc::SIGHUP] {
            let directory =
                std::env::temp_dir().join(format!("moondesk-termination-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&directory).unwrap();
            let mut cleanup = FixtureCleanup {
                directory: directory.clone(),
                armed: true,
            };
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "termination::tests::termination_fixture",
                    "--nocapture",
                ])
                .env(FIXTURE_ENV, &directory)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::inherit())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let worker_pid = timeout(Duration::from_secs(10), async {
                loop {
                    if let Ok(value) = std::fs::read_to_string(directory.join("ready"))
                        && let Ok(pid) = value.parse::<i32>()
                    {
                        break pid;
                    }
                    if let Some(status) = child.try_wait().unwrap() {
                        panic!("fixture exited before readiness: {status}");
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("fixture must become ready");
            let fixture_pid = child.id().expect("owned fixture PID");
            assert_eq!(unsafe { libc::kill(fixture_pid as i32, signal) }, 0);
            let status = timeout(Duration::from_secs(10), child.wait())
                .await
                .expect("graceful shutdown must finish")
                .unwrap();
            assert!(
                status.success(),
                "fixture must return through normal cleanup"
            );
            assert!(directory.join("cleaned").is_file());
            assert_eq!(
                unsafe { libc::kill(worker_pid, 0) },
                -1,
                "owned worker must be reaped"
            );
            cleanup.armed = false;
        }
    }
}
