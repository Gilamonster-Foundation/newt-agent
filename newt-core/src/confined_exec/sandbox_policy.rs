//! The sandbox policy the executor installs. The confined shell's policy and the sandbox roots
//! are built from it too, so it is a child module of its own, and a cfg can gate the executor
//! without it (#3160). Moved from `confined_exec/executor.rs` unchanged.

#[cfg(target_os = "macos")]
use std::path::Path;

#[cfg(target_os = "macos")]
use super::selected_developer_directory;

/// Policy for a confined shell, direct program or stdio MCP server.
/// Bridle applies it when the effective network grant is empty. Linux
/// also denies new local sockets. This does not attest inherited handles.
#[must_use]
pub fn child_network_policy() -> agent_bridle::ChildNetworkPolicy {
    if cfg!(target_os = "linux") {
        agent_bridle::ChildNetworkPolicy::DenyDirectAndLocal
    } else {
        agent_bridle::ChildNetworkPolicy::DenyDirect
    }
}

/// System runtime reads shared by shell execution, build execution, and frame
/// admission. macOS's /usr/bin/git is an xcrun shim; its selected developer
/// directory can live outside Bridle's default /Library runtime roots.
pub(crate) fn runtime_sandbox_policy() -> agent_bridle::SandboxPolicy {
    let policy = agent_bridle::SandboxPolicy {
        child_network: child_network_policy(),
        ..agent_bridle::SandboxPolicy::default()
    };
    #[cfg(target_os = "macos")]
    {
        let mut policy = policy;
        // A runtime read grant on the entire device tree also covers unrelated
        // terminal pairs. Keep the worker's own descriptors for Brush and Git hook input.
        // Allow individual devices for loading tools and generating randomness.
        policy.base_read_paths.base.retain(|path| path != "/dev");
        policy.base_read_paths.extra.extend(
            [
                "/dev/null",
                "/dev/zero",
                "/dev/urandom",
                "/dev/fd",
                "/dev/random",
            ]
            .map(str::to_owned),
        );
        if let Some(developer) = selected_developer_directory() {
            policy.base_read_paths.extra.push(developer.to_owned());
            // Xcode's launchers load libraries beside Contents/Developer.
            // Reading the selected tools without these sibling frameworks
            // admits the executable but leaves dyld unable to start it.
            if let Some(contents) = Path::new(developer).parent() {
                for name in ["Frameworks", "SharedFrameworks"] {
                    let frameworks = contents.join(name);
                    if frameworks.is_dir() {
                        policy
                            .base_read_paths
                            .extra
                            .push(frameworks.to_string_lossy().into_owned());
                    }
                }
            }
        }
        policy
    }
    #[cfg(not(target_os = "macos"))]
    policy
}

/// The build-only network, scratch, PTY and PID isolation (including private
/// procfs), shared by argv and shell execution.
/// A real network grant and every non-Linux backend retain existing behavior.
pub(crate) fn build_sandbox_policy(network: &crate::Scope<String>) -> agent_bridle::SandboxPolicy {
    let mut policy = runtime_sandbox_policy();
    if cfg!(target_os = "linux") && *network == crate::Scope::none() {
        policy.child_network = agent_bridle::ChildNetworkPolicy::PrivateBuildNoLocal;
    }
    policy
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::confined_exec::{ExecOrigin, ExecRequest, NetGrant};
    use crate::{Caveats, Scope};
    use agent_bridle::ChildNetworkPolicy::{DenyDirectAndLocal, PrivateBuildNoLocal};

    /// Pure prepared-request policy: no toolchain discovery or real resources.
    /// The real build-network probes ground the builder and both spawn routes.
    #[test]
    fn private_build_is_exclusive_to_deny_all_builds() {
        for network in [
            Scope::none(),
            Scope::only(["example.test".into()]),
            Scope::All,
        ] {
            let net = newt_policy::caveats::spawn_net_scope(&network);
            let mut request = ExecRequest::new(
                ExecOrigin::AgentInfluenced,
                "cargo",
                ["test"],
                "/workspace",
                Caveats {
                    net,
                    ..Caveats::top()
                },
            )
            .net_grant(NetGrant::DenyAll);
            assert_eq!(
                request.sandbox_policy().child_network,
                DenyDirectAndLocal,
                "ordinary shell/git requests"
            );
            request.private_build_isolation = true;
            assert_eq!(
                request.sandbox_policy().child_network,
                if network == Scope::All {
                    DenyDirectAndLocal
                } else {
                    PrivateBuildNoLocal
                }
            );
            assert_eq!(
                request.sandbox_policy(),
                build_sandbox_policy(&request.caveats.net),
                "argv and Brush select the same private build policy"
            );
            let request = request.net_grant(NetGrant::Unrestricted);
            assert_eq!(request.sandbox_policy().child_network, DenyDirectAndLocal);
        }
        assert_eq!(runtime_sandbox_policy().child_network, DenyDirectAndLocal);
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
