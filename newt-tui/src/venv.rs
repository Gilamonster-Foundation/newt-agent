//! `/venv`: the operator selects a Python virtualenv for this session.
//!
//! `--venv` only works at launch, and the need for a venv is usually found
//! mid-session, when the model's `.venv/bin/python` is refused. `/venv use`
//! grants the venv's executables for the rest of the session and runs commands
//! in it (`VIRTUAL_ENV`, `PATH`); `/venv off` takes both back. The grant is
//! the operator's own typed choice, which is why it may name an interpreter
//! that a prompted `[s]ession allow` may not (see
//! `PermissionPromptState::set_operator_venv_grants`).

use std::path::{Path, PathBuf};

/// What the operator typed after `/venv`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum VenvCommand {
    /// `/venv`: the active venv and the ones in the workspace.
    Status,
    /// `/venv use <path>`: grant and activate that venv for this session.
    Use(String),
    /// `/venv off`: revoke the `/venv use` grant.
    Off,
}

pub(crate) const USAGE: &str = "usage: /venv · /venv use <path> · /venv off";

/// Parse the words after `/venv`.
pub(crate) fn parse(tail: &str) -> Result<VenvCommand, &'static str> {
    let mut words = tail.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (None, _, _) => Ok(VenvCommand::Status),
        (Some("off"), None, _) => Ok(VenvCommand::Off),
        (Some("use"), Some(path), None) => Ok(VenvCommand::Use(path.to_string())),
        _ => Err(USAGE),
    }
}

/// The virtualenvs directly under `workspace`: child directories holding a
/// `pyvenv.cfg`, sorted. `children` and `is_file` are the filesystem, given so
/// the rule is testable without one.
pub(crate) fn detect(
    workspace: &Path,
    children: impl Fn(&Path) -> Vec<PathBuf>,
    is_file: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = children(workspace)
        .into_iter()
        .filter(|dir| is_file(&dir.join("pyvenv.cfg")))
        .collect();
    found.sort();
    found
}

/// Resolve `/venv use <path>` against the workspace, lexically normalized so the
/// grant is spelled the way a command typed in the workspace reaches it, and
/// require a virtualenv there.
pub(crate) fn resolve(
    workspace: &Path,
    arg: &str,
    is_file: impl Fn(&Path) -> bool,
) -> Result<PathBuf, String> {
    let path: PathBuf = workspace.join(arg).components().collect();
    if is_file(&path.join("pyvenv.cfg")) {
        Ok(path)
    } else {
        Err(format!(
            "{} is not a virtualenv (it has no pyvenv.cfg)",
            path.display()
        ))
    }
}

/// The `/venv` status lines: what is active, then what can be selected.
pub(crate) fn status_lines(
    active: Option<&str>,
    selected: bool,
    workspace: &Path,
    found: &[PathBuf],
) -> Vec<String> {
    let mut lines = vec![match (active, selected) {
        (Some(venv), true) => {
            format!("venv: {venv} (selected with /venv use; /venv off to revoke)")
        }
        (Some(venv), false) => format!("venv: {venv} (from launch: --venv or $VIRTUAL_ENV)"),
        (None, _) => "venv: none active".to_string(),
    }];
    if found.is_empty() {
        lines.push(format!(
            "no virtualenv in {} (a directory holding pyvenv.cfg)",
            workspace.display()
        ));
    }
    for venv in found {
        let shown = venv.strip_prefix(workspace).unwrap_or(venv);
        lines.push(format!(
            "  found {}: /venv use {}",
            shown.display(),
            shown.display()
        ));
    }
    lines
}

/// Production filesystem for [`detect`]: the directories directly in `dir`.
pub(crate) fn child_dirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reads_status_use_and_off_and_refuses_anything_else() {
        assert_eq!(parse(""), Ok(VenvCommand::Status));
        assert_eq!(parse("  "), Ok(VenvCommand::Status));
        assert_eq!(parse("use .venv"), Ok(VenvCommand::Use(".venv".into())));
        assert_eq!(parse("off"), Ok(VenvCommand::Off));
        for bad in ["use", "use a b", "off now", "create", "on"] {
            assert_eq!(parse(bad), Err(USAGE), "{bad}");
        }
    }

    fn venvs(path: &Path) -> bool {
        [
            "/ws/.venv/pyvenv.cfg",
            "/ws/py311/pyvenv.cfg",
            "/elsewhere/env/pyvenv.cfg",
        ]
        .iter()
        .any(|p| path == Path::new(p))
    }

    #[test]
    fn detect_finds_only_children_holding_pyvenv_cfg() {
        let children = |_: &Path| {
            ["/ws/src", "/ws/py311", "/ws/.venv"]
                .map(PathBuf::from)
                .to_vec()
        };
        assert_eq!(
            detect(Path::new("/ws"), children, venvs),
            [PathBuf::from("/ws/.venv"), PathBuf::from("/ws/py311")]
        );
    }

    /// The grant is spelled as a workspace command reaches it: `./.venv/` and
    /// `.venv` name one venv. An absolute venv outside the workspace is the
    /// operator's to name; a directory without `pyvenv.cfg` is refused.
    #[test]
    fn resolve_normalizes_and_requires_a_virtualenv() {
        let ws = Path::new("/ws");
        for arg in [".venv", "./.venv/", "/ws/.venv"] {
            assert_eq!(
                resolve(ws, arg, venvs),
                Ok(PathBuf::from("/ws/.venv")),
                "{arg}"
            );
        }
        assert_eq!(
            resolve(ws, "/elsewhere/env", venvs),
            Ok(PathBuf::from("/elsewhere/env"))
        );
        let refused = resolve(ws, "src", venvs).unwrap_err();
        assert!(refused.contains("no pyvenv.cfg"), "{refused}");
    }

    #[test]
    fn status_names_the_active_venv_its_origin_and_how_to_select_one() {
        let ws = Path::new("/ws");
        let found = [PathBuf::from("/ws/.venv")];
        let selected = status_lines(Some("/ws/.venv"), true, ws, &found);
        assert!(selected[0].contains("/venv off"), "{selected:?}");
        assert_eq!(selected[1], "  found .venv: /venv use .venv");
        let launch = status_lines(Some("/v"), false, ws, &[]);
        assert!(launch[0].contains("from launch"), "{launch:?}");
        assert!(launch[1].contains("no virtualenv"), "{launch:?}");
        assert_eq!(
            status_lines(None, false, ws, &found)[0],
            "venv: none active"
        );
    }
}
