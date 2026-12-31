//! Inspect signed approvals and prune only individually confirmed stale entries.
use anyhow::{Context, Result};
use newt_core::ocap_store::{self, CapabilityClass, PolicyFile};
use newt_core::ocap_store_remove;
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};

pub(super) fn diagnose(config: Option<&newt_core::Config>, fix: bool) {
    println!("\nDurable grants:");
    if let Err(error) = inspect(config, fix) {
        println!("  FINDING: {error:#}");
    }
}

fn inspect(config: Option<&newt_core::Config>, fix: bool) -> Result<()> {
    // The store a session loads. A pinned `--config` does not move it (#3699).
    let config_path = newt_core::Config::user_config_path()
        .context("cannot resolve ~/.newt/ocap/approve.toml")?;
    let store = config_path.with_file_name("ocap").join("approve.toml");
    let text = match std::fs::read_to_string(&store) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let key = newt_identity::default_key_path()
        .ok()
        .and_then(|path| newt_identity::load_user_key(&path).ok());
    let (verified, warnings) =
        ocap_store::load_store(&config_path, key.map(|key| key.public().as_bytes()));
    for warning in warnings {
        println!("  FINDING: {warning}");
    }
    let file = PolicyFile::parse(&text).map_err(anyhow::Error::msg)?;
    let cwd = std::env::current_dir()?;
    if let Some(config) = config {
        match newt_tui::workspace_protection_for_diagnostics(config, &cwd) {
            Ok((mut policy, guard)) => {
                for (kind, target) in ocap_store::approved_grants(&verified) {
                    let candidate = newt_policy::widen_caveats(&policy, &[(kind, target.clone())]);
                    match guard
                        .validate_request(kind, &target)
                        .and_then(|()| guard.validate_caveats(&candidate))
                    {
                        Ok(()) => policy = candidate,
                        Err(error) => {
                            println!("  FINDING: {target:?}: workspace protection: {error:#}");
                        }
                    }
                }
            }
            Err(error) => println!("  FINDING: workspace protection: {error:#}"),
        }
    } else {
        println!("  workspace protection unavailable: configuration did not resolve");
    }
    let entries = file
        .fs
        .iter()
        .enumerate()
        .map(|(index, entry)| (CapabilityClass::Fs, index, entry.path.as_str()))
        .chain(
            file.exec
                .iter()
                .enumerate()
                .map(|(index, entry)| (CapabilityClass::Exec, index, entry.target.as_str())),
        );
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let unavailable = ocap_store_remove::removal_unavailable_reason();
    if fix {
        if let Some(reason) = unavailable {
            println!("  {reason}");
        }
    }
    let mut selected = Vec::new();
    let mut findings = 0;
    for (kind, index, target) in entries {
        let Some((reason, repairable)) = stale_target(kind, target) else {
            continue;
        };
        findings += 1;
        println!("  FINDING: {target:?}: {reason}");
        if fix && repairable && interactive && unavailable.is_none() && confirm(target) {
            selected.push((kind, index));
        }
    }
    if findings == 0 {
        println!("  no stale filesystem or executable targets");
    } else if fix && !interactive {
        println!("  --fix needs a terminal to choose — report only, nothing changed");
    }
    if !selected.is_empty() {
        let backup = prune(&config_path, &text, &selected)?;
        println!(
            "  pruned {} confirmed entries; backup: {backup:?}",
            selected.len()
        );
    }
    Ok(())
}

/// Basenames are symbolic command grants, not signed absolute names. Resolve
/// those with the same portable Brush PATH/PATHEXT lookup used by the shell.
fn stale_target(kind: CapabilityClass, target: &str) -> Option<(String, bool)> {
    let named = Path::new(target);
    if kind == CapabilityClass::Exec && !target.contains(['/', '\\']) && !named.has_root() {
        let paths = newt_core::exec_grants::dispatch_path().unwrap_or_default();
        return brush_core::pathsearch::resolve_command(std::env::split_paths(&paths), named)
            .is_none()
            .then(|| ("command does not exist on the dispatch PATH".into(), true));
    }
    match named.canonicalize() {
        Ok(resolved) if dunce::simplified(&resolved) != dunce::simplified(named) => Some((
            format!("target no longer resolves to its signed name (now {resolved:?})"),
            true,
        )),
        Ok(_) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Some(("target does not exist".into(), true))
        }
        Err(error) => Some((format!("cannot inspect target: {error}"), false)),
    }
}

fn confirm(target: &str) -> bool {
    let form = newt_core::interaction_form::confirm(
        format!("Prune stale durable grant {target:?}?"),
        "A dated backup is written first. Other entries keep their signatures; TOML comments remain in the backup.",
        "prune this entry", "keep this entry",
    );
    let window = newt_core::tty::Terminal::suspend_for_prompt(
        newt_core::tty::TerminalTaker::PlainCliConfirm,
    );
    newt_core::interaction_terminal::resolve_on_terminal(&window, &form)
        .is_some_and(|choice| choice.as_str() == newt_core::interaction_form::YES)
}

fn prune(config: &Path, expected: &str, selected: &[(CapabilityClass, usize)]) -> Result<PathBuf> {
    prune_with_backup_sync(
        config,
        expected,
        selected,
        newt_core::atomic_fs::sync_parent,
    )
}

fn prune_with_backup_sync(
    config: &Path,
    expected: &str,
    selected: &[(CapabilityClass, usize)],
    sync_backup: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    // The shared remover owns the lock, compare, backup and atomic write;
    // doctor only vetoes an entry that is no longer stale under that lock.
    ocap_store_remove::remove_approve_entries(
        config,
        expected,
        selected,
        |kind, target| {
            anyhow::ensure!(
                stale_target(kind, target).is_some_and(|(_, repairable)| repairable),
                "target is no longer stale; nothing pruned"
            );
            Ok(())
        },
        sync_backup,
        &ocap_store_remove::Wording::DOCTOR,
    )
}

#[cfg(test)]
#[path = "durable_grants_tests.rs"]
mod tests;
