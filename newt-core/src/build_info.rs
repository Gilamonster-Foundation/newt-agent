//! Compile-time identity for the exact Newt build.
//!
//! Cargo supplies the package version; `build.rs` adds the checked-out Git
//! commit and marks builds made from a modified worktree as `dirty`.

/// SemVer package version from the workspace manifest.
pub const PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Twelve-character Git commit captured when `newt-core` was built.
pub const GIT_COMMIT: &str = env!("NEWT_BUILD_GIT_COMMIT");

/// Git commit plus a `-dirty` suffix when tracked or untracked changes existed.
///
/// The build script recomputes it when `HEAD`, the index or a tracked
/// top-level entry changes. A new untracked file at the top of the repository
/// is none of those, so it does not add the suffix until one of them changes.
pub const SOURCE_ID: &str = env!("NEWT_BUILD_SOURCE_ID");

/// User-visible build identity, for example `0.7.5 (251c70c1adb4)`.
pub const VERSION_WITH_COMMIT: &str = env!("NEWT_BUILD_VERSION");

/// Compiled-in default harness/brand name — the GitHub User
/// [`newt-agent`](https://github.com/newt-agent), overridden by `NEWT_BRAND_NAME`
/// for a downstream rebrand (e.g. `gilamonster-agent`).
pub const DEFAULT_BRAND_NAME: &str = "newt-agent";

/// The execution harness identity a live contribution is attributed under
/// (`NEWT_BRAND_NAME` env override, else [`DEFAULT_BRAND_NAME`]).
///
/// The single authoritative source for "which harness is this" — previously
/// duplicated as a private `brand_name()` in `newt-git` (the git-attribution
/// footer) independently of `newt-tui`'s UI-wordmark `brand_name()` (which
/// stays separate on purpose: a different default, `"newt"`, for a different
/// purpose, the splash/prompt wordmark).
#[must_use]
pub fn harness_name() -> String {
    host_or(std::env::var("NEWT_BRAND_NAME").ok(), DEFAULT_BRAND_NAME)
}

/// What the agent calls itself in prose: `NEWT_BRAND_NAME`, which a host that
/// embeds newt sets to its own, else "newt".
///
/// Use it wherever a sentence means "the agent". Keep the literal for the `newt`
/// command, file formats, protocol ids and newt's own setup screens. Unlike
/// [`harness_name`], which signs commits, this defaults to the short name.
#[must_use]
pub fn agent_name() -> String {
    host_or(std::env::var("NEWT_BRAND_NAME").ok(), "newt")
}

/// [`agent_name`] with a capital: for the start of a sentence, or as a title.
#[must_use]
pub fn agent_title() -> String {
    title(&agent_name())
}

fn host_or(host: Option<String>, default: &str) -> String {
    host.filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn title(name: &str) -> String {
    let mut rest = name.chars();
    rest.next()
        .map(|first| first.to_uppercase().chain(rest).collect())
        .unwrap_or_default()
}

/// Fill `{agent}` and `{Agent}` in text that isn't a format string, such as a
/// prompt or a help page.
#[must_use]
pub fn name_the_agent(text: &str) -> String {
    text.replace("{agent}", &agent_name())
        .replace("{Agent}", &agent_title())
}

/// The version shown beside [`harness_name`]: `NEWT_BRAND_VERSION`, which a host
/// that embeds newt sets to its own, else [`VERSION_WITH_COMMIT`].
#[must_use]
pub fn harness_version() -> String {
    host_or(
        std::env::var("NEWT_BRAND_VERSION").ok(),
        VERSION_WITH_COMMIT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // These use the function under the environment reads: a test that set
    // NEWT_BRAND_NAME would rename the agent in tests running beside it.
    #[test]
    fn a_host_names_the_agent_and_blank_or_unset_means_newt() {
        assert_eq!(host_or(Some("gila".into()), "newt"), "gila");
        assert_eq!(host_or(Some("  ".into()), DEFAULT_BRAND_NAME), "newt-agent");
        assert_eq!(host_or(None, VERSION_WITH_COMMIT), VERSION_WITH_COMMIT);
        assert_eq!(title("gila"), "Gila");
        assert_eq!(title("newt"), "Newt");
    }

    #[test]
    fn build_version_contains_package_and_source_identity() {
        assert!(VERSION_WITH_COMMIT.starts_with(PACKAGE_VERSION));
        assert!(VERSION_WITH_COMMIT.contains(GIT_COMMIT));
        assert!(SOURCE_ID.starts_with(GIT_COMMIT));
    }
}
