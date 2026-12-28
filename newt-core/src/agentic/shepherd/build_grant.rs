//! Exact acceptance-command approval, separate from a member's ordinary caveats.
//! The host hands over canonical bytes; the member derives its own Build fence.

use std::future::Future;
use std::path::Path;

use content_addressable::{canonical, ContentAddressable, ContentError};
use serde::{Deserialize, Serialize};

use crate::{role_profile::RoleProfile, Caveats, Scope};
use newt_policy::caveats::permits_path;

/// A human-approved acceptance command in one step's workspace (#3409).
/// This first version grants no other builds, including `move_from` checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemberBuildGrant {
    workspace: String,
    command: String,
}

impl ContentAddressable for MemberBuildGrant {
    fn canonical_form(&self) -> Result<Vec<u8>, ContentError> {
        canonical::to_canonical_dagcbor(self)
    }
}

impl MemberBuildGrant {
    /// Mint only from the step's human-approved check and a build-capable role.
    /// `approved` must come from `ShepherdRunner::with_approved_checks`, never
    /// the model's current command or the role's prose.
    #[must_use]
    pub fn for_seat(
        workspace: &str,
        profile: &RoleProfile,
        review: bool,
        approved: Option<&str>,
    ) -> Option<Self> {
        let command = approved.filter(|command| !command.trim().is_empty())?;
        (!review && role_allows_build(profile)).then(|| Self {
            workspace: workspace.into(),
            command: command.into(),
        })
    }

    pub(crate) fn command(&self) -> &str {
        &self.command
    }

    /// Check against the member's resolved cwd before installing the grant.
    #[must_use]
    pub fn is_for_workspace(&self, workspace: &str) -> bool {
        self.workspace == workspace && !self.command.trim().is_empty()
    }

    /// The approved check needs both roots of this exact worktree.
    /// The catalog and dispatcher use the same prerequisite.
    pub(crate) fn covers_workspace(&self, caveats: &Caveats) -> bool {
        permits_path(&caveats.fs_read, &self.workspace)
            && permits_path(&caveats.fs_write, &self.workspace)
    }

    /// Bind approval to this future only. A spawned task does not inherit it.
    /// Resolve scratch here, in the member process, not in the shepherd.
    pub fn scope<F: Future>(&self, future: F) -> impl Future<Output = F::Output> + use<F> {
        let fence = crate::confined_exec::build_tool_caveats(Path::new(&self.workspace));
        self.scope_with_fence(fence, future)
    }

    pub(crate) fn scope_with_fence<F: Future>(
        &self,
        fence: Caveats,
        future: F,
    ) -> impl Future<Output = F::Output> + use<F> {
        TURN.scope(
            Some(Active {
                grant: self.clone(),
                fence,
            }),
            future,
        )
    }
}

/// The existing role caveats express the Build ceiling. No new capability
/// keyword or implicit grant is needed; an absent profile grants nothing.
#[must_use]
pub fn role_allows_build(profile: &RoleProfile) -> bool {
    profile
        .tools
        .as_ref()
        .is_none_or(|tools| tools.iter().any(|tool| tool == "run_command"))
        && profile.caveats.as_ref().is_some_and(|profile| {
            Caveats {
                net: Scope::none(),
                ..Caveats::top()
            }
            .leq(&profile.to_caveats())
        })
}

/// Shown with the commands, before the human's answer can approve them.
#[must_use]
pub fn approval_notice(
    profile: &RoleProfile,
    human: bool,
    has_checks: bool,
) -> Option<&'static str> {
    (human && has_checks && role_allows_build(profile)).then_some(
        "Coders may also run these approved acceptance commands to build and test in their own worktrees, confined the same way.",
    )
}

#[derive(Clone)]
struct Active {
    grant: MemberBuildGrant,
    fence: Caveats,
}

enum CallApproval {
    Approved(Active),
    CommandMismatch(MemberBuildGrant),
}

tokio::task_local! {
    static TURN: Option<Active>;
    static CALL: Option<CallApproval>;
}

pub(crate) fn scope_turn<F: Future>(
    grant: Option<&MemberBuildGrant>,
    future: F,
) -> impl Future<Output = F::Output> + use<F> {
    let active = grant.map(|grant| Active {
        grant: grant.clone(),
        fence: crate::confined_exec::build_tool_caveats(Path::new(&grant.workspace)),
    });
    TURN.scope(active, future)
}

/// Bind the original command, before routing can discard quotes, cwd or pipes.
/// `build_check_argv` does no normalization, so equality is byte-for-byte.
pub(crate) async fn scope_call<F: Future>(
    name: &str,
    args: &serde_json::Value,
    workspace: &str,
    caveats: &Caveats,
    future: F,
) -> F::Output {
    let grant = TURN.try_with(Clone::clone).ok().flatten().filter(|active| {
        name == "run_command"
            && active.grant.is_for_workspace(workspace)
            && args.get("cwd").is_none_or(|cwd| {
                cwd.as_str()
                    .is_some_and(|cwd| cwd == workspace || cwd == ".")
            })
            && active.grant.covers_workspace(caveats)
    });
    let grant = grant.map(|active| {
        if args.get("command").and_then(serde_json::Value::as_str) == Some(&active.grant.command) {
            CallApproval::Approved(active)
        } else {
            CallApproval::CommandMismatch(active.grant)
        }
    });
    CALL.scope(grant, future).await
}

pub(crate) fn active() -> bool {
    CALL.try_with(|grant| matches!(grant, Some(CallApproval::Approved(_))))
        .unwrap_or(false)
}

pub(crate) fn permits(root: &Path, request: &Caveats) -> bool {
    CALL.try_with(|call| match call {
        Some(CallApproval::Approved(active)) => {
            root == Path::new(&active.grant.workspace)
                && request.net == Scope::none()
                && request.leq(&active.fence)
        }
        _ => false,
    })
    .unwrap_or(false)
}

/// Called only after Build admission refuses. A mismatch carries guidance,
/// not a Build fence, and cannot be used by `permits`.
pub(crate) fn refusal(root: &Path, fallback: &str) -> String {
    CALL.try_with(|call| match call {
        Some(CallApproval::CommandMismatch(grant)) if root == Path::new(&grant.workspace) => {
            Some(format!("capability denied: Only the approved acceptance command may be built here. Run it exactly, as the whole command, with no cd, pipe or redirection: `{}`; no command ran", grant.command))
        }
        _ => None,
    })
    .ok()
    .flatten()
    .unwrap_or_else(|| fallback.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic::shepherd::Roles;

    #[test]
    fn member_build_requires_approval_and_role_authority() {
        let roles = Roles::bundled();
        assert!(
            MemberBuildGrant::for_seat("/step", &roles.coder, false, Some("cargo check")).is_some()
        );
        assert!(MemberBuildGrant::for_seat("/step", &roles.coder, false, None).is_none());
        assert!(MemberBuildGrant::for_seat("/step", &roles.coder, false, Some(" ")).is_none());
        for role in [&roles.coder, &roles.reviewer] {
            assert!(MemberBuildGrant::for_seat("/step", role, true, Some("cargo check")).is_none());
        }
        assert!(
            MemberBuildGrant::for_seat("/step", &roles.reviewer, false, Some("cargo check"))
                .is_none()
        );
        assert!(approval_notice(&roles.coder, true, true)
            .unwrap()
            .contains("in their own worktrees, confined the same way"));
        assert!(approval_notice(&roles.coder, false, true).is_none());
        assert!(approval_notice(&roles.coder, true, false).is_none());
        assert!(approval_notice(&roles.reviewer, true, true).is_none());
    }

    #[test]
    fn member_build_handoff_is_canonical_and_workspace_bound() {
        let roles = Roles::bundled();
        let grant =
            MemberBuildGrant::for_seat("/step", &roles.coder, false, Some("cargo check")).unwrap();
        let decoded =
            MemberBuildGrant::from_canonical_form(&grant.canonical_form().unwrap()).unwrap();
        assert_eq!(decoded, grant);
        assert!(decoded.is_for_workspace("/step"));
        assert!(!decoded.is_for_workspace("/other"));
        let other =
            MemberBuildGrant::for_seat("/step", &roles.coder, false, Some("cargo test")).unwrap();
        assert_ne!(grant.content_id().unwrap(), other.content_id().unwrap());
    }

    #[tokio::test]
    async fn member_build_near_miss_names_the_exact_command_without_granting_it() {
        let roles = Roles::bundled();
        let command = "cargo check -p newt-core --tests";
        let grant =
            MemberBuildGrant::for_seat("/step", &roles.coder, false, Some(command)).unwrap();
        let ordinary = Caveats {
            fs_read: Scope::only(["/step".into()]),
            fs_write: Scope::only(["/step".into()]),
            net: Scope::none(),
            ..Caveats::top()
        };
        let fallback =
            "capability denied: command requires explicit confined build authority; no command ran";
        for original in [
            "cd /step && cargo check -p newt-core --tests",
            "cargo check -p newt-core --tests 2>&1",
            "cargo check -p newt-core --tests | tail -40",
            "cd /step && cargo check -p newt-core --tests 2>&1 | tail -40",
        ] {
            let args = serde_json::json!({"command":original});
            grant
                .scope_with_fence(ordinary.clone(), async {
                    scope_call("run_command", &args, "/step", &ordinary, async {
                        assert!(!active());
                        assert!(!permits(Path::new("/step"), &ordinary));
                        let text = refusal(Path::new("/step"), fallback);
                        assert!(
                            text.contains("Only the approved acceptance command"),
                            "{text}"
                        );
                        assert!(
                            text.contains("as the whole command, with no cd, pipe or redirection"),
                            "{text}"
                        );
                        assert!(text.contains(&format!("`{command}`")), "{text}");
                        assert_eq!(refusal(Path::new("/other"), fallback), fallback);
                        assert_eq!(
                            tokio::spawn(async move { refusal(Path::new("/step"), fallback) })
                                .await
                                .unwrap(),
                            fallback
                        );
                    })
                    .await;
                })
                .await;
            scope_call("run_command", &args, "/step", &ordinary, async {
                assert_eq!(refusal(Path::new("/step"), fallback), fallback);
            })
            .await;
        }
        grant
            .scope_with_fence(ordinary.clone(), async {
                for (tool, workspace, args) in [
                    (
                        "run_command",
                        "/step",
                        serde_json::json!({"command":command}),
                    ),
                    (
                        "run_command",
                        "/other",
                        serde_json::json!({"command":"cargo test"}),
                    ),
                    (
                        "build_exec",
                        "/step",
                        serde_json::json!({"argv":["cargo","test"]}),
                    ),
                ] {
                    scope_call(tool, &args, workspace, &ordinary, async {
                        assert_eq!(refusal(Path::new("/step"), fallback), fallback);
                        assert_eq!(active(), tool == "run_command" && workspace == "/step");
                    })
                    .await;
                }
            })
            .await;
    }

    #[tokio::test]
    async fn member_build_matches_only_the_original_command_and_does_not_leak() {
        let roles = Roles::bundled();
        let grant =
            MemberBuildGrant::for_seat("/step", &roles.coder, false, Some("cargo check")).unwrap();
        let ordinary = Caveats {
            fs_read: Scope::only(["/step".into()]),
            fs_write: Scope::only(["/step".into()]),
            net: Scope::none(),
            ..Caveats::top()
        };
        let fence = Caveats {
            fs_read: Scope::only(["/step".into(), "/toolchain".into(), "/child-scratch".into()]),
            fs_write: Scope::only(["/step".into(), "/child-scratch".into()]),
            ..ordinary.clone()
        };
        grant
            .scope_with_fence(fence.clone(), async {
                for (tool, args, workspace, expected) in [
                    (
                        "run_command",
                        serde_json::json!({"command":"cargo check"}),
                        "/step",
                        true,
                    ),
                    (
                        "run_command",
                        serde_json::json!({"command":"cargo check", "cwd":"."}),
                        "/step",
                        true,
                    ),
                    (
                        "run_command",
                        serde_json::json!({"command":"cargo check", "cwd":"/other"}),
                        "/step",
                        false,
                    ),
                    (
                        "run_command",
                        serde_json::json!({"command":"cargo check", "cwd":null}),
                        "/step",
                        false,
                    ),
                    (
                        "run_command",
                        serde_json::json!({"command":"cargo check"}),
                        "/other",
                        false,
                    ),
                    (
                        "run_command",
                        serde_json::json!({"command":"cargo 'check'"}),
                        "/step",
                        false,
                    ),
                    (
                        "run_command",
                        serde_json::json!({"command":"cargo check && cargo test"}),
                        "/step",
                        false,
                    ),
                    (
                        "run_command",
                        serde_json::json!({"command":"cargo check | tail -40"}),
                        "/step",
                        false,
                    ),
                    (
                        "run_command",
                        serde_json::json!({"command":"cargo check "}),
                        "/step",
                        false,
                    ),
                    (
                        "build_exec",
                        serde_json::json!({"argv":["cargo", "check"]}),
                        "/step",
                        false,
                    ),
                    (
                        "write_file",
                        serde_json::json!({"move_from":"lib.rs"}),
                        "/step",
                        false,
                    ),
                ] {
                    scope_call(tool, &args, workspace, &ordinary, async {
                        assert_eq!(active(), expected, "{tool} {args} in {workspace}");
                        assert_eq!(permits(Path::new("/step"), &fence), expected);
                        assert!(!tokio::spawn(async { active() }).await.unwrap());
                    })
                    .await;
                    assert!(!active());
                }
                let readonly = Caveats {
                    fs_write: Scope::none(),
                    ..ordinary.clone()
                };
                scope_call(
                    "run_command",
                    &serde_json::json!({"command":"cargo check"}),
                    "/step",
                    &readonly,
                    async {
                        assert!(!active());
                    },
                )
                .await;
            })
            .await;
        assert!(!active());
        assert!(!permits_path(&ordinary.fs_read, "/toolchain"));
        assert!(!permits_path(&ordinary.fs_write, "/child-scratch"));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:56 EST | Date: 2026-12-27
