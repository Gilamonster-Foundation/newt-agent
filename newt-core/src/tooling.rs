//! **Lifecycle phases** — a repo's build/dev commands as configurable DATA, not
//! hard-coded `match` arms (#880).
//!
//! A fixed, extensible vocabulary of phase names ([`Phase`]) — `setup`, `format`,
//! `lint`, `test`, `check`, `clean` — each mapped to a single command. The
//! mapping is resolved:
//!
//! 1. the repo's **`[lifecycle]`** table in `.newt/config.toml` (project-local,
//!    tracked — the repo declares its own `just clean` / `just test` / …),
//!    published once via [`set_lifecycle_override`];
//! 2. else the matching **tooling packs** — per-ecosystem defaults as data
//!    (built-in + `~/.newt/tooling/*.toml` drop-ins), the sibling of the
//!    language-pack model. A polyglot repo matches SEVERAL; an unknown one NONE.
//!
//! The crew consumes `format` (its normalize-before-commit step) today; the other
//! phases are declared-and-available for `newt lifecycle <phase>` and future
//! wiring. Adding/removing a phase name is a small, deliberate code change — the
//! set is intentionally hard-coded (a stable vocabulary), while the *commands*
//! are data.

use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// The fixed lifecycle-phase vocabulary. Extend deliberately in a future build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Resolve deps / prepare a fresh checkout (e.g. `just install`).
    Setup,
    /// Auto-format the tree (e.g. `cargo fmt`). The crew's normalize step.
    Format,
    /// Static analysis (e.g. `cargo clippy`).
    Lint,
    /// Run the tests (e.g. `cargo test`).
    Test,
    /// The gate a change must pass (e.g. `just check`). The crew's verify.
    Check,
    /// Remove build / scratch artifacts (e.g. `just clean`).
    Clean,
}

impl Phase {
    /// Every phase, in lifecycle order.
    pub const ALL: [Self; 6] = [
        Self::Setup,
        Self::Format,
        Self::Lint,
        Self::Test,
        Self::Check,
        Self::Clean,
    ];

    /// Whether a PASSING run of this phase is evidence of progress after an edit:
    /// the two gates, `test` and `check`. `format`, `lint`, `clean` and `setup`
    /// pass trivially or say nothing about behaviour, so a model looping on them
    /// must not reset the no-progress brake. Part of the fixed vocabulary, so it
    /// lives here beside the phase names rather than as per-run configuration.
    #[must_use]
    pub fn is_gate(self) -> bool {
        matches!(self, Self::Test | Self::Check)
    }

    /// The stable string key (the TOML field name).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Setup => "setup",
            Self::Format => "format",
            Self::Lint => "lint",
            Self::Test => "test",
            Self::Check => "check",
            Self::Clean => "clean",
        }
    }

    /// Parse a phase key — the inverse of [`as_str`](Self::as_str). Unknown → `None`.
    /// (Named `from_key`, not `from_str`, to avoid the `FromStr` trait's error
    /// contract and the `should_implement_trait` clippy lint.)
    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == key)
    }
}

/// A per-phase command map — used both as a pack's default commands (`[phases]`)
/// and as the repo's `[lifecycle]` override. Every field optional (an unset phase
/// falls through to the next source).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhaseCommands {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean: Option<String>,
}

impl PhaseCommands {
    /// The command for `phase`, if set.
    #[must_use]
    pub fn get(&self, phase: Phase) -> Option<&str> {
        match phase {
            Phase::Setup => self.setup.as_deref(),
            Phase::Format => self.format.as_deref(),
            Phase::Lint => self.lint.as_deref(),
            Phase::Test => self.test.as_deref(),
            Phase::Check => self.check.as_deref(),
            Phase::Clean => self.clean.as_deref(),
        }
    }
}

/// A toolchain's lifecycle commands, as data. Selected for a repo when ANY of its
/// `detect` marker files exists at the repo root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolingPack {
    /// Pack name — the merge / drop-in key (`rust`, `python`, …). A drop-in with
    /// an existing name overrides the built-in; a new name adds a toolchain.
    pub name: String,
    /// Marker files whose presence at the repo root selects this toolchain.
    /// By default ANY match selects it; with `require_all` **every** marker must
    /// exist (e.g. PyO3 = `Cargo.toml` AND `pyproject.toml`).
    #[serde(default)]
    pub detect: Vec<String>,
    /// Require ALL `detect` markers (a compound toolchain like Rust+PyO3), and
    /// SUPERSEDE the component packs it subsumes (so a PyO3 repo uses the `pyo3`
    /// pack, not `rust` + `python` on top of it).
    #[serde(default)]
    pub require_all: bool,
    /// The toolchain's default command per lifecycle phase (`[phases]`).
    #[serde(default)]
    pub phases: PhaseCommands,
    /// Programs a build of this kind of repository runs that no phase command
    /// names (#3371): `npm` runs `node`. Read by [`needed_programs`] to tell
    /// the operator which toolchains the build lane must be able to launch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub programs: Vec<String>,
}

impl ToolingPack {
    /// Does this pack's detection match `repo_dir`, given `exists` as the
    /// marker-file existence check? Injectable so nested-directory scanning
    /// (#1972) can reuse the SAME detection rule — `require_all` / any-of —
    /// without a real fs, keeping that path in the fully-mocked unit tier.
    #[must_use]
    fn matches_with(&self, repo_dir: &Path, exists: &impl Fn(&Path) -> bool) -> bool {
        if self.detect.is_empty() {
            return false;
        }
        let hit = |m: &String| exists(&repo_dir.join(m));
        if self.require_all {
            self.detect.iter().all(hit)
        } else {
            self.detect.iter().any(hit)
        }
    }

    /// Every program this pack's builds launch: the first word of each
    /// command in each phase, then [`ToolingPack::programs`].
    fn launched(&self) -> Vec<String> {
        Phase::ALL
            .iter()
            .filter_map(|phase| self.phases.get(*phase))
            .flat_map(|command| command.split(['&', ';', '|']))
            .filter_map(|segment| segment.split_whitespace().next())
            .map(str::to_string)
            .chain(self.programs.iter().cloned())
            .collect()
    }
}

/// The programs a build of `repo_dir` launches, in first-seen order: what the
/// matching packs' commands start with, plus what the packs declare (#3371).
/// Pure: `exists` is the marker-file check.
#[must_use]
pub fn needed_programs_from_packs(
    repo_dir: &Path,
    packs: &[ToolingPack],
    exists: &impl Fn(&Path) -> bool,
) -> Vec<String> {
    let mut programs: Vec<String> = Vec::new();
    // After supersession, so a Rust repo with a `pyproject.toml` is not told
    // it needs `pytest`.
    for program in matching_packs_with(repo_dir, packs, exists)
        .into_iter()
        .flat_map(ToolingPack::launched)
    {
        if !programs.contains(&program) {
            programs.push(program);
        }
    }
    programs
}

/// [`needed_programs_from_packs`] over the merged packs and the real
/// filesystem.
#[must_use]
pub fn needed_programs(repo_dir: &Path) -> Vec<String> {
    needed_programs_from_packs(repo_dir, &merged_packs(), &|path| path.exists())
}

/// The built-in tooling packs — worked examples a contributor copies into a
/// `~/.newt/tooling/<name>.toml` drop-in. Override any by name; add new ones.
#[must_use]
pub fn builtin_tooling_packs() -> Vec<ToolingPack> {
    let pack = |name: &str, marker: &str, phases: PhaseCommands| ToolingPack {
        name: name.into(),
        detect: vec![marker.into()],
        require_all: false,
        phases,
        programs: Vec::new(),
    };
    let some = |s: &str| Some(s.to_string());
    vec![
        // Rust + PyO3 (maturin) — a compound toolchain: BOTH Cargo.toml AND
        // pyproject.toml. `require_all` supersedes the plain `rust` + `python`
        // packs so a PyO3 repo gets one coherent lifecycle, not three stacked.
        //
        // Rust-only on purpose. `maturin`, `ruff` and `pytest` need a venv
        // the confined sandbox does not carry, so every phase that named them
        // failed there, and `test` (`maturin develop && pytest -x`) never ran
        // `cargo test` at all: a live ornith-35b refactor of newt-agent could
        // not verify a single Rust change. A repo's own `[lifecycle]` would
        // override this, but it is control-plane config and is stripped from
        // an untrusted checkout, so this pack is what sessions actually get.
        // The Python side stays an operator step (`maturin develop && pytest`).
        ToolingPack {
            name: "pyo3".into(),
            detect: vec!["Cargo.toml".into(), "pyproject.toml".into()],
            require_all: true,
            phases: PhaseCommands {
                setup: some("cargo fetch"),
                format: some("cargo fmt"),
                lint: some("cargo clippy --all-targets -- -D warnings"),
                test: some("cargo test"),
                check: some(
                    "cargo fmt -- --check && cargo clippy --all-targets -- -D warnings \
                     && cargo test",
                ),
                clean: some("cargo clean"),
            },
            programs: Vec::new(),
        },
        pack(
            "rust",
            "Cargo.toml",
            PhaseCommands {
                setup: some("cargo fetch"),
                format: some("cargo fmt"),
                lint: some("cargo clippy --all-targets -- -D warnings"),
                test: some("cargo test"),
                check: some("cargo fmt -- --check && cargo test"),
                clean: some("cargo clean"),
            },
        ),
        pack(
            "python",
            "pyproject.toml",
            PhaseCommands {
                format: some("ruff format ."),
                lint: some("ruff check ."),
                test: some("pytest -x"),
                check: some("pytest -x"),
                ..PhaseCommands::default()
            },
        ),
        pack(
            "go",
            "go.mod",
            PhaseCommands {
                format: some("gofmt -w ."),
                lint: some("go vet ./..."),
                test: some("go test ./..."),
                check: some("go test ./..."),
                clean: some("go clean"),
                ..PhaseCommands::default()
            },
        ),
        // Node declares no phase commands on purpose: a `package.json` beside
        // a `Cargo.toml` must not add `npm test` to a Rust repo's verify. It
        // only names what such a repo's build launches (#3371).
        ToolingPack {
            programs: vec!["node".into(), "npm".into()],
            ..pack("node", "package.json", PhaseCommands::default())
        },
    ]
}

/// Load tooling packs from a drop-in dir (`<dir>/*.toml`, one per file). Malformed
/// files are skipped with a warning; a missing dir → `[]`. (The tolerant drop-in
/// contract shared with the language-pack / `[backends]` dirs.)
#[must_use]
pub fn load_tooling_packs_from_dir(dir: &Path) -> Vec<ToolingPack> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        match std::fs::read_to_string(&path).map(|s| toml::from_str::<ToolingPack>(&s)) {
            Ok(Ok(pack)) => out.push(pack),
            Ok(Err(e)) => {
                tracing::warn!(path = %path.display(), error = %e, "skipping malformed tooling pack");
            }
            Err(_) => {}
        }
    }
    out
}

/// Merge pack layers **by name** — later layers win (built-ins < drop-in dir).
#[must_use]
pub fn merge_tooling_packs(layers: Vec<Vec<ToolingPack>>) -> Vec<ToolingPack> {
    let mut order: Vec<String> = Vec::new();
    let mut by_name: std::collections::HashMap<String, ToolingPack> =
        std::collections::HashMap::new();
    for layer in layers {
        for pack in layer {
            if !by_name.contains_key(&pack.name) {
                order.push(pack.name.clone());
            }
            by_name.insert(pack.name.clone(), pack);
        }
    }
    order
        .into_iter()
        .filter_map(|n| by_name.remove(&n))
        .collect()
}

/// Every `phase` command from the packs whose `detect` markers exist in
/// `repo_dir`, in pack order. **None** matching → empty; **several** → each
/// matching toolchain's command (a polyglot repo). Pure.
#[must_use]
pub fn phase_commands_from_packs(
    repo_dir: &Path,
    phase: Phase,
    packs: &[ToolingPack],
) -> Vec<String> {
    matching_packs(repo_dir, packs)
        .into_iter()
        .filter_map(|p| p.phases.get(phase).map(str::to_string))
        .collect()
}

/// The packs that select `repo_dir`, after **supersession**: a matching
/// `require_all` pack drops the matching packs whose `detect` markers are a
/// strict subset of its own — so a Rust+PyO3 repo runs the `pyo3` pack, not
/// `rust` + `python` stacked underneath it.
fn matching_packs<'a>(repo_dir: &Path, packs: &'a [ToolingPack]) -> Vec<&'a ToolingPack> {
    matching_packs_with(repo_dir, packs, &|path| path.exists())
}

/// [`matching_packs`] with the marker-file check injected.
fn matching_packs_with<'a>(
    repo_dir: &Path,
    packs: &'a [ToolingPack],
    exists: &impl Fn(&Path) -> bool,
) -> Vec<&'a ToolingPack> {
    let matched: Vec<&ToolingPack> = packs
        .iter()
        .filter(|p| p.matches_with(repo_dir, exists))
        .collect();
    let supersets: Vec<&[String]> = matched
        .iter()
        .filter(|p| p.require_all)
        .map(|p| p.detect.as_slice())
        .collect();
    matched
        .iter()
        .filter(|p| {
            !supersets
                .iter()
                .any(|sup| sup.len() > p.detect.len() && p.detect.iter().all(|m| sup.contains(m)))
        })
        .copied()
        .collect()
}

/// #3040: the in-band note for a `pyo3` pick that only the two coexisting
/// manifests made. The pick is unchanged; the note makes it visible.
const DUAL_MANIFEST_NOTE: &str = "note: detected pyo3 pack — dual-manifest root (Cargo.toml and \
     pyproject.toml, but no pyo3 dependency or Rust extension build backend); override with \
     `[lifecycle]` in .newt/config.toml if unintended";

/// #3040: `Some(note)` when `phase` at `repo_dir` resolves through the `pyo3`
/// pack without real PyO3 evidence. A `[lifecycle]` override means no pack was
/// used, so there is nothing to annotate. `read` returns a manifest's text
/// only when the caller's own read authority admits it (#3050 review); a
/// manifest it cannot read is unknown evidence, so no note is claimed.
#[must_use]
pub fn detection_note(
    repo_dir: &Path,
    phase: Phase,
    read: impl Fn(&Path) -> Option<String>,
) -> Option<&'static str> {
    if LIFECYCLE_OVERRIDE
        .get()
        .and_then(|c| c.get(phase))
        .is_some()
    {
        return None;
    }
    let picked = matching_packs(repo_dir, &merged_packs())
        .iter()
        .any(|p| p.name == "pyo3");
    if !picked {
        return None;
    }
    let cargo = read(&repo_dir.join("Cargo.toml"))?;
    let pyproject = read(&repo_dir.join("pyproject.toml"))?;
    (!has_pyo3_evidence(&cargo, &pyproject)).then_some(DUAL_MANIFEST_NOTE)
}

/// What a real PyO3 root carries: a dependency on the `pyo3` crate in its
/// Cargo.toml — by key or `package = "pyo3"` rename, in `[dependencies]`,
/// `[workspace.dependencies]` or any `[target.*.dependencies]` — or a Rust
/// extension build backend in pyproject.toml (maturin or setuptools-rust).
/// Unparseable manifests count as no evidence.
fn has_pyo3_evidence(cargo: &str, pyproject: &str) -> bool {
    let cargo = toml::from_str::<toml::Value>(cargo).ok();
    let pyproject = toml::from_str::<toml::Value>(pyproject).ok();
    let names_pyo3 = |deps: Option<&toml::Value>| {
        deps.and_then(toml::Value::as_table).is_some_and(|deps| {
            deps.iter().any(|(key, spec)| {
                key == "pyo3" || spec.get("package").and_then(toml::Value::as_str) == Some("pyo3")
            })
        })
    };
    let dependency = cargo.as_ref().is_some_and(|c| {
        names_pyo3(c.get("dependencies"))
            || names_pyo3(c.get("workspace").and_then(|w| w.get("dependencies")))
            || c.get("target")
                .and_then(toml::Value::as_table)
                .is_some_and(|targets| {
                    targets
                        .values()
                        .any(|target| names_pyo3(target.get("dependencies")))
                })
    });
    let build = pyproject.as_ref().and_then(|p| p.get("build-system"));
    let backend = build
        .and_then(|b| b.get("build-backend"))
        .and_then(toml::Value::as_str);
    let requires_rust_builder = build
        .and_then(|b| b.get("requires"))
        .and_then(toml::Value::as_array)
        .is_some_and(|requires| {
            requires.iter().filter_map(toml::Value::as_str).any(|req| {
                let name = req.trim_start().to_ascii_lowercase().replace('_', "-");
                name.starts_with("setuptools-rust") || name.starts_with("maturin")
            })
        });
    dependency || backend == Some("maturin") || requires_rust_builder
}

/// The repo's `[lifecycle]` override, published once when runtime settings apply.
static LIFECYCLE_OVERRIDE: OnceLock<PhaseCommands> = OnceLock::new();

/// Publish the repo `[lifecycle]` table from
/// `Config::apply_runtime_settings`, once.
pub fn set_lifecycle_override(cmds: PhaseCommands) {
    let _ = LIFECYCLE_OVERRIDE.set(cmds);
}

/// Built-in packs merged under the `~/.newt/tooling/` drop-in dir — the
/// SAME layering [`resolved_phase_commands`] uses, factored out so nested
/// scanning ([`nested_projects_with_configured_phase`], #1972) resolves
/// against identical pack data instead of a second load path.
fn merged_packs() -> Vec<ToolingPack> {
    let dropins = crate::config::Config::user_config_dir()
        .map(|d| load_tooling_packs_from_dir(&d.join("tooling")))
        .unwrap_or_default();
    merge_tooling_packs(vec![builtin_tooling_packs(), dropins])
}

/// The resolved commands for `phase` in `repo_dir`:
/// the repo `[lifecycle].<phase>` override (a single command) wins; else every
/// matching tooling pack's default (built-in merged under `~/.newt/tooling/`).
/// Configuration over Convention; empty = nothing declared for this phase.
#[must_use]
pub fn resolved_phase_commands(repo_dir: &Path, phase: Phase) -> Vec<String> {
    #[cfg(test)]
    if let Some(commands) = resolution_fixture::resolve() {
        return commands;
    }
    if let Some(cmd) = LIFECYCLE_OVERRIDE.get().and_then(|c| c.get(phase)) {
        return vec![cmd.to_string()];
    }
    phase_commands_from_packs(repo_dir, phase, &merged_packs())
}

/// #1972: of `candidates`, the ones that carry a configured command for
/// `phase` under ANY matching pack. Pure — `exists` is the injected
/// marker-file check (see [`ToolingPack::matches_with`]) — so this stays in
/// the fully-mocked unit tier even though the real caller
/// ([`nested_projects_with_configured_phase`]) feeds it a real-fs listing.
#[must_use]
fn nested_phase_dirs(
    candidates: &[std::path::PathBuf],
    phase: Phase,
    packs: &[ToolingPack],
    exists: impl Fn(&Path) -> bool,
) -> Vec<std::path::PathBuf> {
    candidates
        .iter()
        .filter(|dir| {
            packs
                .iter()
                .any(|p| p.phases.get(phase).is_some() && p.matches_with(dir, &exists))
        })
        .cloned()
        .collect()
}

/// First-level subdirectories of `repo_dir` — the real-fs edge nested
/// scanning reads from. Thin by design (mirrors
/// [`load_tooling_packs_from_dir`]'s untested enumeration): a missing/
/// unreadable dir yields `[]` rather than erroring, since this is a
/// best-effort discovery aid, not a required read. Skips dot-dirs and the
/// obvious build-noise directories so `target/`/`node_modules/` never masquerade
/// as a nested project.
///
/// `pub` (multi-repo recon PR2): the ONE first-level directory lister, also
/// reused by `claim_check::snapshot_nested_repos` to find first-level git
/// repos under a non-repo workspace root — never a second lister.
pub fn first_level_subdirs(repo_dir: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(repo_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                !name.starts_with('.') && name != "target" && name != "node_modules"
            })
        })
        .collect()
}

/// #1972: when [`resolved_phase_commands`] finds nothing at `repo_dir`,
/// the first-level subdirectories that DO carry a configured command for
/// `phase` — named so the caller (the `lifecycle` tool) can report them
/// instead of silently no-op'ing on a nested project it never looked at.
#[must_use]
pub fn nested_projects_with_configured_phase(
    repo_dir: &Path,
    phase: Phase,
) -> Vec<std::path::PathBuf> {
    nested_phase_dirs(
        &first_level_subdirs(repo_dir),
        phase,
        &merged_packs(),
        |p| p.exists(),
    )
}

/// #1972: the `lifecycle` tool's degrade-honest message when no command is
/// configured for `phase` at the resolved directory. Keeps
/// `catalog.rs`'s documented intent — "a phase with no configured command
/// returns a clear 'no command configured', not an error" — for BOTH
/// shapes: `nested` empty is the plain original wording; non-empty turns it
/// into an actionable pointer at the first-level subdirectories
/// ([`nested_projects_with_configured_phase`]) that DO have the phase
/// configured, so a root-anchored resolution no longer strands a nested
/// project (`agent-voice/Cargo.toml` under a workspace root with none) as
/// invisible.
///
/// Both shapes share the same leading `"no command configured"` text
/// specifically so [`crate::agentic::tools::tool_result_ok`] can recognize
/// the whole family as a no-op rather than a claimable success — without an
/// `error:` prefix, which would misrepresent an honest degrade as a
/// failure.
#[must_use]
pub fn unconfigured_phase_message(phase: Phase, nested: &[std::path::PathBuf]) -> String {
    if nested.is_empty() {
        return format!(
            "no command configured for lifecycle phase '{}'. Set it in \
             .newt/config.toml [lifecycle] or a tooling pack; `lifecycle` \
             only runs commands the project declares.",
            phase.as_str()
        );
    }
    let names: Vec<String> = nested.iter().map(|p| p.display().to_string()).collect();
    let subject = if names.len() == 1 {
        "a nested project has"
    } else {
        "nested projects have"
    };
    format!(
        "no command configured for lifecycle phase '{}' at this directory, but {subject} \
         it configured: {}. Pass dir=\"<path>\" to run there.",
        phase.as_str(),
        names.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_keys_are_stable() {
        assert_eq!(Phase::Format.as_str(), "format");
        assert_eq!(Phase::Check.as_str(), "check");
        assert_eq!(Phase::ALL.len(), 6);
    }

    #[test]
    fn from_key_round_trips_every_phase_and_rejects_unknown() {
        for p in Phase::ALL {
            assert_eq!(Phase::from_key(p.as_str()), Some(p));
        }
        assert_eq!(Phase::from_key("deploy"), None);
        assert_eq!(Phase::from_key(""), None);
    }

    #[test]
    fn builtin_format_is_data_per_ecosystem() {
        let by = |n: &str| {
            builtin_tooling_packs()
                .into_iter()
                .find(|p| p.name == n)
                .unwrap()
        };
        assert_eq!(by("rust").phases.format.as_deref(), Some("cargo fmt"));
        assert_eq!(by("python").phases.format.as_deref(), Some("ruff format ."));
        assert_eq!(by("go").phases.check.as_deref(), Some("go test ./..."));
    }

    /// #3371: what a repo's build launches is read off the packs that select
    /// it: each command's first word, then what a pack declares.
    #[test]
    fn needed_programs_come_from_the_selected_packs_commands_and_declarations() {
        let packs = builtin_tooling_packs();
        let has = |markers: &'static [&'static str]| {
            move |path: &Path| {
                markers
                    .iter()
                    .any(|m| path.file_name().is_some_and(|name| name == *m))
            }
        };
        let needed =
            |markers| needed_programs_from_packs(Path::new("/repo"), &packs, &has(markers));
        assert_eq!(needed(&["Cargo.toml"]), ["cargo"]);
        assert_eq!(needed(&["package.json"]), ["node", "npm"]);
        assert_eq!(
            needed(&["Cargo.toml", "package.json"]),
            ["cargo", "node", "npm"]
        );
        assert_eq!(needed(&["go.mod"]), ["gofmt", "go"]);
        // The compound pack supersedes `python`, so no `pytest` or `ruff`.
        assert_eq!(needed(&["Cargo.toml", "pyproject.toml"]), ["cargo"]);
        assert!(needed(&[]).is_empty());
    }

    /// The node pack only names programs. A `package.json` beside a
    /// `Cargo.toml` must not add a command to any phase.
    #[test]
    fn the_node_pack_adds_no_phase_command() {
        let node = builtin_tooling_packs()
            .into_iter()
            .find(|p| p.name == "node")
            .unwrap();
        assert!(Phase::ALL
            .iter()
            .all(|phase| node.phases.get(*phase).is_none()));
    }

    #[test]
    fn none_matching_yields_no_commands() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            phase_commands_from_packs(dir.path(), Phase::Format, &builtin_tooling_packs())
                .is_empty()
        );
    }

    #[test]
    fn multiple_toolchains_each_contribute_a_command() {
        // Polyglot (Rust + Go): the `format` phase runs BOTH formatters — a case a
        // hard-coded if/else chain could not express.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        std::fs::write(dir.path().join("go.mod"), "").unwrap();
        let cmds = phase_commands_from_packs(dir.path(), Phase::Format, &builtin_tooling_packs());
        assert!(cmds.contains(&"cargo fmt".to_string()), "{cmds:?}");
        assert!(cmds.contains(&"gofmt -w .".to_string()), "{cmds:?}");
    }

    #[test]
    fn pyo3_require_all_supersedes_rust_and_python() {
        // Rust + PyO3 (BOTH markers) → the `pyo3` pack ONLY, not rust + python
        // stacked: one format, one check, and no python-pack `pytest`.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        std::fs::write(dir.path().join("pyproject.toml"), "").unwrap();
        assert_eq!(
            phase_commands_from_packs(dir.path(), Phase::Format, &builtin_tooling_packs()),
            vec!["cargo fmt".to_string()]
        );
        let check = phase_commands_from_packs(dir.path(), Phase::Check, &builtin_tooling_packs());
        assert_eq!(check.len(), 1, "one coherent check, not three: {check:?}");
        assert!(check[0].contains("cargo test"), "{check:?}");
        // Every phase runs inside the sandbox, so none may need the venv tools
        // it does not carry; and `test` must actually run the Rust tests.
        for phase in Phase::ALL {
            for cmd in phase_commands_from_packs(dir.path(), phase, &builtin_tooling_packs()) {
                for tool in ["maturin", "ruff", "pytest"] {
                    assert!(!cmd.contains(tool), "{phase:?} names {tool}: {cmd}");
                }
            }
        }
        assert_eq!(
            phase_commands_from_packs(dir.path(), Phase::Test, &builtin_tooling_packs()),
            vec!["cargo test".to_string()]
        );
        // A pure-Rust repo still resolves just `rust`.
        let d2 = tempfile::tempdir().unwrap();
        std::fs::write(d2.path().join("Cargo.toml"), "").unwrap();
        assert_eq!(
            phase_commands_from_packs(d2.path(), Phase::Format, &builtin_tooling_packs()),
            vec!["cargo fmt".to_string()]
        );
    }

    #[test]
    fn a_dropin_overrides_by_name_and_adds_new_toolchains() {
        let dropins = vec![
            ToolingPack {
                programs: Vec::new(),
                name: "rust".into(),
                detect: vec!["Cargo.toml".into()],
                require_all: false,
                phases: PhaseCommands {
                    format: Some("cargo +nightly fmt".into()),
                    ..PhaseCommands::default()
                },
            },
            ToolingPack {
                programs: Vec::new(),
                name: "zig".into(),
                detect: vec!["build.zig".into()],
                require_all: false,
                phases: PhaseCommands {
                    format: Some("zig fmt .".into()),
                    ..PhaseCommands::default()
                },
            },
        ];
        let merged = merge_tooling_packs(vec![builtin_tooling_packs(), dropins]);
        let rust = merged.iter().find(|p| p.name == "rust").unwrap();
        assert_eq!(rust.phases.format.as_deref(), Some("cargo +nightly fmt"));
        assert!(merged.iter().any(|p| p.name == "zig"));
    }

    #[test]
    fn pack_and_lifecycle_parse_from_toml() {
        let p: ToolingPack = toml::from_str(
            "name = \"zig\"\ndetect = [\"build.zig\"]\n[phases]\nformat = \"zig fmt .\"\n",
        )
        .unwrap();
        assert_eq!(p.phases.format.as_deref(), Some("zig fmt ."));
        // The repo `[lifecycle]` table is the same shape (flat, no [phases]).
        let lc: PhaseCommands = toml::from_str(
            "format = \"cargo fmt\"\ncheck = \"just check\"\nclean = \"just clean\"\n",
        )
        .unwrap();
        assert_eq!(lc.check.as_deref(), Some("just check"));
    }

    // -----------------------------------------------------------------------
    // #1972: nested-project detection + the degrade-honest message.
    // Fully mocked — `exists` is an injected closure, no tempfile.
    // -----------------------------------------------------------------------

    /// Red-first: the exact session shape — a nested `agent-voice/Cargo.toml`
    /// created mid-session, invisible to root-anchored detection (a
    /// candidate subdir carries a real marker; before #1972 nothing looked
    /// at subdirectories at all). `docs/` (no marker) is a distractor.
    #[test]
    fn nested_phase_dirs_finds_a_pack_marker_invisible_to_root_detection() {
        let candidates = vec![
            std::path::PathBuf::from("agent-voice"),
            std::path::PathBuf::from("docs"),
        ];
        let packs = builtin_tooling_packs();
        let found = nested_phase_dirs(&candidates, Phase::Test, &packs, |p| {
            p == Path::new("agent-voice/Cargo.toml")
        });
        assert_eq!(found, vec![std::path::PathBuf::from("agent-voice")]);
    }

    /// Twin: a subdirectory whose pack HAS no command for the requested
    /// phase (the `python` pack sets no `setup`) must not be surfaced, even
    /// though its marker is present — matching the marker is not enough.
    #[test]
    fn nested_phase_dirs_excludes_a_matched_pack_with_no_command_for_the_phase() {
        let candidates = vec![std::path::PathBuf::from("pytool")];
        let packs = builtin_tooling_packs();
        let found = nested_phase_dirs(&candidates, Phase::Setup, &packs, |p| {
            p == Path::new("pytool/pyproject.toml")
        });
        assert!(found.is_empty(), "got: {found:?}");
    }

    /// A dir with no marker present at all is never surfaced (baseline).
    #[test]
    fn nested_phase_dirs_excludes_a_dir_with_no_marker() {
        let candidates = vec![std::path::PathBuf::from("docs")];
        let packs = builtin_tooling_packs();
        let found = nested_phase_dirs(&candidates, Phase::Test, &packs, |_| false);
        assert!(found.is_empty(), "got: {found:?}");
    }

    /// `matches_with` (the widened, injectable form) agrees with the
    /// original real-fs `matches` on a genuinely configured root — the
    /// #1972 refactor changes NOTHING about root-level detection.
    #[test]
    fn matches_with_agrees_with_matches_on_a_configured_root() {
        let rust = builtin_tooling_packs()
            .into_iter()
            .find(|p| p.name == "rust")
            .unwrap();
        let root = Path::new("/repo");
        assert!(rust.matches_with(root, &|p| p == Path::new("/repo/Cargo.toml")));
        assert!(!rust.matches_with(root, &|p| p == Path::new("/repo/pyproject.toml")));
    }

    #[test]
    fn unconfigured_message_is_plain_when_nothing_is_configured_anywhere() {
        let msg = unconfigured_phase_message(Phase::Test, &[]);
        assert!(msg.starts_with("no command configured for lifecycle phase 'test'"));
        assert!(msg.contains(".newt/config.toml [lifecycle]"));
        assert!(
            !msg.contains("dir="),
            "no nested pointer when nothing was found: {msg}"
        );
    }

    /// Actionable shape names the candidate(s) and points at `dir=`, while
    /// keeping the SAME leading prefix as the plain case — the shared prefix
    /// is what lets `tool_result_ok` recognize the whole family as a no-op.
    #[test]
    fn unconfigured_message_names_a_single_nested_project() {
        let msg =
            unconfigured_phase_message(Phase::Test, &[std::path::PathBuf::from("agent-voice")]);
        assert!(msg.starts_with("no command configured for lifecycle phase 'test'"));
        assert!(msg.contains("a nested project has"), "got: {msg}");
        assert!(msg.contains("agent-voice"), "got: {msg}");
        assert!(msg.contains("dir=\"<path>\""), "got: {msg}");
    }

    #[test]
    fn unconfigured_message_names_multiple_nested_projects() {
        let msg = unconfigured_phase_message(
            Phase::Test,
            &[
                std::path::PathBuf::from("agent-voice"),
                std::path::PathBuf::from("agent-tools"),
            ],
        );
        assert!(msg.contains("nested projects have"), "got: {msg}");
        assert!(msg.contains("agent-voice, agent-tools"), "got: {msg}");
    }
}

#[cfg(test)]
#[path = "tooling_resolution_fixture.rs"]
pub(crate) mod resolution_fixture;
