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
    use crate::process_test_support::DescendantFixture;
    use std::path::PathBuf;
    use tokio::time::{Duration, timeout};

    const FIXTURE_ENV: &str = "MOONDESK_TEST_TERMINATION_FIXTURE";

    // Inert in the ordinary suite. Its parent signals only this disposable
    // executable and observes the separate owned worker and descendant.
    #[tokio::test]
    async fn termination_fixture() {
        let Some(directory) = std::env::var_os(FIXTURE_ENV) else {
            return;
        };
        let directory = PathBuf::from(directory);
        let fixture = DescendantFixture::from_environment().unwrap();
        let mut signals = TerminationSignals::install().unwrap();
        let command = tokio::process::Command::from(fixture.command(false));
        let mut worker = crate::process_runner::spawn_owned_program(command).unwrap();
        let witness = fixture.wait_ready_async().await;
        assert_eq!(worker.pid(), Some(witness.root_pid));
        std::fs::write(directory.join("ready"), witness.root_pid.to_string()).unwrap();

        tokio::select! {
            _ = signals.recv() => {},
            _ = tokio::time::sleep(Duration::from_secs(20)) => panic!("signal was not handled"),
        }
        crate::process_runner::terminate_owned_program(&mut worker)
            .await
            .unwrap();
        std::fs::write(directory.join("cleaned"), "done").unwrap();
    }

    struct FixtureCleanup {
        directory: PathBuf,
    }

    impl Drop for FixtureCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }

    #[tokio::test]
    async fn term_and_hup_run_owned_process_cleanup_before_exiting() {
        for signal in [libc::SIGTERM, libc::SIGHUP] {
            let directory =
                std::env::temp_dir().join(format!("moondesk-termination-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&directory).unwrap();
            let _cleanup = FixtureCleanup {
                directory: directory.clone(),
            };
            let fixture = DescendantFixture::new("termination");
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "termination::tests::termination_fixture",
                    "--nocapture",
                ])
                .env(FIXTURE_ENV, &directory);
            fixture.configure_environment(&mut command);
            let mut child = tokio::process::Command::from(command)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::inherit())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let worker_pid = timeout(Duration::from_secs(10), async {
                loop {
                    if let Ok(value) = std::fs::read_to_string(directory.join("ready"))
                        && let Ok(pid) = value.parse::<u32>()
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
            let witness = fixture.wait_ready_async().await;
            assert_eq!(worker_pid, witness.root_pid);
            let fixture_pid = child.id().expect("owned fixture PID");
            assert_ne!(fixture_pid, witness.root_pid);
            assert_ne!(fixture_pid, witness.child_pid);
            let started = std::time::Instant::now();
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
            fixture.assert_stopped_async(witness).await;
            assert!(started.elapsed() < Duration::from_secs(10));
        }
    }
}
