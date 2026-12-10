//! Native clipboard transport with bounded, owned subprocesses.
//!
//! Clipboard contents stay on standard input/output rather than command lines.
//! Never include clipboard bytes in errors or logs.

use std::io;

use tokio::process::Command;
use tokio::time::Duration;
#[cfg(test)]
use tokio::time::timeout;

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
pub async fn copy(text: &str) -> bool {
    let script = format!(
        "$ErrorActionPreference = 'Stop'; {POWERSHELL_UTF8_INPUT} Set-Clipboard -Value ([Console]::In.ReadToEnd())"
    );
    run_native_program(
        powershell_command(&script),
        text.as_bytes(),
        CLIPBOARD_TIMEOUT,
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
        run_native_program(powershell_command(&script), &[], CLIPBOARD_TIMEOUT)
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
        CLIPBOARD_TIMEOUT,
    )
    .await
    .is_ok()
}

#[cfg(target_os = "macos")]
pub async fn paste() -> Option<String> {
    decode_paste(
        run_native_program(macos_command("/usr/bin/pbpaste"), &[], CLIPBOARD_TIMEOUT)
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
    let deadline = tokio::time::Instant::now() + CLIPBOARD_TIMEOUT;
    for (program, args) in COMMANDS {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut command = Command::new(program);
        command.args(*args);
        if let Ok(output) = run_native_program(command, &[], remaining).await
            && let Some(text) = decode_paste(output)
        {
            return Some(text);
        }
    }
    None
}

fn decode_paste(bytes: Vec<u8>) -> Option<String> {
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.is_empty())
}

async fn run_native_program(
    command: Command,
    input: &[u8],
    deadline: Duration,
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
        return Err(io::Error::other("clipboard program failed"));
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
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert_eq!(result, text.as_bytes());
    }

    #[tokio::test]
    async fn native_transport_rejects_unsuccessful_exit() {
        let result =
            run_native_program(synthetic_command("exit 7"), &[], Duration::from_secs(10)).await;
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
            run_native_program(synthetic_command(script), &[], Duration::from_millis(100)),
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

    #[cfg(unix)]
    #[tokio::test]
    async fn inherited_output_pipe_does_not_outlive_deadline() {
        // The shell exits, but its child still owns the pipe. Waiting for EOF
        // must time out and terminate the owned process group.
        let result = timeout(
            Duration::from_secs(5),
            run_native_program(
                synthetic_command("sleep 30 & exit 0"),
                &[],
                Duration::from_millis(100),
            ),
        )
        .await
        .expect("inherited pipe cleanup must be bounded");
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }
}
