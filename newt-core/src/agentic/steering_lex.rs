//! `drain_steering_into` + `lexical_normalize` — the steering-drain helper and
//! the path-only lexical normalizer, extracted from `agentic/mod.rs`.

use super::*;

/// Drain operator steering into `messages` as genuine user turns (#952/#1669).
///
/// Called at the top of every tool round, after the cancel checkpoint and
/// before the round's model call, so a correction typed mid-turn is in context
/// for the agent's next reasoning cycle rather than waiting for the round cap.
///
/// The messages are the operator's own words in submission order — not a
/// harness nudge and not system metadata — because that is what they are. They
/// deliberately use the SAME `{"role": "user"}` shape the round-start nudges
/// already push a few lines above each call site, so nothing downstream needs
/// to learn a new message kind.
///
/// Returns how many were delivered, for the caller's trace/telemetry. A no-op
/// returning 0 when no inbox is lent, which is every headless caller.
pub(super) fn drain_steering_into(
    steering: Option<&dyn SteeringInbox>,
    messages: &mut Vec<serde_json::Value>,
    color: bool,
) -> usize {
    let Some(inbox) = steering else {
        return 0;
    };
    let pending = inbox.drain_for_round();
    for text in &pending {
        messages.push(serde_json::json!({ "role": "user", "content": text }));
    }
    if !pending.is_empty() {
        print_debug(
            &format!("delivered {} operator steering message(s)", pending.len()),
            color,
        );
    }
    pending.len()
}

/// Lexically normalize a path — collapse `.`, resolve `..`, drop empty components —
/// **without** touching the filesystem, so a ledger key built from a raw
/// model-supplied path matches the gate's `read_dir`-normalized path. Purely
/// lexical: it deliberately does not resolve symlinks (the gate never follows them
/// and revert is workspace-boundary-guarded), so it cannot itself escape the tree.
pub(super) fn lexical_normalize(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                // Only pop a real path segment; never climb above a root/prefix.
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else {
                    out.push("..");
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}
