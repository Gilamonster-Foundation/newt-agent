//! The `--ambient` posture's shell and environment (#978).
//!
//! Under [`crate::launch_authority::LaunchAuthority::ambient`], `run_command` runs the
//! operator's login shell (`$SHELL`) instead of `bash -c`, so zsh functions, aliases and
//! rc-set `PATH` exist, and the child (and stdio MCP servers) keep the full process
//! environment, so `DISPLAY`, `WAYLAND_DISPLAY`, `DBUS_SESSION_BUS_ADDRESS` and
//! `XDG_RUNTIME_DIR` reach a browser launch.
//!
//! Both are pure here: the caller supplies `$SHELL` and the environment, so the unit tier
//! needs no process env. Every other posture is untouched, with one exception:
//! [`with_posix_command_discovery`] is the host `bash -c` route's `which` shim, so every
//! host command gets it, ambient or not (#3160). The rest runs only once the caller has
//! seen `ambient()`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Supply a portable `which` to a POSIX interpreter without an external utility: the
/// shell's own `command -v`, including its current `PATH`. Apply only at a POSIX
/// interpreter boundary, after inspecting the user command. Copied from agent-bridle's
/// tool-shell so the host route needs no confinement backend (#3160, the `confine` feature);
/// `the_which_shim_is_the_one_bridle_supplies` keeps the two equal. The prelude shares the
/// first source line and adds no lines: diagnostic columns on the first line include the
/// prefix, and columns on later lines are unchanged.
pub(crate) fn with_posix_command_discovery(command: &str) -> String {
    format!("which() {{ command -v -- \"$@\"; }}; {command}")
}

/// The login shells `--ambient` runs: POSIX-compatible ones only, so the POSIX guidance the
/// model always gets is true. `(basename, interactive)`; interactive (`-i`) is what reads
/// `~/.zshrc` / `~/.bashrc`, where aliases and functions live. Any other `$SHELL` (fish, nu,
/// xonsh, ...) runs `/bin/sh -c` instead.
const POSIX_LOGIN_SHELLS: &[(&str, bool)] = &[
    ("sh", false),
    ("dash", false),
    ("bash", true),
    ("zsh", true),
    ("ksh", true),
];

/// Do two environment variable names name the same variable? Windows names are
/// case-insensitive (and case-preserving); elsewhere they are exact.
#[must_use]
pub fn same_env_key(a: &str, b: &str, case_insensitive: bool) -> bool {
    if case_insensitive {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// What `$SHELL` resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmbientShell {
    /// Run this program with `args` then the command (`-l -i -c` / `-l -c`).
    Login {
        program: PathBuf,
        args: &'static [&'static str],
    },
    /// `$SHELL` cannot be used; run `/bin/sh -c` and say why.
    Fallback { reason: String },
}

impl AmbientShell {
    /// Resolve `$SHELL`. Unset, empty, relative (it would resolve against the workspace the
    /// agent can write) or not a POSIX shell fails closed to [`Self::Fallback`].
    #[must_use]
    pub fn resolve(shell: Option<&OsStr>) -> Self {
        let fallback = |reason: &str| Self::Fallback {
            reason: reason.to_string(),
        };
        let Some(shell) = shell.filter(|s| !s.is_empty()) else {
            return fallback("$SHELL is not set");
        };
        let path = Path::new(shell);
        if !path.is_absolute() {
            return fallback("$SHELL is not an absolute path");
        }
        let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
        match POSIX_LOGIN_SHELLS.iter().find(|(n, _)| *n == name) {
            Some((_, interactive)) => Self::Login {
                program: path.to_path_buf(),
                args: if *interactive {
                    &["-l", "-i", "-c"]
                } else {
                    &["-l", "-c"]
                },
            },
            None => Self::Fallback {
                reason: format!("$SHELL is {name}, not a POSIX shell"),
            },
        }
    }

    /// [`Self::resolve`], then fail closed when the login shell is not a file on this host:
    /// a path that does not exist cannot run, and saying otherwise would mislead.
    #[must_use]
    pub fn resolve_checked(shell: Option<&OsStr>, exists: impl Fn(&Path) -> bool) -> Self {
        match Self::resolve(shell) {
            Self::Login { program, .. } if !exists(&program) => Self::Fallback {
                reason: "$SHELL does not exist".to_string(),
            },
            other => other,
        }
    }

    /// The shell this process would run for ambient `run_command`: `$SHELL`, checked against
    /// the file system. The one resolution the dispatch and the banner share.
    #[must_use]
    pub fn resolve_host() -> Self {
        Self::resolve_checked(std::env::var_os("SHELL").as_deref(), Path::is_file)
    }

    /// What runs, for the session banner.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Login { program, args } => {
                format!("login shell {} {}", program.display(), args.join(" "))
            }
            Self::Fallback { reason } => {
                format!("/bin/sh -c ({reason}; ambient commands run /bin/sh -c with your full environment)")
            }
        }
    }
}

/// The full process environment for an ambient child: every variable that is valid text,
/// minus newt's own control plane (`strip`: authority switches, newt's secrets, config
/// redirects), which no posture hands a child. Sorted by name. Names compare the way the
/// host does (case-insensitively on Windows).
#[must_use]
pub fn child_env(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    strip: &[&str],
) -> Vec<(String, String)> {
    child_env_with(vars, strip, cfg!(windows))
}

/// [`child_env`] with the name comparison chosen by the caller, so both can be tested anywhere.
#[must_use]
pub fn child_env_with(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    strip: &[&str],
    case_insensitive: bool,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = vars
        .into_iter()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| !strip.iter().any(|s| same_env_key(s, k, case_insensitive)))
        .collect();
    env.sort();
    env
}

const JOB_CONTROL_NOTICE: &str = "bash: no job control in this shell";
const PROCESS_GROUP_NOTICE_START: &str = "bash: cannot set terminal process group (";

/// Drop the two lines an interactive bash prints when it has no controlling terminal
/// (`cannot set terminal process group`, `no job control`): they come from the `-i` this
/// posture asks for, not from the command, and would otherwise lead every result.
/// Only those exact diagnostics, wherever they appear; every other byte is kept.
#[must_use]
pub fn strip_interactive_noise(stderr: &[u8]) -> Vec<u8> {
    let noise = |line: &[u8]| {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end();
        line == JOB_CONTROL_NOTICE
            || (line.starts_with(PROCESS_GROUP_NOTICE_START)
                && line.ends_with("): Inappropriate ioctl for device"))
    };
    let mut out = Vec::with_capacity(stderr.len());
    for line in stderr.split_inclusive(|b| *b == b'\n') {
        if !noise(line) {
            out.extend_from_slice(line);
        }
    }
    out
}

/// [`strip_interactive_noise`] for output that arrives in pieces, so the live view of a
/// running command leaves out the same lines as its result (#3997). A piece that ends
/// inside a line is shown at once, unless that line could still turn out to be one of
/// the two diagnostics.
#[derive(Debug, Default)]
pub struct InteractiveNoiseFilter {
    /// The start of the current line, not shown yet.
    held: Vec<u8>,
    /// The start of the current line was shown, so the line is not a diagnostic.
    mid_line: bool,
}

impl InteractiveNoiseFilter {
    /// Longer than either diagnostic. A held line that passes it is shown as it is.
    const HOLD_LIMIT: usize = 256;

    /// Take the next bytes and return what can be shown now.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(chunk.len());
        for piece in chunk.split_inclusive(|b| *b == b'\n') {
            let ended = piece.ends_with(b"\n");
            self.held.extend_from_slice(piece);
            if self.mid_line {
                out.append(&mut self.held);
            } else if ended {
                out.extend(strip_interactive_noise(&std::mem::take(&mut self.held)));
            } else if !may_be_noise(&self.held) || self.held.len() > Self::HOLD_LIMIT {
                out.append(&mut self.held);
                self.mid_line = true;
            }
            if ended {
                self.mid_line = false;
            }
        }
        out
    }

    /// The stream ended: return what was held back, unless it is a diagnostic.
    pub fn finish(&mut self) -> Vec<u8> {
        strip_interactive_noise(&std::mem::take(&mut self.held))
    }
}

/// Whether a line that starts with `start` can still be one of the two diagnostics.
fn may_be_noise(start: &[u8]) -> bool {
    let group = PROCESS_GROUP_NOTICE_START.as_bytes();
    JOB_CONTROL_NOTICE.as_bytes().starts_with(start)
        || group.starts_with(start)
        || start.starts_with(group)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #3160: the shim is bridle's own, copied so the host route needs no confinement backend;
    /// while bridle is a dependency the two must agree, byte for byte.
    #[cfg(feature = "confine")]
    #[test]
    fn the_which_shim_is_the_one_bridle_supplies() {
        for command in ["which cargo", "echo 'a b' | wc -c", ""] {
            assert_eq!(
                with_posix_command_discovery(command),
                agent_bridle_tool_shell::with_posix_command_discovery(command)
            );
        }
    }

    #[cfg(unix)]
    fn os(s: &str) -> Option<OsString> {
        Some(OsString::from(s))
    }

    /// Fail closed: nothing the agent could plant in a relative path runs as the shell.
    #[test]
    fn the_full_env_keeps_the_display_variables_and_drops_the_control_plane() {
        let vars = [
            ("DISPLAY", ":0"),
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/user/1000/bus"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("PATH", "/usr/bin"),
            ("NEWT_AGENT_KEY", "secret"),
            ("NEWT_FULL_ACCESS", "1"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let env = child_env(vars, &["NEWT_AGENT_KEY", "NEWT_FULL_ACCESS"]);
        let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            names,
            [
                "DBUS_SESSION_BUS_ADDRESS",
                "DISPLAY",
                "PATH",
                "WAYLAND_DISPLAY",
                "XDG_RUNTIME_DIR"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_variable_that_is_not_text_is_skipped_not_mangled() {
        use std::os::unix::ffi::OsStringExt;
        let bad = OsString::from_vec(vec![0xff, 0xfe]);
        let env = child_env(
            [
                (OsString::from("GOOD"), OsString::from("1")),
                (OsString::from("BAD"), bad),
            ],
            &[],
        );
        assert_eq!(env, [("GOOD".to_string(), "1".to_string())]);
    }

    #[test]
    fn only_the_bash_job_control_diagnostics_are_stripped() {
        let noisy = b"bash: cannot set terminal process group (1544202): Inappropriate ioctl for device\nbash: no job control in this shell\nreal error\nbash: no job control in this shell extra\n";
        assert_eq!(
            String::from_utf8(strip_interactive_noise(noisy)).unwrap(),
            "real error\nbash: no job control in this shell extra\n"
        );
        assert_eq!(strip_interactive_noise(b""), b"");
        assert_eq!(strip_interactive_noise(b"no newline"), b"no newline");
    }

    /// #3997: the live view gets the stream in pieces. Feeding the filter any split of
    /// the same bytes shows what `strip_interactive_noise` keeps of the whole.
    #[test]
    fn the_stream_filter_agrees_with_the_whole_buffer_filter_at_every_split() {
        let noisy = b"bash: cannot set terminal process group (-1): Inappropriate ioctl for device\nbash: no job control in this shell\nreal error\nxbash: no job control in this shell\nbash: no job control in this shell";
        let want = strip_interactive_noise(noisy);
        assert_eq!(
            String::from_utf8_lossy(&want),
            "real error\nxbash: no job control in this shell\n"
        );
        for step in 1..=noisy.len() {
            let mut filter = InteractiveNoiseFilter::default();
            let mut shown = Vec::new();
            for chunk in noisy.chunks(step) {
                shown.extend(filter.push(chunk));
            }
            shown.extend(filter.finish());
            assert_eq!(
                String::from_utf8_lossy(&shown),
                String::from_utf8_lossy(&want),
                "in pieces of {step}"
            );
        }
    }

    /// #3997: ordinary output is not held until its line ends, and only the start of a
    /// line that may be a diagnostic waits.
    #[test]
    fn the_stream_filter_shows_ordinary_output_at_once() {
        let mut filter = InteractiveNoiseFilter::default();
        assert_eq!(filter.push(b"progress 40%"), b"progress 40%");
        assert_eq!(filter.push(b" done\nbash: no job"), b" done\n");
        assert_eq!(filter.push(b"s left\n"), b"bash: no jobs left\n");
        assert_eq!(
            filter.push(b"bash: cannot set terminal process group ("),
            b""
        );
        let long = vec![b'x'; 300];
        let shown = filter.push(&long);
        assert_eq!(
            shown.len(),
            41 + 300,
            "a line too long to be the diagnostic is shown"
        );
        assert_eq!(filter.finish(), b"");
    }

    #[test]
    fn windows_names_compare_case_insensitively_and_unix_names_exactly() {
        let vars = || {
            ["Newt_Agent_Key", "newt_operator_key", "Path", "KEEP"]
                .map(|k| (OsString::from(k), OsString::from("v")))
        };
        let strip = ["NEWT_AGENT_KEY", "NEWT_OPERATOR_KEY"];
        let windows: Vec<String> = child_env_with(vars(), &strip, true)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(
            windows,
            ["KEEP", "Path"],
            "mixed-case secrets are stripped on Windows"
        );
        let unix: Vec<String> = child_env_with(vars(), &strip, false)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(unix.len(), 4, "exact names elsewhere");
    }

    #[cfg(unix)]
    #[test]
    fn a_login_shell_that_is_not_a_file_falls_back() {
        let got = AmbientShell::resolve_checked(Some("/no/such/zsh".as_ref()), |_| false);
        assert_eq!(
            got,
            AmbientShell::Fallback {
                reason: "$SHELL does not exist".to_string()
            }
        );
        let ok = AmbientShell::resolve_checked(Some("/bin/sh".as_ref()), |_| true);
        assert!(matches!(ok, AmbientShell::Login { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn a_posix_login_shell_runs_login_and_interactive_where_it_reads_its_rc() {
        for (shell, args) in [
            ("/usr/bin/zsh", &["-l", "-i", "-c"][..]),
            ("/bin/bash", &["-l", "-i", "-c"][..]),
            ("/usr/bin/ksh", &["-l", "-i", "-c"][..]),
            ("/bin/dash", &["-l", "-c"][..]),
            ("/bin/sh", &["-l", "-c"][..]),
        ] {
            match AmbientShell::resolve(os(shell).as_deref()) {
                AmbientShell::Login { program, args: got } => {
                    assert_eq!(program, PathBuf::from(shell));
                    assert_eq!(got, args, "{shell}");
                }
                other => panic!("{shell}: {other:?}"),
            }
        }
    }

    /// Fail closed: unset, empty, relative or non-POSIX `$SHELL` runs /bin/sh and says why.
    #[cfg(unix)]
    #[test]
    fn an_unusable_shell_falls_back_to_bin_sh_and_says_why() {
        for (shell, why) in [
            (None, "$SHELL is not set"),
            (os(""), "$SHELL is not set"),
            (os("zsh"), "$SHELL is not an absolute path"),
            (os("./sh"), "$SHELL is not an absolute path"),
            (os("/usr/bin/fish"), "$SHELL is fish, not a POSIX shell"),
            (os("/usr/bin/nu"), "$SHELL is nu, not a POSIX shell"),
        ] {
            let got = AmbientShell::resolve(shell.as_deref());
            assert_eq!(
                got,
                AmbientShell::Fallback {
                    reason: why.to_string()
                },
                "{shell:?}"
            );
            assert!(
                got.describe()
                    .contains("ambient commands run /bin/sh -c with your full environment"),
                "{}",
                got.describe()
            );
        }
    }
}
