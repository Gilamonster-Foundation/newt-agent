//! Bounded startup diagnostics from the MCP child's separate stderr pipe.

use newt_mcp_config::mcp::McpServerEntry;
use std::fmt;
use std::io::{self, ErrorKind};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::task::JoinHandle;
use tokio::time::Instant;

const MAX_LINE: usize = 1024;
const EXIT_GRACE: Duration = Duration::from_millis(100);

#[derive(Default)]
struct StderrLines {
    last: Vec<u8>,
    current: Vec<u8>,
    oversized: bool,
}

impl StderrLines {
    fn push(&mut self, bytes: &[u8]) {
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            let line = part.strip_suffix(b"\n").unwrap_or(part);
            if !self.oversized {
                if self.current.len() + line.len() > MAX_LINE {
                    self.oversized = true;
                    self.current.clear();
                } else {
                    self.current.extend_from_slice(line);
                }
            }
            if part.ends_with(b"\n") {
                self.end_line();
            }
        }
    }

    fn end_line(&mut self) {
        if self.oversized {
            self.last.clear();
            self.last.extend_from_slice(b"[oversized line withheld]");
        } else if self.current.iter().any(|b| !b.is_ascii_whitespace()) {
            std::mem::swap(&mut self.last, &mut self.current);
        }
        self.current.clear();
        self.oversized = false;
    }
}

fn sanitize(line: &[u8], private_values: &[String]) -> Option<String> {
    let stripped = newt_core::tty::width::strip_ansi(std::str::from_utf8(line).ok()?);
    let clean: String = stripped
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control() && !matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
        .collect();
    let text = clean.trim();
    if text.is_empty() {
        return None;
    }
    let redacted = newt_core::redact_secrets(text);
    let lower = text.to_ascii_lowercase();
    // Header values can be short, quoted or split by spaces. Withhold the
    // whole line when it carries credential syntax, including URL userinfo.
    if private_values.iter().any(|v| text.contains(v.as_str()))
        || text
            .split_whitespace()
            .any(newt_core::config::url_carries_secrets)
        || [
            "authorization",
            "cookie",
            "bearer ",
            "basic ",
            "token",
            "secret",
            "password",
            "passwd",
            "passphrase",
            "api_key",
            "api-key",
            "apikey",
            "credential",
            "private key",
            "signature",
            "--user ",
            "key=",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return Some("[credential-bearing line withheld]".into());
    }
    Some(redacted)
}

/// The child may report just a rejected credential, without its flag or header.
/// Reuse the config audit's argv classification so ordinary arguments (including
/// short switches and package names) do not suppress useful runtime errors.
fn private_startup_values(
    entry: &McpServerEntry,
    grants: Vec<(String, String)>,
    parent_value: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<String> {
    let passthrough = newt_core::mcp_stdio_env_passthrough();
    let mut values = Vec::new();
    let mut remember = |value: &str| {
        // Only the last stderr line is surfaced, even for a multiline secret.
        values.extend(
            value
                .lines()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
        );
    };
    for (key, value) in grants {
        // The assembled map also contains shell-env drop-ins. A drop-in can
        // override an allowlisted key, so compare its actual value as well.
        let public = passthrough
            .iter()
            .any(|k| newt_core::ambient_shell::same_env_key(&key, k, cfg!(windows)))
            && parent_value(&key).as_deref() == Some(std::ffi::OsStr::new(&value));
        if !public {
            remember(&value);
        }
    }
    for (arg, masked) in entry
        .args
        .iter()
        .zip(newt_core::config::redact_arg_secrets(&entry.args))
    {
        if masked != *arg {
            if let Some(value) = masked
                .strip_suffix(newt_core::Config::REDACTED)
                .and_then(|prefix| arg.strip_prefix(prefix))
            {
                remember(value);
                // Headers can echo only the field value or bearer token, basic
                // auth only the password, and cookies only a cookie value.
                let field = value.split_once(':').map_or(value, |(_, tail)| tail.trim());
                remember(field);
                if let Some((scheme, credential)) = field.split_once(char::is_whitespace) {
                    if scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("basic")
                    {
                        remember(credential.trim());
                    }
                }
                for cookie in field.split(';') {
                    if let Some((_, cookie_value)) = cookie.split_once('=') {
                        remember(cookie_value.trim_matches('"'));
                    }
                }
            }
        }
        if newt_core::config::url_carries_secrets(arg) {
            if let Ok(url) = reqwest::Url::parse(arg) {
                remember(url.username());
                if let Some(password) = url.password() {
                    remember(password);
                }
                for (key, value) in url.query_pairs() {
                    if newt_core::config::url_carries_secrets(&format!("?{key}=x")) {
                        remember(&value);
                    }
                }
            }
        }
    }
    values.sort_unstable();
    values.dedup();
    values
}

pub(super) struct StderrDrain {
    task: JoinHandle<()>,
    lines: Option<Arc<Mutex<StderrLines>>>,
    private_values: Vec<String>,
}

impl StderrDrain {
    pub(super) fn spawn(
        mut pipe: impl AsyncRead + Unpin + Send + 'static,
        entry: &McpServerEntry,
        grants: Vec<(String, String)>,
    ) -> Self {
        let private_values = private_startup_values(entry, grants, |key| std::env::var_os(key));
        let lines = Arc::new(Mutex::new(StderrLines::default()));
        let capture = Arc::downgrade(&lines);
        let task = tokio::spawn(async move {
            let mut buf = [0; 4096];
            while let Ok(n) = pipe.read(&mut buf).await {
                if let Some(lines) = capture.upgrade() {
                    let mut lines = lines.lock().expect("stderr capture");
                    if n == 0 {
                        lines.end_line();
                    } else {
                        lines.push(&buf[..n]);
                    }
                }
                if n == 0 {
                    break;
                }
            }
        });
        Self {
            task,
            lines: Some(lines),
            private_values,
        }
    }

    pub(super) fn finish_startup(&mut self) {
        self.lines = None;
        self.private_values.clear();
    }

    pub(super) async fn startup_error(
        &self,
        error: anyhow::Error,
        phase: &'static str,
        deadline: Instant,
        mut try_wait: impl FnMut() -> io::Result<Option<ExitStatus>>,
    ) -> anyhow::Error {
        let closed = error.downcast_ref::<io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                ErrorKind::UnexpectedEof
                    | ErrorKind::BrokenPipe
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
            )
        });
        let timed_out = error.is::<tokio::time::error::Elapsed>();
        if !closed && !timed_out {
            return error;
        }

        // stdout EOF, stderr EOF and process exit are independent. Give them
        // a bounded chance to converge without killing a still-running child.
        let until = deadline.min(Instant::now() + EXIT_GRACE);
        let status = loop {
            let status = try_wait().ok().flatten();
            if timed_out && status.is_none() {
                return error;
            }
            if Instant::now() >= until || (status.is_some() && self.task.is_finished()) {
                break status;
            }
            tokio::time::sleep_until(until.min(Instant::now() + Duration::from_millis(5))).await;
        };
        let stderr = self.lines.as_ref().and_then(|lines| {
            let last = lines.lock().expect("stderr capture").last.clone();
            sanitize(&last, &self.private_values)
        });
        let reason = if timed_out {
            "timed out"
        } else {
            "closed the connection"
        };
        anyhow::Error::new(StdioClose {
            cause: error,
            phase,
            reason,
            status,
            stderr,
        })
    }
}

impl Drop for StderrDrain {
    fn drop(&mut self) {
        // Descendants may still own a pipe writer after the MCP child exits.
        self.task.abort();
    }
}

struct StdioClose {
    cause: anyhow::Error,
    phase: &'static str,
    reason: &'static str,
    status: Option<ExitStatus>,
    stderr: Option<String>,
}

impl fmt::Display for StdioClose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.cause, f)
    }
}

// General logs and error chains must never include child-authored stderr.
impl fmt::Debug for StdioClose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for StdioClose {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause.source()
    }
}

/// Operator-only description of a stdio startup close, including the last
/// sanitized stderr line when available. Keep this out of logs and model input.
#[must_use]
pub fn stdio_close_diagnostic(error: &anyhow::Error) -> Option<String> {
    let close = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<StdioClose>())?;
    let status = close.status.map_or_else(
        || "exit status unavailable".to_string(),
        |status| {
            status
                .code()
                .map_or_else(|| status.to_string(), |code| format!("exit code {code}"))
        },
    );
    let stderr = close.stderr.as_deref().unwrap_or("unavailable");
    Some(format!(
        "server {} during `{}` · {status} · stderr: {stderr}",
        close.reason, close.phase
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    fn entry() -> McpServerEntry {
        serde_json::from_str("{}").unwrap()
    }

    fn closed() -> anyhow::Error {
        io::Error::new(
            ErrorKind::UnexpectedEof,
            "server closed the connection during initialize",
        )
        .into()
    }

    #[test]
    fn stderr_lines_bound_even_unterminated_input_and_keep_the_last_nonblank_line() {
        let mut lines = StderrLines::default();
        for _ in 0..1000 {
            lines.push(&[b'x'; 100]);
        }
        assert!(lines.current.len() <= MAX_LINE);
        lines.push(b"\n");
        assert_eq!(lines.last, b"[oversized line withheld]");
        lines.push(b"old\nfi");
        lines.push(b"nal\r\n\n");
        lines.end_line();
        assert_eq!(sanitize(&lines.last, &[]).as_deref(), Some("final"));
    }

    #[test]
    fn stderr_sanitizes_terminal_controls_and_withholds_credentials() {
        assert_eq!(
            sanitize(
                b"\x1b[32mhello\x1b[0m\x1b]8;;https://192.0.2.1\x07!\x1b]8;;\x07\x08",
                &[]
            )
            .as_deref(),
            Some("hello!")
        );
        assert_eq!(
            sanitize("missing\u{202e} file".as_bytes(), &[]).as_deref(),
            Some("missing file")
        );
        assert_eq!(sanitize(&[255], &[]), None);
        for line in [
            "Authorization: Basic abc",
            "Set-Cookie: sid=q",
            "Basic\tshort-value",
            "https://u:p@192.0.2.1",
            "https://192.0.2.1/a?sig=abc",
            "failure: opaque-test-value",
            "api_key = 'short'",
        ] {
            assert_eq!(
                sanitize(line.as_bytes(), &["opaque-test-value".into()]).as_deref(),
                Some("[credential-bearing line withheld]")
            );
        }
        assert_eq!(
            sanitize(b"bad sk-abcdefghijklmnopqrstuvwxyz", &[]).as_deref(),
            Some("bad [REDACTED]")
        );
    }

    #[test]
    fn opaque_argv_credentials_stay_private_even_without_their_flag() {
        let mut entry = entry();
        entry.args = [
            "-x",
            "a",
            "fixture-module",
            "--api-key",
            "opaque-one",
            "--token=opaque-two",
            "-uworker:opaque-three",
            "--header",
            "Authorization: Bearer opaque-four",
            "-b",
            "session=opaque-five; second=opaque-six",
            "https://192.0.2.1/path?sig=opaque-seven",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let private = private_startup_values(&entry, vec![], |_| None);
        for value in [
            "opaque-one",
            "opaque-two",
            "opaque-three",
            "opaque-four",
            "opaque-five",
            "opaque-six",
            "opaque-seven",
        ] {
            assert_eq!(
                sanitize(format!("rejected {value}").as_bytes(), &private).as_deref(),
                Some("[credential-bearing line withheld]")
            );
        }
        let line = "a fixture-module failed to load";
        assert_eq!(sanitize(line.as_bytes(), &private).as_deref(), Some(line));
    }

    #[test]
    fn shell_env_overrides_are_private_while_inherited_paths_remain_useful() {
        let grants = [
            ("HOME", "/home/fixture"),
            ("PATH", "/bin"),
            ("LANG", "opaque-override"),
            ("CUSTOM", "opaque-first\nopaque-second"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let private = private_startup_values(&entry(), grants, |key| {
            match key {
                "HOME" => Some("/home/fixture"),
                "PATH" => Some("/bin"),
                "LANG" => Some("en_US.UTF-8"),
                _ => None,
            }
            .map(std::ffi::OsString::from)
        });
        for value in ["opaque-override", "opaque-first", "opaque-second"] {
            assert_eq!(
                sanitize(value.as_bytes(), &private).as_deref(),
                Some("[credential-bearing line withheld]")
            );
        }
        let line = "could not load /home/fixture/bin/module";
        assert_eq!(sanitize(line.as_bytes(), &private).as_deref(), Some(line));
    }

    #[tokio::test(start_paused = true)]
    async fn stderr_and_status_reach_only_the_operator_accessor() {
        let input = &b"old\nserver could not load module"[..];
        let stderr = StderrDrain::spawn(input, &entry(), vec![]);
        let err = stderr
            .startup_error(closed(), "initialize", Instant::now() + EXIT_GRACE, || {
                Ok(Some(ExitStatus::default()))
            })
            .await
            .context("connecting fixture");
        let detail = stdio_close_diagnostic(&err).unwrap();
        assert!(detail.contains("exit code 0"), "{detail}");
        assert!(
            detail.ends_with("stderr: server could not load module"),
            "{detail}"
        );
        for general in [
            format!("{err}"),
            format!("{err:#}"),
            format!("{err:?}"),
            format!("{err:#?}"),
        ] {
            assert!(!general.contains("could not load module"), "{general}");
        }
        assert!(stdio_close_diagnostic(&anyhow::anyhow!("other failure")).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn open_pipe_and_running_child_cannot_hold_failure_or_drop_open() {
        let (mut writer, pipe) = tokio::io::duplex(256);
        let stderr = StderrDrain::spawn(
            pipe,
            &entry(),
            vec![("CUSTOM".into(), "opaque-test-value".into())],
        );
        writer
            .write_all(b"error: opaque-test-value\n")
            .await
            .unwrap();
        let start = Instant::now();
        let err = stderr
            .startup_error(
                closed(),
                "initialize",
                start + Duration::from_secs(20),
                || Ok(None),
            )
            .await;
        let detail = stdio_close_diagnostic(&err).unwrap();
        assert!(detail.contains("exit status unavailable"), "{detail}");
        assert!(
            detail.contains("credential-bearing line withheld"),
            "{detail}"
        );
        assert_eq!(Instant::now() - start, EXIT_GRACE);
        drop(stderr);
        tokio::task::yield_now().await;
        assert!(writer.write_all(b"x").await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn expired_handshake_with_inherited_pipes_reports_the_dead_child_immediately() {
        use std::os::unix::process::ExitStatusExt;
        let (_writer, pipe) = tokio::io::duplex(64);
        let stderr = StderrDrain::spawn(pipe, &entry(), vec![]);
        let elapsed = tokio::time::timeout(Duration::ZERO, std::future::pending::<()>())
            .await
            .unwrap_err();
        let start = Instant::now();
        let err = stderr
            .startup_error(elapsed.into(), "initialize", start, || {
                Ok(Some(ExitStatus::from_raw(15)))
            })
            .await;
        let detail = stdio_close_diagnostic(&err).unwrap();
        assert!(
            detail.contains("timed out") && detail.contains("signal") && detail.contains("15"),
            "{detail}"
        );
        assert!(detail.ends_with("stderr: unavailable"));
        assert_eq!(Instant::now(), start);
    }
}
