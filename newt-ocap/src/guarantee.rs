//! The achieved-security capability report — the typed, per-guarantee posture
//! model (P8; adversarial targets #11 "reporting matches enforcement" and #12
//! "unsupported platforms cannot claim Linux-equivalent OCAP").
//!
//! The report answers, for the ACTIVE platform and session, seven independent
//! questions — fs / process / network confinement, env / credential isolation,
//! disclosure filtering, fail-closed execution — each with one of three honest
//! answers: Enforced (with evidence), Unverified (open deviation, named), or
//! Unsupported (the platform cannot provide it; permanently fail-closed here).
//!
//! Two laws, both fail-closed:
//!
//!   achieved = meet( platform ceiling , runtime verification )
//!
//! 1. **The ceiling never rounds up.** A `Verified` runtime verifier on a
//!    platform whose ceiling says "cannot provide" still reports Unsupported —
//!    an unsupported platform can never claim Linux-equivalent OCAP (#12).
//! 2. **Reporting is derived, never asserted.** Every entry comes from the same
//!    verifiers the capability gates use, so a posture surface rendering this
//!    report cannot drift from actual enforcement (#11). There is no
//!    constructor that takes a free-form claim.
//!
//! Knowledge lives in data (three Cs): each platform's ceiling is a pure const
//! table, and unknown platforms get the all-Unsupported ceiling — the default
//! arm is the MOST restrictive, never `_ => true` fail-open.

/// The seven independently-reported guarantees of the achieved-security report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Guarantee {
    /// Filesystem authority is object-bound beneath the workspace root.
    FsConfinement,
    /// Untrusted child processes run under kernel-backed confinement.
    ProcessConfinement,
    /// Untrusted code has no network egress without an explicit capability.
    NetworkConfinement,
    /// Untrusted children start from a cleared, minimal environment.
    EnvIsolation,
    /// Ambient credentials are unreachable from untrusted code.
    CredentialIsolation,
    /// Registered secret values are filtered from every model-ingress funnel.
    DisclosureFiltering,
    /// A missing required guarantee refuses the operation (no silent downgrade).
    FailClosedExecution,
}

impl Guarantee {
    /// Every guarantee, for exhaustive iteration (reports, banners, audits).
    pub const ALL: [Self; 7] = [
        Self::FsConfinement,
        Self::ProcessConfinement,
        Self::NetworkConfinement,
        Self::EnvIsolation,
        Self::CredentialIsolation,
        Self::DisclosureFiltering,
        Self::FailClosedExecution,
    ];

    /// Stable short label for banners and logs.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::FsConfinement => "fs-confinement",
            Self::ProcessConfinement => "process-confinement",
            Self::NetworkConfinement => "network-confinement",
            Self::EnvIsolation => "env-isolation",
            Self::CredentialIsolation => "credential-isolation",
            Self::DisclosureFiltering => "disclosure-filtering",
            Self::FailClosedExecution => "fail-closed-execution",
        }
    }
}

/// What the active platform + session actually achieve for one guarantee.
/// There is deliberately no "best effort" variant — a guarantee is enforced
/// with evidence, open with a named deviation, or unsupported. Nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Achieved {
    /// Actually enforced this session; `evidence` records how.
    Enforced { evidence: String },
    /// The platform could provide it, but the enforcement is unbuilt or
    /// unproven — the named open deviation in the register.
    Unverified {
        deviation: &'static str,
        reason: String,
    },
    /// The platform cannot provide it. Permanently fail-closed here; an
    /// operation requiring it must refuse (never silently degrade).
    Unsupported { reason: String },
}

impl Achieved {
    #[must_use]
    pub fn is_enforced(&self) -> bool {
        matches!(self, Self::Enforced { .. })
    }
}

/// A platform's *capability ceiling*: for each guarantee, either "the platform
/// can support it — let the runtime verifier decide" (`None`) or "the platform
/// cannot provide it" with the honest reason (`Some`). Pure data, one const
/// per platform; the meet with runtime evidence never exceeds this ceiling.
#[derive(Debug)]
pub struct PlatformCeiling {
    pub platform: &'static str,
    /// `(guarantee, None | Some(cannot-provide reason))`, one row per guarantee.
    table: [(Guarantee, Option<&'static str>); 7],
}

impl PlatformCeiling {
    /// `Some(reason)` when the platform cannot provide `g`; `None` when the
    /// runtime verifier decides. A guarantee missing from the table is treated
    /// as unsupported — absence of knowledge is not a grant.
    #[must_use]
    pub fn cannot_provide(&self, g: Guarantee) -> Option<&'static str> {
        for (row, reason) in &self.table {
            if *row == g {
                return *reason;
            }
        }
        Some("guarantee not present in this platform's ceiling table")
    }
}

/// Linux: the normative fully-supported OCAP platform. Every guarantee is
/// supportable; the runtime verifiers decide what is actually achieved.
pub const LINUX_CEILING: PlatformCeiling = PlatformCeiling {
    platform: "linux",
    table: [
        (Guarantee::FsConfinement, None),
        (Guarantee::ProcessConfinement, None),
        (Guarantee::NetworkConfinement, None),
        (Guarantee::EnvIsolation, None),
        (Guarantee::CredentialIsolation, None),
        (Guarantee::DisclosureFiltering, None),
        (Guarantee::FailClosedExecution, None),
    ],
};

/// macOS: explicitly NOT Linux-equivalent for this milestone. Object-bound fs
/// (`openat2`) does not exist; the Seatbelt-backed kernel floor is unbuilt and
/// unverified (no runner), so kernel-backed guarantees are unsupported — honest
/// and fail-closed, per the "Linux is normative" ADR. Process-independent
/// guarantees (disclosure filtering, fail-closed gating) remain supportable.
pub const MACOS_CEILING: PlatformCeiling = PlatformCeiling {
    platform: "macos",
    table: [
        (
            Guarantee::FsConfinement,
            Some("no openat2(RESOLVE_BENEATH); lexical fallback is not object-bound"),
        ),
        (
            Guarantee::ProcessConfinement,
            Some("Seatbelt floor unbuilt/unverified (no macOS runner); B1 unsupported here"),
        ),
        (
            Guarantee::NetworkConfinement,
            Some("no kernel-backed default-deny egress on this platform"),
        ),
        (Guarantee::EnvIsolation, None),
        (
            Guarantee::CredentialIsolation,
            Some("without fs/process confinement, ambient credentials are reachable"),
        ),
        (Guarantee::DisclosureFiltering, None),
        (Guarantee::FailClosedExecution, None),
    ],
};

/// Windows: same posture as macOS — kernel-backed guarantees unsupported
/// (no openat2/Landlock; AppContainer unbuilt), process-independent ones
/// supportable. Never claims Linux-equivalent OCAP.
pub const WINDOWS_CEILING: PlatformCeiling = PlatformCeiling {
    platform: "windows",
    table: [
        (
            Guarantee::FsConfinement,
            Some("no openat2(RESOLVE_BENEATH); lexical fallback is not object-bound"),
        ),
        (
            Guarantee::ProcessConfinement,
            Some("AppContainer floor unbuilt; B1 unsupported here"),
        ),
        (
            Guarantee::NetworkConfinement,
            Some("no kernel-backed default-deny egress on this platform"),
        ),
        (Guarantee::EnvIsolation, None),
        (
            Guarantee::CredentialIsolation,
            Some("without fs/process confinement, ambient credentials are reachable"),
        ),
        (Guarantee::DisclosureFiltering, None),
        (Guarantee::FailClosedExecution, None),
    ],
};

/// Any platform we have no ceiling for: everything unsupported. The default
/// arm of the platform axis is the most restrictive — the exact opposite of a
/// `_ => true` fail-open.
pub const UNKNOWN_CEILING: PlatformCeiling = PlatformCeiling {
    platform: "unknown",
    table: [
        (Guarantee::FsConfinement, Some("unrecognized platform")),
        (Guarantee::ProcessConfinement, Some("unrecognized platform")),
        (Guarantee::NetworkConfinement, Some("unrecognized platform")),
        (Guarantee::EnvIsolation, Some("unrecognized platform")),
        (
            Guarantee::CredentialIsolation,
            Some("unrecognized platform"),
        ),
        (
            Guarantee::DisclosureFiltering,
            Some("unrecognized platform"),
        ),
        (
            Guarantee::FailClosedExecution,
            Some("unrecognized platform"),
        ),
    ],
};

/// The ceiling for the platform this binary was built for.
#[must_use]
pub fn current_platform_ceiling() -> &'static PlatformCeiling {
    #[cfg(target_os = "linux")]
    {
        &LINUX_CEILING
    }
    #[cfg(target_os = "macos")]
    {
        &MACOS_CEILING
    }
    #[cfg(windows)]
    {
        &WINDOWS_CEILING
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        &UNKNOWN_CEILING
    }
}
