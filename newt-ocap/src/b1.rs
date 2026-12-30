//! The b1-os-isolation floor as backend-neutral security properties.

/// The **b1-os-isolation** floor expressed as backend-neutral security
/// PROPERTIES — the invariants that must hold for an attacker-controlled child,
/// NOT the mechanisms that happen to establish them. A property may be proven on
/// Linux by Landlock / seccomp / cgroup v2 / a mediated broker, on macOS by
/// Seatbelt + a broker + a process-lifetime mechanism, on Windows by
/// AppContainer/LPAC + a Job Object + a broker. Two rules follow, and they are
/// the whole reason this is a property set rather than a mechanism list:
///
/// 1. A missing *optional* mechanism is **not** a failure if another mechanism
///    proves the same property. Unprivileged user/net namespaces are disabled by
///    host policy on hardened Linux (`apparmor_restrict_unprivileged_userns`,
///    Ubuntu ≥ 23.10), so [`DirectNetworkEgressDenied`] is proven there by a
///    seccomp `socket()`-family deny instead — a *complete* proof, not a
///    degraded one. uid-ns/netns are mechanisms, never theorem clauses.
/// 2. A mechanism merely being *available* is **not** proof the property holds
///    on the live path. Proof is per-session runtime evidence that the actual
///    attacker-exec route (`run_command` → agent-bridle shell) inherited the
///    enforcement — never a host-capability probe.
///
/// [`DirectNetworkEgressDenied`]: B1Property::DirectNetworkEgressDenied
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum B1Property {
    /// Object-bounded filesystem authority — no read/write outside the fence.
    FilesystemConfinement,
    /// No DIRECT network egress: the child cannot itself open an off-box socket
    /// (TCP, UDP, DNS, raw, or packet).
    DirectNetworkEgressDenied,
    /// Any reachability is only through an explicit broker capability (a
    /// pre-opened handle), never ambient socket-creation authority.
    MediatedEgressOnly,
    /// The child starts from an empty environment plus only explicit grants.
    EnvironmentIsolation,
    /// No unintended inherited descriptor/handle (fd ≥ 3) crosses into the child.
    InheritedHandleIsolation,
    /// A hostile descendant cannot survive cancellation/timeout — the whole
    /// process subtree is owned and reaped.
    ProcessTreeContainment,
    /// No ambient credential (token, agent socket, key material) is reachable.
    CredentialIsolation,
    /// Tool-derived text is value-filtered before it can reach the model.
    DisclosureFiltering,
    /// Execution is REFUSED when a required property cannot be established — the
    /// floor never silently degrades.
    FailClosedEnforcement,
}

impl B1Property {
    /// Every property the b1 floor requires, in credential-safety order (the
    /// legs that keep a seeded token from leaving the box come first).
    pub const REQUIRED: [Self; 9] = [
        Self::FilesystemConfinement,
        Self::DirectNetworkEgressDenied,
        Self::MediatedEgressOnly,
        Self::CredentialIsolation,
        Self::EnvironmentIsolation,
        Self::InheritedHandleIsolation,
        Self::ProcessTreeContainment,
        Self::DisclosureFiltering,
        Self::FailClosedEnforcement,
    ];

    /// A stable slug for the property (used in verifier reasons + the register).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::FilesystemConfinement => "filesystem-confinement",
            Self::DirectNetworkEgressDenied => "direct-network-egress-denied",
            Self::MediatedEgressOnly => "mediated-egress-only",
            Self::EnvironmentIsolation => "environment-isolation",
            Self::InheritedHandleIsolation => "inherited-handle-isolation",
            Self::ProcessTreeContainment => "process-tree-containment",
            Self::CredentialIsolation => "credential-isolation",
            Self::DisclosureFiltering => "disclosure-filtering",
            Self::FailClosedEnforcement => "fail-closed-enforcement",
        }
    }
}
