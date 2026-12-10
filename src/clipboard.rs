//! Native clipboard transport with bounded, owned subprocesses.
//!
//! Clipboard contents stay on standard input/output rather than command lines.
//! Never include clipboard bytes in errors or logs.

use std::io;

use tokio::process::Command;
#[cfg(test)]
use tokio::time::timeout;
use tokio::time::{Duration, Instant};

const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CLIPBOARD_BYTES: usize = 8 * 1024 * 1024;

#[cfg(target_os = "windows")]
fn powershell_command(script: &str) -> Command {
    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]);
    command
}

#[cfg(target_os = "windows")]
const POWERSHELL_UTF8_INPUT: &str =
    "[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false);";
#[cfg(target_os = "windows")]
const POWERSHELL_UTF8_OUTPUT: &str =
    "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false);";

#[cfg(target_os = "windows")]
fn windows_copy_script() -> String {
    format!(
        "$ErrorActionPreference = 'Stop'; {POWERSHELL_UTF8_INPUT} $value = [Console]::In.ReadToEnd(); if ($value.Length -eq 0) {{ Set-Clipboard }} else {{ Set-Clipboard -Value $value }}"
    )
}

#[cfg(target_os = "windows")]
pub async fn copy(text: &str) -> bool {
    run_native_program(
        powershell_command(&windows_copy_script()),
        text.as_bytes(),
        Instant::now() + CLIPBOARD_TIMEOUT,
    )
    .await
    .is_ok()
}

#[cfg(target_os = "windows")]
pub async fn paste() -> Option<String> {
    let script = format!(
        "$ErrorActionPreference = 'Stop'; {POWERSHELL_UTF8_OUTPUT} $value = Get-Clipboard -Raw; if ($null -ne $value) {{ [Console]::Write([string]$value) }}"
    );
    decode_paste(
        run_native_program(
            powershell_command(&script),
            &[],
            Instant::now() + CLIPBOARD_TIMEOUT,
        )
        .await
        .ok()?,
    )
}

#[cfg(target_os = "macos")]
fn macos_command(program: &str) -> Command {
    let mut command = Command::new(program);
    // pbcopy/pbpaste choose their text encoding from the locale. A launcher can
    // inherit the C locale even though the application's strings are UTF-8.
    command.env("LC_ALL", "en_US.UTF-8");
    command
}

#[cfg(target_os = "macos")]
pub async fn copy(text: &str) -> bool {
    run_native_program(
        macos_command("/usr/bin/pbcopy"),
        text.as_bytes(),
        Instant::now() + CLIPBOARD_TIMEOUT,
    )
    .await
    .is_ok()
}

#[cfg(target_os = "macos")]
pub async fn paste() -> Option<String> {
    decode_paste(
        run_native_program(
            macos_command("/usr/bin/pbpaste"),
            &[],
            Instant::now() + CLIPBOARD_TIMEOUT,
        )
        .await
        .ok()?,
    )
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
pub async fn copy(text: &str) -> bool {
    use base64::Engine as _;
    use std::io::Write as _;

    if text.len() > MAX_CLIPBOARD_BYTES {
        return false;
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let mut output = std::io::stdout();
    write!(output, "\x1b]52;c;{encoded}\x07")
        .and_then(|_| output.flush())
        .is_ok()
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
pub async fn paste() -> Option<String> {
    const COMMANDS: &[(&str, &[&str])] = &[
        ("wl-paste", &["-n"]),
        ("xclip", &["-selection", "clipboard", "-o"]),
        ("xsel", &["--clipboard", "--output"]),
    ];
    paste_from_commands(COMMANDS.iter().map(|(program, args)| {
        let mut command = Command::new(program);
        command.args(*args);
        command
    }))
    .await
}

#[cfg(any(test, all(not(target_os = "macos"), not(target_os = "windows"))))]
async fn paste_from_commands(commands: impl IntoIterator<Item = Command>) -> Option<String> {
    let deadline = Instant::now() + CLIPBOARD_TIMEOUT;
    for command in commands {
        if Instant::now() >= deadline {
            break;
        }
        match run_native_program(command, &[], deadline).await {
            // A successful backend owns the selection, even if its contents are
            // empty or not UTF-8. Never replace it with a different X11 selection.
            Ok(output) => return decode_paste(output),
            Err(error) if clipboard_backend_unavailable(&error) => {}
            // Rejected/oversized output, timeout, or cleanup failure ends this
            // paste attempt. Only an unavailable backend permits fallback.
            Err(_) => return None,
        }
    }
    None
}

#[cfg(any(test, all(not(target_os = "macos"), not(target_os = "windows"))))]
fn clipboard_backend_unavailable(error: &io::Error) -> bool {
    !crate::process_runner::program_cleanup_failed(error)
        && matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied | io::ErrorKind::NotConnected
        )
}

fn decode_paste(bytes: Vec<u8>) -> Option<String> {
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.is_empty())
}

async fn run_native_program(
    command: Command,
    input: &[u8],
    deadline: Instant,
) -> io::Result<Vec<u8>> {
    if input.len() > MAX_CLIPBOARD_BYTES {
        return Err(io::Error::other("clipboard input exceeded its limit"));
    }
    let captured = crate::process_runner::capture_owned_program(
        command,
        input,
        deadline,
        crate::process_runner::ProgramOutputLimit::Reject(MAX_CLIPBOARD_BYTES),
    )
    .await?;
    if !captured.output.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "clipboard backend unavailable",
        ));
    }
    Ok(captured.output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_command(script: &str) -> Command {
        #[cfg(windows)]
        {
            powershell_command(script)
        }
        #[cfg(not(windows))]
        {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            command
        }
    }

    #[test]
    fn paste_preserves_unicode_line_endings_and_trailing_content() {
        let text = "café e\u{301} 界 👩🏽‍💻\r\nline two\n  ";
        assert_eq!(
            decode_paste(text.as_bytes().to_vec()).as_deref(),
            Some(text)
        );
        assert_eq!(decode_paste(vec![0xff]), None);
        assert_eq!(decode_paste(Vec::new()), None);
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[tokio::test]
    #[ignore = "writes the real clipboard; requires explicit opt-in on a disposable CI runner"]
    async fn native_clipboard_roundtrip_preserves_text() {
        // Refuse before even reading the clipboard unless this disposable CI
        // invocation explicitly opted in. Never run against a user's desktop.
        assert!(
            std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
                && std::env::var("MOONDESK_TEST_NATIVE_CLIPBOARD").as_deref() == Ok("1"),
            "native clipboard smoke requires explicit opt-in on a disposable GitHub Actions runner"
        );

        for (name, text) in [
            ("unicode", "café e\u{301} 界 👩🏽‍💻\r\nline two\n  "),
            ("replacement", "replacement 界\n"),
            ("empty", ""),
        ] {
            assert!(
                copy(text).await,
                "native clipboard copy failed for the {name} fixture"
            );
            let actual = paste().await;
            let expected = (!text.is_empty()).then_some(text);
            // Do not print clipboard contents even if another process changes
            // the selection between the native write and read.
            assert!(
                actual.as_deref() == expected,
                "native clipboard contents did not match the {name} fixture"
            );
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_copy_clears_empty_input_and_preserves_nonempty_text() {
        // This local function replaces the cmdlet: the real clipboard is never accessed.
        let stub = r#"
function Set-Clipboard {
    [CmdletBinding()]
    param([AllowNull()][AllowEmptyCollection()][AllowEmptyString()][string[]] $Value)
    if (-not $PSBoundParameters.ContainsKey('Value')) {
        [Console]::Write('clear');
        return;
    }
    if ($Value.Count -ne 1 -or [string]::IsNullOrEmpty($Value[0])) {
        throw 'empty text must use the clear operation';
    }
    [Console]::Write('text:');
    [Console]::Write($Value[0]);
}
if ((Get-Command Set-Clipboard).CommandType -ne 'Function') {
    throw 'clipboard stub was not installed';
}
"#;
        let script = format!("{POWERSHELL_UTF8_OUTPUT} {stub} {}", windows_copy_script());
        for text in ["", " \r\n\t ", "café e\u{301} 界 👩🏽‍💻\r\nline two\n  "] {
            let expected = if text.is_empty() {
                "clear".to_owned()
            } else {
                format!("text:{text}")
            };
            let actual = run_native_program(
                powershell_command(&script),
                text.as_bytes(),
                Instant::now() + Duration::from_secs(10),
            )
            .await
            .expect("the production copy script must select the supported clipboard operation");
            assert_eq!(actual, expected.as_bytes());
        }
    }

    #[tokio::test]
    async fn native_transport_roundtrips_utf8_and_closes_stdin() {
        let text = "café e\u{301} 界 👩🏽‍💻\r\nline two\n  ";
        #[cfg(windows)]
        let script = format!(
            "{POWERSHELL_UTF8_INPUT} {POWERSHELL_UTF8_OUTPUT} [Console]::Write([Console]::In.ReadToEnd())"
        );
        #[cfg(not(windows))]
        let script = "cat".to_owned();
        let result = run_native_program(
            synthetic_command(&script),
            text.as_bytes(),
            Instant::now() + Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert_eq!(result, text.as_bytes());
    }

    #[tokio::test]
    async fn native_transport_rejects_unsuccessful_exit() {
        let result = run_native_program(
            synthetic_command("exit 7"),
            &[],
            Instant::now() + Duration::from_secs(10),
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn native_transport_deadline_bounds_a_hung_program() {
        #[cfg(windows)]
        let script = "Start-Sleep -Seconds 30";
        #[cfg(not(windows))]
        let script = "sleep 30";
        let result = timeout(
            Duration::from_secs(5),
            run_native_program(
                synthetic_command(script),
                &[],
                Instant::now() + Duration::from_millis(100),
            ),
        )
        .await
        .expect("clipboard cleanup must also be bounded");
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn bounded_reader_rejects_oversized_output() {
        let input = vec![b'x'; MAX_CLIPBOARD_BYTES + 1];
        assert!(
            crate::process_runner::read_program_output(
                input.as_slice(),
                crate::process_runner::ProgramOutputLimit::Reject(MAX_CLIPBOARD_BYTES)
            )
            .await
            .is_err()
        );
    }

    fn fallback_marker_command(marker: &std::path::Path) -> Command {
        #[cfg(windows)]
        let script = "[System.IO.File]::WriteAllText($env:MOON_CLIPBOARD_FALLBACK_MARKER, 'ran'); [Console]::Write('fallback')";
        #[cfg(not(windows))]
        let script = "printf ran > \"$MOON_CLIPBOARD_FALLBACK_MARKER\"; printf fallback";
        let mut command = synthetic_command(script);
        command.env("MOON_CLIPBOARD_FALLBACK_MARKER", marker);
        command
    }

    fn fallback_marker() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "moondesk-clipboard-fallback-{}.txt",
            uuid::Uuid::new_v4()
        ))
    }

    #[tokio::test]
    async fn oversized_backend_selection_does_not_fall_back_to_different_text() {
        #[cfg(windows)]
        let script = "[Console]::Write(('x' * 8388609))";
        #[cfg(not(windows))]
        let script = "head -c 8388609 /dev/zero";
        let marker = fallback_marker();
        let result =
            paste_from_commands([synthetic_command(script), fallback_marker_command(&marker)])
                .await;
        assert_eq!(result, None);
        assert!(
            !marker.exists(),
            "rejected selection must not invoke another backend"
        );
    }

    #[tokio::test]
    async fn empty_successful_backend_does_not_fall_back_to_different_text() {
        let marker = fallback_marker();
        let result = paste_from_commands([
            synthetic_command("exit 0"),
            fallback_marker_command(&marker),
        ])
        .await;
        assert_eq!(result, None);
        assert!(
            !marker.exists(),
            "an empty selection still belongs to its successful backend"
        );
    }

    #[test]
    fn cleanup_failure_never_allows_clipboard_backend_fallback() {
        for kind in [
            io::ErrorKind::NotFound,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::NotConnected,
        ] {
            assert!(clipboard_backend_unavailable(&io::Error::new(
                kind,
                "backend unavailable"
            )));
            let error = crate::process_runner::preserve_program_error(
                io::Error::new(kind, "backend unavailable"),
                Err(io::Error::other("secondary cleanup failure")),
            );
            assert_eq!(error.kind(), kind);
            assert!(!clipboard_backend_unavailable(&error));
        }
    }

    #[tokio::test]
    async fn unavailable_clipboard_backend_still_allows_fallback() {
        let marker = fallback_marker();
        let result = paste_from_commands([
            Command::new(marker.with_extension("missing")),
            fallback_marker_command(&marker),
        ])
        .await;
        assert_eq!(result.as_deref(), Some("fallback"));
        assert!(marker.is_file());
        std::fs::remove_file(marker).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn non_executable_clipboard_backend_allows_fallback() {
        use std::os::unix::fs::PermissionsExt as _;

        struct Cleanup(Vec<std::path::PathBuf>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for path in &self.0 {
                    let _ = std::fs::remove_file(path);
                }
            }
        }

        let marker = fallback_marker();
        let blocked = marker.with_extension("non-executable");
        let _cleanup = Cleanup(vec![blocked.clone(), marker.clone()]);
        std::fs::write(&blocked, "#!/bin/sh\nprintf unexpected").unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o600)).unwrap();
        let result =
            paste_from_commands([Command::new(&blocked), fallback_marker_command(&marker)]).await;
        assert_eq!(result.as_deref(), Some("fallback"));
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "ran");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inherited_output_pipe_does_not_outlive_deadline() {
        let fixture = crate::process_test_support::DescendantFixture::new("clipboard-inherited");
        let command = Command::from(fixture.command(true));
        let started = std::time::Instant::now();
        let deadline = Instant::now() + Duration::from_secs(4);
        let operation =
            tokio::spawn(async move { run_native_program(command, &[], deadline).await });
        let witness = fixture.wait_ready_async().await;
        let result = timeout(Duration::from_secs(6), operation)
            .await
            .expect("inherited pipe cleanup must be bounded")
            .expect("clipboard operation task");
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        fixture.assert_stopped_async(witness).await;
        assert!(started.elapsed() < Duration::from_secs(8));
    }
}
