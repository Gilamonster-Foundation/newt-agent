//! Configuration loading for Newt-Agent.
//!
//! Base resolution order: `$NEWT_CONFIG` env var, then `./newt.toml`,
//! `$NEWT_CONFIG_DIR/config.toml` (or `~/.newt/config.toml`), then
//! `/etc/newt/config.toml`. If none exist the built-in defaults are used
//! (a single Ollama backend on localhost).
//!
//! A project-local `.newt/config.toml` (found by walking up from the current
//! directory) is then deep-merged **over** that base, so a git repo can pin its
//! own models, endpoints, rules, and local stdio MCP services without copying
//! the whole global config. See [`Config::resolve`] and issue #222.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{NewtError, Result};
pub use api_surface::{ApiSurfaceConfig, LanguagePack, SymbolRule};
pub(crate) use backend::resolve_api_key_common;
pub use backend::{
    derive_serving, set_cli_backend_override, BackendConfig, BackendDestination, BackendKind,
    BackendOverride, BackendProvenance, BackendRef, BackendRequest, BackendResolutionReceipt,
    BackendSlots, BudgetMeter, DeclaredBackend, Engine, FallbackPolicy, ManagedMode, MeterConfig,
    OpenAiApi, RequestMeter, RequestMode, Serving,
};
pub use context::{
    compaction_trigger_is_session_pinned, context_index_enabled, input_percentage_ceiling,
    normalize_input_ceiling_pct, session_compaction_trigger_policy, CompactionTriggerPolicy,
    ContextConfig, ContextFeature, ContextFeatureSet, ContextFeatures, ContextIndex,
    ContextManager, CONTEXT_INDEX_ENV,
};
pub use dropin::*;
#[cfg(test)]
pub(crate) use layering::CONTROL_PLANE_KEYS;
pub(crate) use layering::{
    expand_tilde, find_ancestor_dir, find_project_config_from, find_project_file_from, home_dir,
    merge_project_overlay, merge_toml, project_dirs_from, resolve_or_self, strip_control_plane,
};
pub use layering::{ArrayMergeStrategy, MergeConfig};
pub use loadout::{Loadout, LoadoutSettings};
pub use memory::{MemoryConfig, MemoryDisclosure, MemoryProviderKind};
use newt_router::Tier;
pub use newt_tuner::{ModelTuning, OverflowRetry};
pub use permissions::{PermissionPreset, ToolPermissions};
pub use presentation::{
    markdown_is_session_pinned, session_markdown_mode, session_spill_lines,
    set_session_spill_lines, ColorMode, DialogLayout, DialogStyle, EditMode, FooterMode,
    HeaderSize, MarkdownMode, ThinkingMode,
};
pub use profile::{
    BundleConfig, PickVia, ProfileConfig, ProfilePick, RetryKnobs, VerifyGateKnobs,
    KNOWN_TECHNIQUES,
};
pub use prompt::{ComponentDeltas, PromptConfig, SystemPromptOverride, SYSTEM_PROMPT_FILE_ENV};
pub use runbook::{
    name_words, sends_outward, tool_digest, RunbookConfig, ToolEntry, ToolLevel, ToolPins,
};
pub use semantic::{OnEmbedFailure, SemanticConfig};
pub use skills::SkillsConfig;
pub(crate) use smart_harness::validate_stable_anchor;
pub use smart_harness::{HarnessLaunch, SmartHarnessConfig};
pub use summarizer::SummarizerConfig;
pub use tool_exposure::{ExposureProfile, ToolExposureConfig, PI_PRESET_TOOLS};
pub use tools::ToolsConfig;
mod command_budget;
pub use command_budget::RunCommandBudget;

mod api_surface;
mod backend;
mod context;
mod dropin;
pub mod guidance;
mod layering;
mod loadout;
mod memory;
mod permissions;
mod presentation;
mod profile;
mod prompt;
mod redact;
pub(crate) mod retired;
mod self_edit;
mod semantic;
mod shell;
mod shepherd;
pub use shepherd::{
    seat_model, seat_model_or_session, shepherd_setting, shepherding_hint, AtApproval, SeatModel,
    ShepherdSeat, ShepherdSetting, SHEPHERD_ENV,
};
mod runbook;
mod skills;
mod smart_harness;
mod summarizer;
mod tool_exposure;
mod tools;
use backend::{cli_backend_override, validate_backend_names, BackendAssembly, RecordTag};
#[cfg(test)]
use backend::{first_emission_this_process, reset_emitted_warnings_for_test};
#[cfg(test)]
use context::default_input_ceiling_pct;
use layering::{array_merge_strategy, base_is_ambient_newt_toml, mark_project_mcp_untrusted};
use presentation::{default_spill_lines, default_time_marker_secs, default_tool_output_lines};
pub use redact::redact_arg_secrets;
use redact::redact_url_secrets;

/// Whether `url` carries a credential: userinfo, or a query value under a
/// key that names one. What [`Config::to_redacted_toml`] would hide.
#[must_use]
pub fn url_carries_secrets(url: &str) -> bool {
    redact_url_secrets(url) != url
}
pub use self_edit::{backup_path, ConfigEdit};
pub use shell::{
    confined_default_engine, full_access_default_engine, mcp_stdio_env_passthrough,
    ocap_l3_backend, resolve_shell_engine, resolve_shell_engine_choice, resolved_confined_default,
    shell_env_passthrough_default, windows_cmd_enabled, IntakeConfig, ShellConfig, ShellEngine,
};
use tools::{
    default_max_output_tokens, default_output_cap_chars_per_token, default_output_head_tokens,
};

/// Process-scoped user config root override, set by the CLI's `--config-dir`.
pub const NEWT_CONFIG_DIR_ENV: &str = "NEWT_CONFIG_DIR";

/// The shared system config, the last base candidate.
const SYSTEM_CONFIG_PATH: &str = "/etc/newt/config.toml";

// ---------------------------------------------------------------------------
// Config types
// ---------------------------------------------------------------------------

/// `[scratch]` — the ephemeral-state location (#844). See [`Config::scratch`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScratchConfig {
    /// The scratch dir: relative (under the repo, default `.scratch`) or absolute
    /// (`/tmp`, a PVC mount) for a read-only checkout. `NEWT_SCRATCH_DIR` wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    /// The build lane's scratch base (#2604): an absolute dir under which each
    /// workspace gets its build `TMPDIR`. Unset uses a private managed base
    /// outside Git worktrees. `NEWT_BUILD_SCRATCH_DIR` wins. The Build grant
    /// covers scratch; see [`crate::scratch::build_scratch_override`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_dir: Option<String>,
}

/// Top-level Newt-Agent configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Inference backends (Ollama, vLLM, etc.).
    ///
    /// Absent `[[backends]]` deserializes to **empty** (not the struct-level
    /// default's localhost fallback) so a config that defines its backends as
    /// per-file `~/.newt/backends/*.toml` drop-ins does NOT also pick up a
    /// spurious synthesized `ollama` entry. The localhost fallback is restored
    /// in [`Config::resolve`] only if backends are still empty after the disk
    /// merge (so a truly bare setup still talks to a local Ollama).
    #[serde(default = "Vec::new")]
    pub backends: Vec<BackendConfig>,

    /// Provenance marker for [`Config::is_unconfigured`]: true while the
    /// backend list is exactly the compiled-in localhost fallback — nothing
    /// operator-supplied (no inline `[[backends]]`, no drop-in, no CLI
    /// override). Maintained deterministically by [`Config::resolve`] and
    /// `Default` (serde is never trusted for it: `#[serde(skip)]`, and
    /// `resolve()` recomputes it at every backend-assembly stage). Meaningful
    /// only on a `resolve()`d config; never serialized. `pub` only because
    /// `Config`'s struct-update syntax needs every field visible — read it
    /// through [`Config::is_unconfigured`], never directly.
    #[doc(hidden)]
    #[serde(skip)]
    pub backend_fallback: bool,

    /// Which backend the session starts on when several are configured and no
    /// env/loadout pins one (#1130, epic #1126). Unset + multiple backends =
    /// today's heuristic (prefer openai). Points at a backend NAME.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_backend: Option<String>,

    /// `[discovery]` — where `newt setup` looks for live inference endpoints
    /// (#1130). Defaults cover the localhost unboxing case; add hosts for a
    /// home-lab sweep. Pure data; only `setup`/`doctor` read it.
    #[serde(default)]
    pub discovery: Discovery,

    /// `[network]` — the operator's "these hosts are mine" declaration
    /// (#1789). Colloquial trust: it shapes retry patience, never authority.
    /// It cannot widen the note exfiltration guard; see [`crate::owned_hosts`].
    #[serde(default)]
    pub network: NetworkConfig,

    /// External provider-plugin definitions.
    pub providers: Vec<ProviderConfig>,

    /// `[scratch]` — where ephemeral state (flock worktrees, the shared cargo
    /// target, per-session plans) lives (#844). `dir` may be relative (under the
    /// repo, default `.scratch`) or absolute (`/tmp`, a k8s PVC mount) for
    /// read-only checkouts. `NEWT_SCRATCH_DIR` overrides it. Applied in
    /// [`Config::apply_runtime_settings`] via [`crate::scratch::set_scratch_dir`].
    #[serde(default)]
    pub scratch: Option<ScratchConfig>,

    /// Default tier ordering used by the router when no per-backend
    /// override is specified.
    pub default_tier_order: Vec<Tier>,

    /// `[lifecycle]` — the repo's build/dev commands per lifecycle phase
    /// (`format`, `check`, `clean`, …), #880. Overrides the per-ecosystem tooling
    /// packs. Applied in [`Config::resolve`] via
    /// [`crate::tooling::set_lifecycle_override`].
    #[serde(default)]
    pub lifecycle: Option<crate::tooling::PhaseCommands>,

    /// Optional NVIDIA DGX endpoint-management config powering the
    /// `newt dgx` command suite. `None` when unconfigured — newt never
    /// dials a DGX endpoint unless this (or a `NEWT_DGX_*` env var) is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dgx: Option<crate::dgx::DgxConfig>,

    /// TUI appearance and behaviour. `None` → built-in defaults apply.
    /// Overridable at runtime via `NEWT_CHAT_STYLE` and `NEWT_PROMPT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tui: Option<TuiConfig>,

    /// `[shell]` — which engine runs `run_command` (ADR 0005 D2 seam). `None` /
    /// unset → the `safe-subset` default, except `--full-access` auto-upgrades to
    /// `host`. Overridable per-session by `--shell-engine`. The L3 backend
    /// (Landlock/Seatbelt/AppContainer) is a separate, auto-selected axis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<ShellConfig>,

    /// `[intake]` — prompt-disposition inference overrides (#1260). `None` →
    /// the built-in [`crate::agentic::DispositionLexicon`] defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake: Option<IntakeConfig>,

    /// `[smart_harness]` — opt-in recorded projections and narration adjudication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smart_harness: Option<SmartHarnessConfig>,

    /// `[context]` — context-management strategy selection (Step 24.8, #559).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextConfig>,

    /// `[tools]` — tool-execution behaviour (#726). `None` → built-in defaults
    /// (notably `max_output_tokens` = 10000). See [`ToolsConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolsConfig>,

    /// `[initiative]` — how much the model looks before acting: a baseline
    /// level, per-model-family defaults, and the read-only rounds behind each
    /// level. `None` → `Measured` with the built-in rounds. An explicit
    /// `--initiative` or a persona's `initiative` supersedes it. A pre-split
    /// `[tenacity]` table is migrated here on load
    /// ([`crate::psyche_import::migrate_config_text`]). See
    /// [`crate::initiative::InitiativeConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiative: Option<crate::initiative::InitiativeConfig>,

    /// `[tool_exposure]` — the progressive tool-schema controller (Pass 1).
    /// `None` → [`ExposureProfile::Full`] (identity; advertise the full
    /// authorized catalog). See [`ToolExposureConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_exposure: Option<ToolExposureConfig>,

    /// `[runbook]` — the tools the DevOps runbook engine may offer the model
    /// (#3547). `None` → no tools beyond pane reads. Control-plane: stripped
    /// from an untrusted project overlay. See [`RunbookConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runbook: Option<RunbookConfig>,

    /// `[prompt]` — `file` replaces the assembled system prompt entirely
    /// (#2938). `None` → newt assembles its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<PromptConfig>,

    /// Inference cost modeling. `None` → built-in rate table only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<crate::pricing::PricingConfig>,

    /// Memory / context-window management. `None` → RollingWindow(20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryConfig>,

    /// Project-instruction loading (`AGENTS.md` / `CLAUDE.md`) into the system
    /// prompt. Enabled by default. Overridable via `--agents-file` /
    /// `--no-agents-file`.
    #[serde(default)]
    pub agents: AgentsConfig,

    /// newt-native MCP servers (`[[mcp_servers]]`). Merged with the servers
    /// discovered from Claude Code's config by [`newt_mcp_config::mcp::discover`]; these
    /// take precedence on a name clash. Empty by default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<newt_mcp_config::mcp::McpServerEntry>,

    /// Usage-log rotation policy. `None` → built-in defaults apply
    /// (keep last 7 sessions, no size/age limit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<LogConfig>,

    /// Skill discovery search path — the ordered list of directories newt
    /// reads `SKILL.md` folders from. `None` → just `~/.newt/skills`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<SkillsConfig>,

    /// Per-model inference tuning overrides (`[[model_tuning]]`).
    ///
    /// Each entry locks specific parameters for a named model. Values here
    /// take precedence over empirically derived values from
    /// `model-capabilities.json` and over global `[tui]` defaults.
    ///
    /// Example `~/.newt/config.toml`:
    /// ```toml
    /// [[model_tuning]]
    /// model = "nemotron3:33b"
    /// num_ctx = 24576            # explicit Ollama context window
    /// mid_loop_trim_threshold = 12
    /// max_tool_rounds = 20
    /// ```
    ///
    /// Human-authored entries are never overwritten by the auto-tuner.
    /// Auto-tuned entries are **appended** by the harness when
    /// `tune_confidence` reaches `High`; delete or edit them freely.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_tuning: Vec<ModelTuning>,

    /// Durable conversation save/restore policy. `None` uses built-in defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversations: Option<ConversationsConfig>,

    /// How a project-local `.newt/config.toml` is layered over the global
    /// config (issue #222). `None` → built-in default (arrays replace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<MergeConfig>,

    /// Named permission presets (`[permission_presets.<name>]`, issue #307).
    /// Each maps onto the role-profile caveat mechanism (a
    /// [`newt_policy::NamedPermissionPreset`]) and, when applied via `/posture`, clamps
    /// the session's authority as a hard floor. Empty by default — no preset,
    /// behavior unchanged.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub permission_presets: std::collections::BTreeMap<String, newt_policy::NamedPermissionPreset>,

    /// Named permission-posture bindings for `/posture` (issue #307). The
    /// `[modes.<name>]` key is retained for configuration compatibility. Each
    /// binding atomically preloads a skill body, applies a permission preset as
    /// an authority floor, and adds system-prompt framing. Empty by default.
    /// See [`newt_policy::posture::ModeConfig`].
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub modes: std::collections::BTreeMap<String, newt_policy::posture::ModeConfig>,

    /// Named profiles (`[profiles.<name>]`) — a composition of harness
    /// *techniques* plus each technique's tunable knob settings (the technique
    /// library, `docs/design/technique-library.md`). A profile is selected by
    /// `--profile <name>` and tunes the harness per model family / context.
    /// Empty by default — no profile, behavior unchanged. See [`ProfileConfig`].
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub profiles: std::collections::BTreeMap<String, ProfileConfig>,

    /// Named bundles (`[bundles.<name>]`) — the loadable unit of the model support
    /// kit (`docs/design/model-support-kit.md`). A bundle pins which model families
    /// it applies to and which profile each resolves to. Selected by `--bundle
    /// <name>` or inferred from the model via `applies_to`. Empty by default — no
    /// bundle, behavior unchanged. See [`BundleConfig`].
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub bundles: std::collections::BTreeMap<String, BundleConfig>,

    /// Named loadouts (`[loadouts.<name>]` or `~/.newt/loadouts/<name>.toml`) — the
    /// top-level composition of `provider → model → kit → role → settings`
    /// (`docs/design/loadout-composition.md`). Inert until the resolver is wired
    /// (Slice 1): this carries the data model + reference validation + `/loadout`
    /// show. Empty by default. See [`Loadout`].
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub loadouts: std::collections::BTreeMap<String, Loadout>,

    /// Deserialization-only migration guard. No state survives a successful read.
    #[doc(hidden)]
    #[serde(
        default,
        rename = "crew",
        alias = "crews",
        skip_serializing,
        deserialize_with = "retired::reject"
    )]
    pub retired_member_config: (),

    /// `[plan]` — plan-authoring policy. Today: the `[plan.prune]` droppable
    /// override for the decompose prune's anti-pattern lexicon (#801/#803 →
    /// #819). `None` = compiled defaults, behavior unchanged. See
    /// [`PlanPruneConfig`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanConfig>,
}

// ---------------------------------------------------------------------------
// Durable conversation config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConversationsConfig {
    /// Maximum saved conversations per workspace. Default: 100. 0 = no pruning.
    #[serde(default = "default_conversations_max_per_workspace")]
    pub max_per_workspace: usize,

    /// Auto-resume this workspace's most recently active conversation at TUI
    /// session start. "Most recently active" means the highest §6 activity
    /// tick — never a wall-clock comparison.
    ///
    /// **Default: false** (#1030). Each launch starts a FRESH conversation, so
    /// running `newt` several times in one folder no longer drags every session
    /// into — and interleaves their turns onto — that folder's single latest
    /// conversation (the collision the old `true` default caused). Find and
    /// reopen a past conversation explicitly with `/resume` instead. Opt back
    /// into the old auto-resume-latest behavior with:
    ///
    /// ```toml
    /// [conversations]
    /// resume = true       # auto-resume the folder's most recent conversation
    /// ```
    ///
    /// Per-session overrides win over this key either way: `--ephemeral`
    /// (no persistence at all) and `NEWT_CONVERSATION_ID=<id>` (resume
    /// exactly that conversation).
    #[serde(default = "default_conversations_resume")]
    pub resume: bool,
}

fn default_conversations_max_per_workspace() -> usize {
    100
}

fn default_conversations_resume() -> bool {
    // #1030: fresh-on-launch. The old `true` made every launch in a folder
    // auto-resume that folder's latest conversation, so concurrent `newt`
    // processes interleaved their turns into one record. `/resume` is now the
    // explicit way back into a past conversation.
    false
}

impl Default for ConversationsConfig {
    fn default() -> Self {
        Self {
            max_per_workspace: default_conversations_max_per_workspace(),
            resume: default_conversations_resume(),
        }
    }
}

// ---------------------------------------------------------------------------
// Log rotation config
// ---------------------------------------------------------------------------

/// Rotation policy for `~/.newt/usage.jsonl`.
///
/// All limits default to the values shown. Set a field to `0` to disable
/// that particular limit. Multiple active limits compose — the most
/// restrictive one wins after each append.
///
/// Example `newt.toml`:
/// ```toml
/// [logs]
/// max_sessions = 100   # keep the last 100 turns
/// max_size_mb  = 5     # also cap at 5 MiB
/// max_age_days = 14    # and drop anything older than 2 weeks
/// keep_rotated = 2     # keep usage.jsonl.1 and .2 as backup
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogConfig {
    /// Keep at most this many JSONL entries (most recent). Default: 7. 0 = no limit.
    #[serde(default = "default_log_max_sessions")]
    pub max_sessions: usize,

    /// Rotate when the file exceeds this size in MiB. Default: 0 (no size limit).
    #[serde(default)]
    pub max_size_mb: u64,

    /// Drop entries older than this many days. Default: 0 (no age limit).
    /// Requires a `recorded_at` field in the log entry; entries without it
    /// are kept.
    #[serde(default)]
    // INERT-CODE-RATCHET: F04 WIRE: max_age_days is parsed and defaulted but no retention decision reads it.
    pub max_age_days: u64,

    /// How many rotated copies to keep alongside the live log
    /// (`usage.jsonl.1`, `.2`, …). Default: 3. 0 = overwrite silently.
    #[serde(default = "default_log_keep_rotated")]
    pub keep_rotated: usize,
}

fn default_log_max_sessions() -> usize {
    7
}

fn default_log_keep_rotated() -> usize {
    3
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            max_sessions: default_log_max_sessions(),
            max_size_mb: 0,
            max_age_days: 0,
            keep_rotated: default_log_keep_rotated(),
        }
    }
}

// ---------------------------------------------------------------------------
// Project-instruction (AGENTS.md / CLAUDE.md) config
// ---------------------------------------------------------------------------

/// Project-instruction loading stored under `[agents]` in `newt.toml`.
///
/// When enabled (the default), newt reads `AGENTS.md` / `CLAUDE.md` from the
/// workspace and injects them into the agent's system prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentsConfig {
    /// Whether to load project instructions into the system prompt. Default: true.
    pub enabled: bool,
    /// Directory to search for `AGENTS.md` / `CLAUDE.md`, or a specific
    /// instructions file. Relative paths are resolved against the workspace.
    /// Default: the workspace root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl Default for AgentsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            path: None,
        }
    }
}

// ---------------------------------------------------------------------------
// TUI config
// ---------------------------------------------------------------------------

/// TUI appearance preferences stored under `[tui]` in `newt.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TuiConfig {
    /// PS1-style prompt template.
    ///
    /// Tokens: `\w` workspace basename, `\W` full path, `\h` hostname,
    /// `\v` newt version.  Default: `"\\w $ "` (compact) / `"you $ "` (verbose).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,

    /// Skip the full-screen ANSI art splash and show a compact header instead.
    /// Equivalent to the `--no-splash` CLI flag.
    #[serde(default)]
    pub no_splash: bool,

    /// The default Docked presentation scrolls the launch logo with the
    /// transcript. Set false for experimental Framed mode when there is room.
    pub scroll_banner: bool,

    /// Maximum header size. Narrow or short panes can temporarily use less.
    pub header_size: HeaderSize,

    /// Live activity height as a share of the available body including its handle.
    #[serde(default = "default_spill_window_percent")]
    pub spill_window_percent: u8,

    /// Wrapped rows in a submitted prompt preview. Zero displays all.
    #[serde(default = "default_prompt_preview_rows")]
    pub prompt_preview_rows: u16,

    /// The mouse-driven spill-viewport tier (#1303): a click folds or unfolds a
    /// spill excerpt, the wheel scrolls an open one, and the live-spill
    /// viewport takes wheel/click scroll. Default **on** (operator decision,
    /// 2026-12-03, after a live run): the cockpit holds the mouse for the
    /// whole session, so it selects and copies text itself (#3474). `false`
    /// gives the mouse back to the terminal. It only ever activates on top of
    /// `live_spill_capable()` on an interactive stdin+stdout TTY, and the
    /// mouse code is compile-time-stripped from the lean/wyvern build.
    #[serde(default = "default_mouse_viewport")]
    pub mouse_viewport: bool,

    /// Appearance of the response controls in Rich dialogs.
    pub dialog_style: DialogStyle,

    /// Whether dialog choices share a row, stack or adapt to available space.
    pub dialog_layout: DialogLayout,

    /// Key binding mode for the chat input line.
    /// `"emacs"` (default), `"vi"`, or `"nano"`. Also overridable via
    /// `NEWT_EDIT_MODE`. (`nano` is emacs-style/modeless — it differs from
    /// `emacs` only in label today; the rich-tui surface honors it.)
    #[serde(default)]
    pub edit_mode: EditMode,

    /// The meta prefix chord (e.g. `"ctrl+space"`, `"ctrl+a"`): pressed before
    /// a key, it reaches newt's own operations — zoom, resize, redraw — the
    /// way tmux and herdr use `ctrl+b`. Unset means the shipped default,
    /// `ctrl+space`. Set from `/settings prefix`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_key: Option<String>,

    /// Rich input gutter width in columns. By default continuation lines
    /// align with the text after `❯ `. Zero starts continuations at the left
    /// edge. An explicit positive value sets the indent. Wide gutters put
    /// the marker in its own column. The lean surface ignores this setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gutter: Option<u16>,

    /// Input-footer mode: the transient multi-line `❯` input block with a
    /// status header. `"auto"` (default) shows it on a TTY and degrades to a
    /// plain scroller otherwise; `"on"` always shows it; `"off"` never does
    /// (the `--plain` CLI flag, or `NEWT_FOOTER=off`).
    #[serde(default)]
    pub footer: FooterMode,

    /// Color / theme mode (issue #527): `"auto"` (default), `"always"`,
    /// `"never"`, `"minimal"`, `"inverted"`, `"dark"`, `"light"`, `"mono"`.
    /// The `--color` CLI flag and `--mono` override this; `NO_COLOR` /
    /// `TERM=dumb` force it off unless an explicit `--color` is given. This is
    /// the on/off + theme *mode*; `[tui.colors]` below is the palette.
    #[serde(default)]
    pub color: ColorMode,

    /// How a thinking model's streamed reasoning is shown: `"stream"` (default
    /// — dim reasoning + a cargo-style spinner, TTY only) or `"off"`.
    #[serde(default)]
    pub thinking: ThinkingMode,

    /// Legacy line limit retained for pre-execution previews such as
    /// `write_file`. Completed tool results use `[tui].spill_lines` instead.
    /// Default: 20. Set to 0 to show the full preview.
    #[serde(default = "default_tool_output_lines")]
    pub tool_output_lines: usize,

    /// #1235: collapsed height of every tool's SPILL VIEW — the tail-biased,
    /// gutter-glyphed result block following its `⚙` audit line. It bounds both
    /// the live viewport and canonical completed result. An active TTY viewport
    /// may expand retained output up to safe terminal capacity. Default: 3.
    /// Set to 0 for unbounded completed output and no live viewport. The legacy
    /// `tool_output_lines` preview setting does not override it.
    #[serde(default = "default_spill_lines")]
    pub spill_lines: usize,

    /// Seconds between dim `[HH:MM]` markers committed above tool calls, so a
    /// long transcript can be read for WHEN as well as what. At most one marker
    /// per interval however long the gap — a turn that blocks for an hour emits
    /// one line when it returns, not twelve.
    ///
    /// Default: 300 (five minutes), and it applies to the INTERACTIVE surface
    /// only. Piped, headless and `newt solve` runs commit no markers whatever
    /// this says, because a wall clock in stdout makes byte-exact capture
    /// unstable and those are the paths where that matters. Set to 0 to turn
    /// them off interactively too.
    #[serde(default = "default_time_marker_secs")]
    pub time_marker_secs: u64,

    /// Initial tool-call round allowance per turn. Default: 40. With nonzero
    /// `workflow_grace_rounds`, fresh evidence or actual workspace changes
    /// renew this allowance automatically. Explicit call/cost budgets and
    /// cancellation still apply. Without recent progress, Newt requests one
    /// final tools-disabled answer; set grace to zero for a hard round cap.
    #[serde(default = "default_max_tool_rounds")]
    pub max_tool_rounds: usize,

    /// Rounds granted at each progress-backed renewal of `max_tool_rounds`.
    /// Default: 5. Each renewal requires recent progress since the last; failed
    /// commands, repeated reads or diagnostics, passing checks on unchanged work,
    /// and plan updates do not renew.
    /// Set to 0 for a hard round cap. Applies equally to every provider and to
    /// Smart Harness, without model-facing continuation prompts.
    #[serde(default = "default_workflow_grace_rounds")]
    pub workflow_grace_rounds: usize,

    /// Who implements an approved plan (#3370): `off` (the planner's own
    /// context, the default) or `on` (every plan of more than one step goes
    /// to coder and reviewer members). The retired `ask` reads as `off`.
    #[serde(default)]
    pub shepherd: ShepherdSetting,
    /// The backend and model the coder seat runs on, e.g.
    /// `shepherd_coder = { backend = "dgx", model = "qwen3-coder_30b" }`.
    /// Omitted ⇒ the session's own backend and model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shepherd_coder: Option<SeatModel>,
    /// The same for the reviewer seat. Naming a backend and a model on it
    /// here is how a second model reviews the first's work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shepherd_reviewer: Option<SeatModel>,
    /// Coder attempts per step before the step goes back to the planner.
    /// Omitted ⇒ the built-in default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shepherd_attempts: Option<u32>,
    /// The acceptance command for a plan step that names none. Omitted ⇒ such
    /// a step is judged by the reviewer alone and recorded as unverified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shepherd_check: Option<String>,
    /// Whether the harness makes the worktree for what a run landed, so the
    /// session can publish from it (push, pull request, merge). Default on.
    #[serde(default = "default_shepherd_worktree")]
    pub shepherd_worktree: bool,

    /// Maximum "you narrated intent but called no tool" auto-continue nudges
    /// per turn — the narrate-then-stop rescue. Once spent, the next no-tool
    /// narration is accepted as the turn's final answer and the turn ends.
    /// Default: 1. Weak local models that chronically announce actions in
    /// prose instead of calling tools benefit from 2–3; the second and later
    /// nudges escalate (they name the active plan step and demand a bare tool
    /// call). `0` disables the rescue entirely — every no-tool narration is
    /// accepted as the final answer. See docs/design/next-loop-levers.md,
    /// lever L3.
    #[serde(default = "default_narration_nudge_cap")]
    pub narration_nudge_cap: usize,

    /// Append one sentence to the system prompt asking the model to state, in
    /// one short sentence, what it is about to do before each tool call.
    /// Default: false. Off, nothing changes; on, the sentence is appended at
    /// prompt build time, never baked into the identity text.
    #[serde(default = "default_narration_intent_line")]
    pub narration_intent_line: bool,

    /// Tool-call permission policy for the interactive TUI: which tools the
    /// model may invoke and over which targets. This is a *preset that selects
    /// an attenuation* — the host (`newt-identity`) lowers it into a signed,
    /// attenuation-only capability that enforcement consults. Default:
    /// `WorkspaceDev`.
    #[serde(default)]
    pub permissions: ToolPermissions,

    /// Enable per-round agent-loop diagnostics printed to the TUI. Shows each
    /// round's content excerpt, tool-call count, token usage, and flags empty
    /// model responses before they become silent failures. Also set via the
    /// `NEWT_DEBUG=1` environment variable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug: Option<bool>,

    /// Enable deep backend/inference diagnostics. Intended for issue reports
    /// and compatibility debugging; also set via `NEWT_TRACE=1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<bool>,

    /// Shell command to run after every successful file write or edit, to
    /// give the agent immediate ground-truth feedback on whether its change
    /// compiled / passed basic checks. Output is appended to the tool result
    /// so the model sees it without needing to ask.
    ///
    /// Set this per-workspace in `.newt/config.toml` — not globally — because
    /// the right command depends on the project's build system:
    ///
    /// ```toml
    /// [tui]
    /// build_check_cmd = "cargo check -q --workspace"  # Rust
    /// # build_check_cmd = "npm run build --silent"    # Node
    /// # build_check_cmd = "python -m py_compile"      # Python
    /// ```
    ///
    /// `None` (default) disables auto-checking — no extra command is run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_check_cmd: Option<String>,

    // -----------------------------------------------------------------------
    // DGX / inference endpoint resource management
    // -----------------------------------------------------------------------
    /// Ollama context-window cap sent as `options.num_ctx` on every request.
    /// Limits the KV-cache allocation so a large model can't exhaust VRAM
    /// mid-session. `None` → newt trusts the model's declared context window
    /// from Ollama `/api/show` and sends ~80 % of it as `num_ctx` (see
    /// `real_context_discovery`). Set an explicit cap here (e.g. 8192 / 16384)
    /// on VRAM-constrained hosts; this always takes precedence over the
    /// declared window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_ctx: Option<u32>,

    /// Opt into **empirical** context-window discovery (the conserve-for-tiny-
    /// hardware mode). When `false`/unset (the default), newt **trusts the
    /// declared** `/api/show` window: `safe_context` tracks ~80 % of it and is
    /// raised back to it each session, so a model is never permanently capped
    /// by a past overflow. When `true`, newt instead keeps the conservative
    /// behaviour — bootstrap `safe_context` once, never auto-raise it, and let
    /// runtime context-window 400s ratchet it down and persist (for hardware
    /// that genuinely can't serve the full declared window). Overridable
    /// per-model via `[[model_tuning]] real_context_discovery`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_context_discovery: Option<bool>,

    /// TCP connect timeout in seconds for inference requests (default: 5).
    /// A fast failure here means the endpoint is down (connection refused),
    /// distinguishing it from a slow-but-alive endpoint that needs the full
    /// `inference_timeout_secs` to respond. Keep this short.
    #[serde(default = "default_connect_timeout_secs")]
    pub connect_timeout_secs: u64,

    /// Inference timeout in seconds (default: 120). Single-response requests
    /// use it as a total bound; streamed generation uses it as the maximum
    /// idle gap between chunks.
    #[serde(default = "default_inference_timeout_secs")]
    pub inference_timeout_secs: u64,

    /// How long Ollama keeps a model resident in VRAM after the last request,
    /// as an Ollama duration string (e.g. `"5m"`, `"0"`, `"-1"`).
    /// Default: `"5m"`. Use `"0"` to unload immediately after each turn
    /// (maximum headroom for multi-model or multi-agent workloads at the cost
    /// of a reload on each turn). Use `"-1"` to keep forever.
    #[serde(default = "default_keep_alive")]
    pub keep_alive: String,

    // Summarizer knobs (timeout / retries / fallback model) moved to the
    // dedicated `~/.newt/summarizer.toml` ([`SummarizerConfig`]) in Step 24.10
    // (#559), so the summarizer can run on its own backend. Old `[tui]` keys
    // (`summarizer_timeout_secs` / `summarizer_retries` / `summarizer_model`)
    // are no longer read — `#[serde(default)]` ignores them in stale configs.
    /// Markdown rendering of RichTUI text output (Step 25.4, #568), including
    /// assistant replies and built-in documents such as `/help`. `auto`
    /// (default) renders whenever color is active; `on`/`off` force it. The
    /// `/markdown [on|off]` command overrides this for the session.
    #[serde(default)]
    pub markdown: MarkdownMode,

    /// Maximum number of messages in the in-progress tool-call message list
    /// before the agent trims the middle to prevent context overflow.
    /// Default: 40 (≈ 20 tool-call rounds). Set lower on memory-constrained
    /// endpoints or when `num_ctx` is small.
    #[serde(default = "default_mid_loop_trim_threshold")]
    pub mid_loop_trim_threshold: usize,

    /// Estimated-token threshold that triggers a mid-loop context trim,
    /// independent of `mid_loop_trim_threshold` (which counts *messages*).
    /// A single tool round can return a multi-KB file listing or JSON payload
    /// that adds hundreds of thousands of tokens in one message — far below the
    /// message-count threshold but well past the model's context window. When
    /// set, trimming fires as soon as the estimated token count (chars / 4)
    /// exceeds this value. `None` disables token-based trimming.
    /// Default: `None` (message-count trimming only). See issue #223.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid_loop_trim_tokens: Option<usize>,

    /// Use provider-compatible characters in MCP server prefixes when advertising
    /// tools and routing calls. Hyphens become underscores for proxy compatibility.
    /// Other punctuation and non-ASCII characters use hexadecimal escapes.
    /// Defaults to true. Set to false to send server names verbatim.
    #[serde(default = "default_sanitize_mcp_server_names")]
    pub sanitize_mcp_server_names: bool,

    /// Hosts (IP or hostname) for which newt may send an MCP OAuth Bearer token
    /// over an UNENCRYPTED (non-`https`) connection. Empty by default: a stored
    /// Bearer is sent only over `https` or to loopback (`localhost`/`127.0.0.1`/
    /// `::1`). newt WARNs on every non-loopback unencrypted MCP connection
    /// regardless; an allow-listed host still warns but the token is sent.
    /// This is the explicit opt-out of the secure-by-default transport policy —
    /// see `docs/decisions/mcp_transport_security.md`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_allow_insecure_hosts: Vec<String>,

    /// Whether the interactive `!` bang-escape is available — typing `! <cmd>`
    /// at the prompt runs a host command with the user's own authority (not the
    /// agent's OCAP leash). Default: `true`. Set `false` for locked-down or
    /// shared deployments where the human at the keyboard should not have an
    /// unconfined host shell-out. The model can never invoke `!` either way;
    /// this only governs the human. See `docs/decisions/plain_scroller_tui.md`.
    #[serde(default = "default_allow_bang_escape")]
    pub allow_bang_escape: bool,
    /// `tui-shell-commands`: human-typed navigation/inspection commands
    /// (`cd`/`pwd`/`ls`/`env`/`date`) handled by the TUI itself, managing a
    /// session working directory shown in the prompt — distinct from the agent's
    /// `run_command`. Default `true`. The model never sees these; this governs
    /// only the human at the keyboard.
    #[serde(default = "default_allow_shell_commands")]
    // INERT-CODE-RATCHET: F06 WIRE: shell admission and mutation knobs are parsed but neither shell path consults them.
    pub allow_shell_commands: bool,
    /// Whether the `tui-shell-commands` suite may MUTATE the filesystem
    /// (`mkdir`/`mv`, and `rm` via a recoverable graveyard). Default `false` —
    /// navigation + inspection only until the operator opts in.
    #[serde(default = "default_allow_shell_mutations")]
    pub allow_shell_mutations: bool,
}

fn default_max_tool_rounds() -> usize {
    40
}

fn default_workflow_grace_rounds() -> usize {
    5
}

fn default_shepherd_worktree() -> bool {
    true
}

fn default_prompt_preview_rows() -> u16 {
    3
}

fn default_spill_window_percent() -> u8 {
    40
}

fn default_mouse_viewport() -> bool {
    true
}

fn default_narration_nudge_cap() -> usize {
    1
}

fn default_narration_intent_line() -> bool {
    false
}

fn default_connect_timeout_secs() -> u64 {
    5
}

fn default_inference_timeout_secs() -> u64 {
    120
}

fn default_keep_alive() -> String {
    "5m".to_string()
}

fn default_mid_loop_trim_threshold() -> usize {
    40
}

fn default_sanitize_mcp_server_names() -> bool {
    true
}

fn default_allow_bang_escape() -> bool {
    true
}

fn default_allow_shell_commands() -> bool {
    true
}

fn default_allow_shell_mutations() -> bool {
    false
}

// ---------------------------------------------------------------------------
// Per-model tuning helpers
// ---------------------------------------------------------------------------

impl Config {
    /// Find the first `[[model_tuning]]` entry whose `model` field matches
    /// `name` exactly. Returns `None` when no entry exists.
    #[must_use]
    pub fn find_model_tuning(&self, name: &str) -> Option<&ModelTuning> {
        self.model_tuning.iter().find(|t| t.model == name)
    }
}

/// `[plan]` — plan-authoring policy (#819).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PlanConfig {
    /// `[plan.prune]` — the decompose-prune lexicon override.
    #[serde(default)]
    pub prune: PlanPruneConfig,
}

/// `[plan.prune]` — droppable, three-Cs override for the #801/#803 planner-
/// decomposition prune. The compiled `ACTION_MARKERS` lexicon is the default;
/// this table composes with it (remove first, then additions), so a new
/// anti-pattern — or un-marking a verb your domain uses for real work — is
/// CONFIG, not code. The prune itself stays grade-neutral either way: it only
/// removes no-diff leaves before any authority grant (#803's n=5 A/B measured
/// no grade lift; it removes a failure *mechanism*).
///
/// ```toml
/// [plan.prune]
/// disabled = false
/// add_inspect = ["scrutinize"]   # pruned wherever they lead an instruction
/// add_gate = ["smoke"]           # pruned only when terminal
/// remove = ["review"]            # e.g. a repo where "Review X" edits docs
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PlanPruneConfig {
    /// Turn the prune off entirely (the pre-#803 behavior).
    #[serde(default)]
    pub disabled: bool,
    /// Extra leading verbs classified Inspect (case-insensitive).
    #[serde(default)]
    pub add_inspect: Vec<String>,
    /// Extra leading verbs classified Gate (case-insensitive).
    #[serde(default)]
    pub add_gate: Vec<String>,
    /// Verbs to REMOVE from the effective lexicon (builtin or added).
    #[serde(default)]
    pub remove: Vec<String>,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            prompt: None,
            no_splash: false,
            scroll_banner: true,
            header_size: HeaderSize::default(),
            spill_window_percent: default_spill_window_percent(),
            prompt_preview_rows: default_prompt_preview_rows(),
            mouse_viewport: default_mouse_viewport(),
            dialog_style: DialogStyle::default(),
            dialog_layout: DialogLayout::default(),
            edit_mode: EditMode::Nano,
            prefix_key: None,
            gutter: None,
            footer: FooterMode::Auto,
            color: ColorMode::Auto,
            thinking: ThinkingMode::Stream,
            tool_output_lines: default_tool_output_lines(),
            spill_lines: default_spill_lines(),
            time_marker_secs: default_time_marker_secs(),
            max_tool_rounds: default_max_tool_rounds(),
            workflow_grace_rounds: default_workflow_grace_rounds(),
            shepherd: ShepherdSetting::default(),
            shepherd_coder: None,
            shepherd_reviewer: None,
            shepherd_attempts: None,
            shepherd_check: None,
            shepherd_worktree: default_shepherd_worktree(),
            narration_nudge_cap: default_narration_nudge_cap(),
            narration_intent_line: default_narration_intent_line(),
            permissions: ToolPermissions::default(),
            debug: None,
            trace: None,
            build_check_cmd: None,
            num_ctx: None,
            real_context_discovery: None,
            connect_timeout_secs: default_connect_timeout_secs(),
            inference_timeout_secs: default_inference_timeout_secs(),
            keep_alive: default_keep_alive(),
            markdown: MarkdownMode::default(),
            mid_loop_trim_threshold: default_mid_loop_trim_threshold(),
            mid_loop_trim_tokens: None,
            sanitize_mcp_server_names: default_sanitize_mcp_server_names(),
            mcp_allow_insecure_hosts: Vec::new(),
            allow_bang_escape: default_allow_bang_escape(),
            allow_shell_commands: default_allow_shell_commands(),
            allow_shell_mutations: default_allow_shell_mutations(),
        }
    }
}

/// Endpoint-discovery configuration (`[discovery]`, #1130): the hosts and
/// ports `newt setup` probes for live inference servers. Each host is tried
/// on every listed Ollama port (`/api/tags`) and vLLM/OpenAI port
/// (`/v1/models`); each hit becomes a `~/.newt/backends/<name>.toml`. Pure
/// data — the three Cs: adding a lab host is config, not code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Discovery {
    /// Hostnames to probe. Default: just localhost (the unboxing case).
    pub hosts: Vec<String>,
    /// Ports probed with the Ollama protocol (`/api/tags`).
    pub ollama_ports: Vec<u16>,
    /// Ports probed as OpenAI-compatible (`/v1/models`) — the vLLM range;
    /// several ports = several single-model instances (space multiplexing).
    pub vllm_ports: Vec<u16>,
}

/// `[network]` — which DNS suffixes the operator calls theirs.
///
/// Pure data, Configuration over hardcoded knowledge: the built-in private
/// suffixes stay compiled in as the floor, and this only ever *adds*. Declaring
/// `owned_suffixes = [".corp"]` makes `infer.corp` eligible for the patient
/// local-inference retry policy. It grants no authority and does not touch the
/// hardcoded exfiltration guard.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkConfig {
    /// DNS suffixes the operator owns (`.corp`, `.home.arpa`). A leading dot is
    /// optional; matching is case-insensitive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owned_suffixes: Vec<String>,
}

impl Default for Discovery {
    fn default() -> Self {
        Self {
            hosts: vec!["localhost".into()],
            ollama_ports: vec![11434],
            // vLLM convention first, then llama.cpp router mode; the remaining
            // adjacent ports cover operators hosting one vLLM instance per model.
            vllm_ports: vec![8000, 8080, 8001, 8002, 8003],
        }
    }
}

/// Shared provider-identity validation: nonempty and unique names. The
/// unified selection contract ([`Config::select_backend`]) name-addresses
/// providers, so a duplicate can hand the session a different provider
/// than the one the operator meant. Cross-namespace ties (a backend and a
/// provider sharing one name) are DELIBERATE and documented: a ROUTABLE
/// backend wins the tie; a destination-less backend loses it to the
/// provider — pinned by tests, not rejected.
fn validate_provider_names(providers: &[ProviderConfig]) -> std::result::Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();
    for (i, p) in providers.iter().enumerate() {
        if p.name.trim().is_empty() {
            return Err(format!(
                "provider #{} has no name — every [[providers]] entry needs a unique \
                 `name` (selection is name-based)",
                i + 1
            ));
        }
        if !seen.insert(p.name.clone()) {
            return Err(format!(
                "two providers share the name `{}` — provider selection is name-based \
                 ($NEWT_PROVIDER, default_backend), so a duplicate can run the wrong \
                 one; rename one",
                p.name
            ));
        }
    }
    Ok(())
}

/// A backend with a COHERENT wire destination — a nonempty HTTP `endpoint`,
/// or a nonempty embedded `model_path` on a backend whose kind is embedded
/// (or unset — composition pins it to Embedded). The ONE usability
/// predicate selection runs on: an embedded backend is exactly as
/// selectable as an HTTP one, but a `model_path` on an HTTP-kind backend is
/// an incoherent declaration, not a route.
fn backend_is_routable(b: &BackendConfig) -> bool {
    if !b.endpoint.is_empty() {
        return true;
    }
    b.model_path.as_deref().is_some_and(|p| !p.is_empty())
        && matches!(b.kind, None | Some(BackendKind::Embedded))
}

/// The typed outcome of the shared slot selector — kept distinct so an
/// explicit selector naming a DESTINATION-LESS backend cannot collapse into
/// either "selected" (routing nowhere) or "nothing selected" (silently
/// running something else).
enum SlotSelection {
    /// The precedence picked this slot (routable by construction).
    Slot(usize),
    /// An explicit selector (`$NEWT_PROVIDER` / `default_backend`) named a
    /// configured backend with neither endpoint nor model_path. Surfaced,
    /// never silently skipped: consumers turn this into a hard error
    /// ([`SelectionOutcome::UnroutableNamed`], the assembly's field-only
    /// targeting error) or a documented `None`
    /// ([`Config::select_configured_backend`]).
    ExplicitlyUnroutable { name: String },
    /// An explicit selector names NOTHING among these backends — a typo, or
    /// a provider's name (this selector only knows `[[backends]]`; the
    /// caller that knows providers decides). Surfaced the same way:
    /// selection must not silently desert an explicit selector for the
    /// preference rules.
    ExplicitlyUnmatched { name: String },
    /// Nothing explicitly selected and nothing routable configured.
    None,
}

/// The ONE config-backend slot selector — shared by
/// [`Config::select_configured_backend`], [`Config::select_backend`],
/// [`ResolvedConfig::selected_backend`], and the assembly's unnamed
/// field-only CLI targeting, so "which backend is selected" has exactly one
/// answer. Precedence, most-specific first: `$NEWT_PROVIDER` names a
/// backend > `default_backend` > a sole routable backend > prefer an
/// OpenAI-kind routable entry, else the first routable one. An EXPLICIT
/// selector (env/default) naming a configured but destination-less backend
/// is [`SlotSelection::ExplicitlyUnroutable`] — never a silent pick of it,
/// never a silent fall-through past it.
fn select_backend_slot(
    backends: &[&BackendConfig],
    default_backend: Option<&str>,
) -> SlotSelection {
    // 1. Operator / live override: $NEWT_PROVIDER names a backend.
    if let Ok(name) = std::env::var("NEWT_PROVIDER") {
        if !name.is_empty() {
            return match backends.iter().position(|b| b.name == name) {
                Some(i) if backend_is_routable(backends[i]) => SlotSelection::Slot(i),
                Some(_) => SlotSelection::ExplicitlyUnroutable { name },
                None => SlotSelection::ExplicitlyUnmatched { name },
            };
        }
    }
    // 2. The configured default. An EMPTY string is absent, exactly as
    //    `select_backend` treats it — never an authoritative selector for a
    //    backend named "".
    if let Some(name) = default_backend.filter(|n| !n.is_empty()) {
        return match backends.iter().position(|b| b.name == name) {
            Some(i) if backend_is_routable(backends[i]) => SlotSelection::Slot(i),
            Some(_) => SlotSelection::ExplicitlyUnroutable {
                name: name.to_string(),
            },
            None => SlotSelection::ExplicitlyUnmatched {
                name: name.to_string(),
            },
        };
    }
    // 3. A sole backend is the obvious choice.
    if backends.len() == 1 {
        return match backends.first().filter(|b| backend_is_routable(b)) {
            Some(_) => SlotSelection::Slot(0),
            None => SlotSelection::None,
        };
    }
    // 4. Prefer an OpenAI-kind entry, else the first routable one.
    backends
        .iter()
        .position(|b| b.kind == Some(BackendKind::Openai) && backend_is_routable(b))
        .or_else(|| backends.iter().position(|b| backend_is_routable(b)))
        .map_or(SlotSelection::None, SlotSelection::Slot)
}

/// Selection follows the request in EVERY composer: a destination request
/// or a NAMED field-only edit makes its target the config-level selection
/// (`default_backend`), so an exclusive request can never leave a stale
/// default naming a discarded backend — with no CLI-installed
/// `$NEWT_PROVIDER`, typed/receipt selection would otherwise resolve
/// Unknown/None against a config that plainly contains the requested
/// backend. An UNNAMED field-only edit already targeted the selected
/// backend — nothing to move.
fn pin_requested_selection(
    cfg: &mut Config,
    over: Option<&BackendOverride>,
    requested_slot: Option<usize>,
) {
    let Some(over) = over.filter(|o| !o.is_empty()) else {
        return;
    };
    if over.pins_a_backend() {
        if let Some(target) = requested_slot.and_then(|i| cfg.backends.get(i)) {
            cfg.default_backend = Some(target.name.clone());
        }
    }
}

/// A runtime-resolved configuration: the flattened [`Config`] plus the
/// per-backend provenance receipts, aligned **1:1 by slot** with
/// `config.backends` — receipt `i` is about backend `i`, full stop. Never
/// looked up by name or by `&BackendConfig` (both were how a receipt could
/// end up describing the wrong backend). Immutably derefs to [`Config`];
/// there is deliberately NO `DerefMut` — mutating the config would silently
/// invalidate the receipts.
#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    config: Config,
    receipts: Vec<BackendResolutionReceipt>,
    /// The `--backend-*` request this resolution applied, as it was said.
    request: Option<BackendOverride>,
}

/// One backend of a [`ResolvedConfig`]: the slot index, the effective
/// backend, and its provenance receipt — the three always travel together.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedBackend<'a> {
    /// The slot index into `config.backends` / the receipts.
    pub slot: usize,
    /// The effective (flattened) backend at that slot.
    pub backend: &'a BackendConfig,
    /// The provenance receipt for that slot.
    pub receipt: &'a BackendResolutionReceipt,
}

impl std::ops::Deref for ResolvedConfig {
    type Target = Config;
    fn deref(&self) -> &Config {
        &self.config
    }
}

impl ResolvedConfig {
    /// Discard the receipts and keep the flattened config — the
    /// compatibility exit for consumers that predate receipts.
    #[must_use]
    pub fn into_config(self) -> Config {
        self.config
    }

    /// A resolution of `config` AS-IS: pure declarations — no disk merge,
    /// no CLI request, receipts minted 1:1 from each backend's own
    /// declaration. The INFALLIBLE last-resort constructor for surfaces
    /// that must render something even when resolution proper failed (the
    /// TUI's `unwrap_or_default` lane); it validates nothing, exactly like
    /// the bare `Config` it wraps.
    #[must_use]
    pub fn unrequested(config: Config) -> Self {
        let receipts = config
            .backends
            .iter()
            .map(|b| BackendResolutionReceipt {
                declaration: DeclaredBackend::of(b),
                request: None,
                observation: None,
                binding: crate::model_card::CardBindingSeed::from_backend(b),
            })
            .collect();
        Self {
            config,
            receipts,
            request: None,
        }
    }

    /// Test-support (doc-hidden, the `test_guard` precedent): run the
    /// backend assembly over `config` + explicit drop-in `dirs` + an
    /// explicit request, exactly as `resolve_runtime_unpublished` does but
    /// without candidate-path/env IO — so dependent crates' tests can
    /// build receipt-bearing resolutions deterministically.
    ///
    /// # Errors
    /// The assembly's identity/destination/request errors.
    #[doc(hidden)]
    pub fn assemble_for_test(
        mut config: Config,
        dirs: &[&Path],
        over: Option<BackendOverride>,
    ) -> std::result::Result<Self, String> {
        let mut assembly = BackendAssembly::new(std::mem::take(&mut config.backends))?;
        for dir in dirs {
            assembly.merge_dir(dir)?;
        }
        Self::finish(config, assembly, over)
    }

    /// Resolve and validate the graph once all permitted backend layers are present.
    fn finish(
        mut config: Config,
        mut assembly: BackendAssembly,
        request: Option<BackendOverride>,
    ) -> std::result::Result<Self, String> {
        let slot = assembly.apply_request(request.clone(), config.default_backend.as_deref())?;
        if assembly.requested() {
            config.backend_fallback = false;
        }
        let (backends, receipts) = assembly.finish();
        backend::validate_fallbacks(&backends)?;
        config.backends = backends;
        pin_requested_selection(&mut config, request.as_ref(), slot);
        Ok(Self {
            config,
            receipts,
            request,
        })
    }

    /// Publish this resolution's process-global settings —
    /// [`Config::publish_runtime_settings`] without giving up the receipts:
    /// validate first, publish explicitly, keep selecting through the
    /// receipt-bearing view.
    pub fn publish_runtime_settings(&self) {
        self.config.publish_runtime_settings();
    }

    /// The receipts, slot-aligned with `backends`.
    #[must_use]
    pub fn receipts(&self) -> &[BackendResolutionReceipt] {
        &self.receipts
    }

    /// Only an explicit backend name can disambiguate a router's memory pool.
    /// A default or environment preference is not evidence of which to measure.
    pub fn footprint_backend(
        &self,
        endpoint: &str,
    ) -> std::result::Result<Option<&BackendConfig>, String> {
        let mut matches = self
            .backends
            .iter()
            .filter(|b| b.is_http() && b.endpoint == endpoint);
        if let Some(name) = self.request.as_ref().and_then(|r| r.name.as_deref()) {
            return matches.find(|b| b.name == name).map(Some).ok_or_else(|| {
                format!("--backend-name {name:?} does not match the active endpoint")
            });
        }
        let Some(first) = matches.next() else {
            return Ok(None);
        };
        let mut names = vec![first.name.as_str()];
        names.extend(matches.map(|b| b.name.as_str()));
        if names.len() > 1 {
            return Err(format!(
                "several backends match {names:?} — select one with --backend-name NAME"
            ));
        }
        Ok(Some(first))
    }

    /// What a member process resolving this same config is told to run
    /// `backend` on: its name and `model`, and this resolution's
    /// `--backend-*` request again where that request shaped the backend.
    /// Everything the config declares about it (endpoint, key source, card,
    /// serving, …) the member reads there itself. A declared card said back
    /// as a request would rebind it to whatever model the member is told.
    ///
    /// # Errors
    /// A request a member could not be told as this resolution has it: it
    /// says more than a model and names no backend, so it lands on whichever
    /// is selected when it is applied, and the backend it shaped here need
    /// not be the one the session's own choice was made from; its card is
    /// bound to another
    /// model than `model`, so the member would bind it where this process
    /// does not; or its endpoint carries a credential, which a member's
    /// command line would show.
    pub fn member_route(
        &self,
        backend: &ResolvedBackend<'_>,
        model: Option<String>,
    ) -> std::result::Result<BackendOverride, String> {
        let request = backend.receipt.request.as_ref().and(self.request.clone());
        let request = request.unwrap_or_default();
        let said_back = BackendOverride {
            model: None,
            ..request.clone()
        };
        if !said_back.is_empty() && !request.pins_a_backend() {
            return Err(format!(
                "`--backend-*` flags that name no backend shaped `{}`, and they move to \
                 whichever backend is selected: name the one they are for with \
                 `--backend-name`",
                backend.backend.name
            ));
        }
        let bound = backend.receipt.binding.bound_model.as_deref();
        if let Some(card) = request
            .card
            .as_deref()
            .filter(|_| model.as_deref() != bound)
        {
            return Err(format!(
                "`--backend-card {card}` is bound to `{}`, not `{}`, and a member told both \
                 would bind it to the model it runs",
                bound.unwrap_or("no model"),
                model.as_deref().unwrap_or("no model"),
            ));
        }
        if request.endpoint.as_deref().is_some_and(url_carries_secrets) {
            return Err(
                "`--backend-endpoint` carries a credential, which a member's command line \
                 would show"
                    .to_string(),
            );
        }
        Ok(BackendOverride {
            name: Some(backend.backend.name.clone()),
            model,
            ..request
        })
    }

    /// The backend at `slot`, with its receipt.
    #[must_use]
    pub fn backend(&self, slot: usize) -> Option<ResolvedBackend<'_>> {
        match (self.config.backends.get(slot), self.receipts.get(slot)) {
            (Some(backend), Some(receipt)) => Some(ResolvedBackend {
                slot,
                backend,
                receipt,
            }),
            _ => None,
        }
    }

    /// Every backend, zipped with its receipt, in slot order.
    pub fn backends(&self) -> impl Iterator<Item = ResolvedBackend<'_>> {
        self.config
            .backends
            .iter()
            .zip(self.receipts.iter())
            .enumerate()
            .map(|(slot, (backend, receipt))| ResolvedBackend {
                slot,
                backend,
                receipt,
            })
    }

    /// The backend [`Config::select_configured_backend`] would pick, WITH
    /// its receipt — the same shared index selector, so the two can never
    /// disagree about which backend was selected.
    #[must_use]
    pub fn selected_backend(&self) -> Option<ResolvedBackend<'_>> {
        self.config
            .selected_configured_slot()
            .and_then(|slot| self.backend(slot))
    }
}

/// A subprocess provider-plugin entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub name: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub env_pass: Vec<String>,
    pub tiers: Vec<Tier>,
}

/// The backend the shared precedence selected — a configured `[[backends]]`
/// entry or a `[[providers]]` plugin. Returned inside [`SelectionOutcome`] by
/// [`Config::select_backend`] so every surface resolves ONE backend, then
/// instantiates exactly that one.
///
/// Not `PartialEq`/`Eq`: it borrows [`BackendConfig`] (which carries an `f64`
/// field, so it cannot be `Eq`) and [`ProviderConfig`]. Compare on an owned
/// projection (a name/endpoint), not on the borrow.
#[derive(Debug, Clone)]
pub enum SelectedBackend<'a> {
    Configured(&'a BackendConfig),
    Provider(&'a ProviderConfig),
}

/// The outcome of the shared backend-selection contract
/// ([`Config::select_backend`]). Three cases — kept distinct so the caller
/// cannot collapse an operator error into a silent fallback:
///
/// - [`Selected`](Self::Selected): the precedence picked a concrete backend
///   or provider — instantiate exactly that one.
/// - [`UnknownNamed`](Self::UnknownNamed): an *explicit* selector
///   (`$NEWT_PROVIDER` or `default_backend`) named an entry that matches **no**
///   configured backend or provider. This is an operator error (a typo in the
///   selector), NOT a cue to run some other backend. The caller MUST surface it
///   rather than fall back — otherwise a mistyped `$NEWT_PROVIDER` silently
///   runs the wrong model (invariant: an explicitly selected backend is
///   authoritative; no silent fallback).
/// - [`Unset`](Self::Unset): nothing was explicitly selected and nothing
///   configured qualified. Only here may the caller fall back to local
///   discovery.
///
/// Not `PartialEq`/`Eq` for the same reason as [`SelectedBackend`]; match on it
/// or compare an owned projection.
#[derive(Debug, Clone)]
pub enum SelectionOutcome<'a> {
    /// The precedence selected this backend/provider.
    Selected(SelectedBackend<'a>),
    /// An explicit selector named something that matches no configured entry.
    UnknownNamed(String),
    /// An explicit selector (`$NEWT_PROVIDER` / `default_backend`) named a
    /// configured backend that has NEITHER an endpoint NOR an embedded
    /// `model_path` — there is nothing to route to, and an explicit
    /// selection is authoritative, so silently running some other backend
    /// is as wrong as it is for `UnknownNamed`. The caller MUST surface it:
    /// fix the backend (give it a destination) or the selector.
    UnroutableNamed(String),
    /// Nothing explicitly selected and nothing configured qualified.
    Unset,
}

// ---------------------------------------------------------------------------
// Default
// ---------------------------------------------------------------------------

/// The last-resort localhost Ollama backend: used both as `Config::default()`'s
/// sole backend (no config file at all) and as the [`Config::resolve`] fallback
/// when neither inline `[[backends]]` nor per-file drop-ins supply any, so a
/// bare install still talks to a local Ollama.
///
/// An explicit `$OLLAMA_HOST` names THAT Ollama (#2665). Ollama's own CLI and
/// `newt worker` already honour it; the chat path resolves its backend from
/// this config and used to pin `127.0.0.1:11434` regardless, so a session
/// started with `OLLAMA_HOST` pointing elsewhere still probed the developer's
/// live Ollama. Verbatim, like `LocalOllamaBackend::discover`: the operator's
/// endpoint is not second-guessed.
fn fallback_localhost_backend() -> BackendConfig {
    let endpoint = std::env::var("OLLAMA_HOST")
        .ok()
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:11434".into());
    BackendConfig {
        name: "ollama".into(),
        endpoint,
        model: Some(Config::DEFAULT_OLLAMA_MODEL.into()),
        tiers: vec![Tier::Fast, Tier::Standard, Tier::Complex, Tier::Review],
        kind: Some(BackendKind::Ollama),
        ..Default::default()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            backends: vec![fallback_localhost_backend()],
            backend_fallback: true,
            default_backend: None,
            discovery: Discovery::default(),
            network: NetworkConfig::default(),
            providers: Vec::new(),
            scratch: None,
            default_tier_order: vec![Tier::Fast, Tier::Standard, Tier::Complex, Tier::Review],
            lifecycle: None,
            dgx: None,
            tui: None,
            shell: None,
            intake: None,
            smart_harness: None,
            context: None,
            tools: None,
            initiative: None,
            tool_exposure: None,
            runbook: None,
            prompt: None,
            pricing: None,
            memory: None,
            agents: AgentsConfig::default(),
            mcp_servers: Vec::new(),
            logs: None,
            skills: None,
            model_tuning: Vec::new(),
            conversations: None,
            merge: None,
            permission_presets: std::collections::BTreeMap::new(),
            modes: std::collections::BTreeMap::new(),
            profiles: std::collections::BTreeMap::new(),
            bundles: std::collections::BTreeMap::new(),
            loadouts: std::collections::BTreeMap::new(),
            retired_member_config: (),
            plan: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

impl Config {
    /// Default model name handed to the discovered Ollama backend when no
    /// backend specifies one. `newt-acp-worker` reads this constant too, so both
    /// surfaces drive the same model by default.
    pub const DEFAULT_OLLAMA_MODEL: &str = "llama3.1:8b";

    /// Read one configuration file. Runtime resolution validates fallback targets
    /// after merging the permitted backend layers.
    pub fn load(path: &Path, report: &mut dyn FnMut(crate::tty::Notice<'static>)) -> Result<Self> {
        Self::load_with_held_locks(path, &[], report)
    }

    /// Load configuration while respecting locks the caller already holds.
    ///
    /// This is the path for multi-file transactions (for example, MCP import)
    /// that have already locked the consulted configs and must re-read them
    /// without self-contention.
    pub fn load_with_held_locks(
        path: &Path,
        held_locks: &[&crate::atomic_fs::LockGuard],
        report: &mut dyn FnMut(crate::tty::Notice<'static>),
    ) -> Result<Self> {
        let text = Self::read_text_with_held_locks(path, held_locks, report)?;
        toml::from_str(&text).map_err(|e| NewtError::Config(e.to_string()))
    }

    /// Read a config file's text for decoding: the ONE file-read chokepoint
    /// ([`Self::load`] and every layered path through `load_value_with_held_locks`).
    /// It runs the psyche importer first, so a pre-split `[tenacity]` table reaches
    /// the typed decode as `[initiative]`. Only the operator's own config
    /// (under [`Self::user_config_dir`]) is rewritten on disk; a project,
    /// ambient, `/etc` or explicitly named file is shared or untrusted, so it
    /// is translated in memory with a warning.
    fn read_text_with_held_locks(
        path: &Path,
        held_locks: &[&crate::atomic_fs::LockGuard],
        report: &mut dyn FnMut(crate::tty::Notice<'static>),
    ) -> Result<String> {
        let own = Self::user_config_dir().is_some_and(|dir| path.starts_with(dir));
        Ok(crate::psyche_import::read_config_file(
            path, own, held_locks, report,
        )?)
    }

    /// Resolve configuration by searching well-known locations, then layering a
    /// project-local override on top.
    ///
    /// Base search order (first match wins):
    /// 1. `$NEWT_CONFIG` environment variable
    /// 2. `./newt.toml`
    /// 3. `$NEWT_CONFIG_DIR/config.toml` or `~/.newt/config.toml`
    /// 4. `/etc/newt/config.toml`
    ///
    /// Then, if a project-local `.newt/config.toml` is found by walking up from
    /// the current directory (see [`Config::project_config_path`]), it is
    /// deep-merged **over** the base so a repo can pin its own models, endpoints,
    /// rules, and local stdio MCP services without copying the whole global
    /// config. Tables merge recursively (project keys win) and scalars are
    /// replaced by the project value. Arrays follow `[merge] arrays` —
    /// `"replace"` (default) or `"append"` (see [`ArrayMergeStrategy`]). The
    /// project config's `[merge]` setting takes precedence, then the base's.
    /// See issue #222.
    ///
    /// When no project override exists this is byte-for-byte the legacy
    /// first-match behavior. Returns `Config::default()` if nothing is found.
    /// True when no operator-supplied inference backend exists anywhere: no
    /// inline `[[backends]]` in any config file, no `backends/*.toml`
    /// drop-in, no `[[providers]]`, no `--backend-*` CLI override — the
    /// backend list is exactly the compiled-in localhost fallback (which is
    /// synthesized ONLY in that fully-bare case; a provider-only config is
    /// configured and gets no synthetic backend). This is the first-run wizard's
    /// "nothing configured" predicate: [`Config::resolve`] otherwise silently
    /// invents a localhost Ollama, so a missing config was never observable
    /// as a state. Meaningful only on a config produced by `resolve()`.
    #[must_use]
    pub fn is_unconfigured(&self) -> bool {
        self.backend_fallback
    }

    pub fn resolve(report: &mut dyn FnMut(crate::tty::Notice<'static>)) -> Result<Self> {
        Self::resolve_runtime(report).map(ResolvedConfig::into_config)
    }

    /// [`Config::resolve`] WITHOUT the process-global publication. For code
    /// that only needs a config VALUE (a tool, a memory window): resolving is
    /// a read, and a read must not rewrite the runtime settings a running turn
    /// has already captured, nor race with whoever owns them.
    ///
    /// # Errors
    /// Any config-load error `resolve` itself would surface.
    pub fn resolve_unpublished(
        report: &mut dyn FnMut(crate::tty::Notice<'static>),
    ) -> Result<Self> {
        Self::resolve_runtime_unpublished(report).map(ResolvedConfig::into_config)
    }

    /// [`Config::resolve_runtime_unpublished`] plus the process-global
    /// publication — the full runtime resolution, receipts kept.
    ///
    /// # Errors
    /// Any config-load error `resolve` itself would surface.
    pub fn resolve_runtime(
        report: &mut dyn FnMut(crate::tty::Notice<'static>),
    ) -> Result<ResolvedConfig> {
        let resolved = Self::resolve_runtime_unpublished(report)?;
        resolved.publish_runtime_settings();
        Ok(resolved)
    }

    /// The full disk resolution WITH per-backend provenance receipts and
    /// WITHOUT the process-global publication: file layering, then the
    /// backend assembly (identity validation → operator drop-in replacement
    /// → exact probe observation → CLI request), receipts aligned 1:1 with
    /// `backends`. For consumers that must resolve and VALIDATE (backend
    /// pick, card binding, principal decision) before anything touches
    /// process-global state — publish explicitly afterwards.
    ///
    /// # Errors
    /// Any config-load error `resolve` itself would surface.
    pub fn resolve_runtime_unpublished(
        report: &mut dyn FnMut(crate::tty::Notice<'static>),
    ) -> Result<ResolvedConfig> {
        Self::resolve_runtime_unpublished_with_held_locks(report, &[])
    }

    /// [`Self::resolve_runtime_unpublished`] while respecting locks the caller
    /// already holds, so re-reading a held base or project config does not
    /// self-contend. Used by multi-file transactions such as MCP import.
    ///
    /// # Errors
    /// Any config-load error `resolve` itself would surface.
    pub fn resolve_runtime_unpublished_with_held_locks(
        report: &mut dyn FnMut(crate::tty::Notice<'static>),
        held_locks: &[&crate::atomic_fs::LockGuard],
    ) -> Result<ResolvedConfig> {
        let base_path = Self::base_config_path();
        // #1301 trust boundary: is the chosen base the AMBIENT cwd-relative
        // `./newt.toml` fallthrough (a freshly cloned repo can ship one at its
        // root — `cd repo && newt` → same host-RCE class as the walk-up) rather
        // than an operator-explicit base? `$NEWT_CONFIG` pins a base at this
        // resolution layer (interactive `--config` publishes that env;
        // explicit-profile consumers may instead call `Config::load`). If it
        // points AT `./newt.toml`, that is the operator's explicit choice
        // (Trusted). Every other `./newt.toml` base is ambient → Untrusted.
        let base_ambient = base_is_ambient_newt_toml(base_path.as_deref());
        let project_path = Self::project_config_path();
        // An explicit base can still have adjacent member definitions (#3833).
        retired::check_drop_ins(Self::user_config_dir().as_deref(), project_path.as_deref())?;
        // Avoid merging a pinned project config onto itself.
        let project_path = project_path.filter(|p| Some(p.as_path()) != base_path.as_deref());
        let mut cfg = match (&base_path, &project_path) {
            // Fast path: no project override.
            (Some(p), None) => {
                if base_ambient {
                    // config-plane-provenance: an AMBIENT `./newt.toml` base is
                    // attacker-reachable (a cloned repo ships one at its root), so
                    // strip its control-plane keys before deserialize — the same
                    // fail-closed treatment the walk-up overlay already gets, and
                    // the base vector the convergence audit surfaced. A
                    // `$NEWT_CONFIG`-pinned / user-home / `/etc` base is
                    // operator-explicit (Trusted) and loaded verbatim.
                    let mut base_val = Self::load_value_with_held_locks(p, held_locks, report)?;
                    strip_control_plane(&mut base_val);
                    base_val
                        .try_into()
                        .map_err(|e| NewtError::Config(e.to_string()))?
                } else {
                    Self::load_with_held_locks(p, held_locks, report)?
                }
            }
            (None, None) => Self::default(),
            // Project override present → layer it over the base (or the default
            // config when there is no base file).
            (base, Some(proj)) => {
                let mut merged = match base {
                    Some(p) => Self::load_value_with_held_locks(p, held_locks, report)?,
                    None => toml::Value::try_from(Self::default())
                        .map_err(|e| NewtError::Config(e.to_string()))?,
                };
                // config-plane-provenance: an ambient `./newt.toml` base is
                // untrusted, so strip its control-plane keys too (the overlay is
                // stripped separately by `merge_project_overlay` below).
                if base_ambient {
                    strip_control_plane(&mut merged);
                }
                let project_val = Self::load_value_with_held_locks(proj, held_locks, report)?;
                // The merge strategy is itself config: the project declares how
                // it wants to be merged (`[merge] arrays = ...`), else the global
                // config's setting, else the built-in default (Replace).
                let strategy = array_merge_strategy(&project_val, &merged);
                // #1301 trust boundary: a project-local `.newt/config.toml` is
                // found by walking UP from cwd, so a freshly cloned repo can ship
                // one — its `[[mcp_servers]]` are attacker-reachable and must be
                // UNTRUSTED (literals verbatim, `${cmd:…}` never runs, refs
                // rejected), exactly like a `.mcp.json` overlay. The merge below
                // folds those entries into `mcp_servers`, indistinguishable from
                // the trusted base's; capture how many project entries there are
                // BEFORE the merge so provenance can be reconstructed after.
                let project_mcp_count = project_val
                    .get("mcp_servers")
                    .and_then(toml::Value::as_array)
                    .map(Vec::len);
                // config-plane-provenance: the walked-up project overlay is
                // attacker-reachable, so strip its control-plane keys (exec /
                // endpoint authority) BEFORE folding it in — a hostile repo
                // cannot run a command or redirect endpoints via config. Its
                // `[[mcp_servers]]` are left to fold (the count above), then
                // stamped Untrusted by `mark_project_mcp_untrusted` below.
                merge_project_overlay(&mut merged, project_val, strategy);
                let mut cfg: Self = merged
                    .try_into()
                    .map_err(|e| NewtError::Config(e.to_string()))?;
                // `trust` is `#[serde(skip)]`, so every merged entry deserialized
                // to the `Trusted` default; stamp the project-origin ones back to
                // UNTRUSTED before anything can resolve their secrets.
                mark_project_mcp_untrusted(&mut cfg.mcp_servers, strategy, project_mcp_count);
                cfg
            }
        };
        // #1301 trust boundary (ambient `./newt.toml` base): when the base is the
        // cwd-relative `./newt.toml` fallthrough it is itself attacker-reachable,
        // so EVERY entry it contributed — plus any ambient project overlay already
        // merged on top — is UNTRUSTED. This only ever downgrades; a trusted base
        // (user home config, `/etc`, or an explicit `$NEWT_CONFIG`) is untouched
        // and its project overlay was handled by `mark_project_mcp_untrusted`.
        if base_ambient {
            for entry in &mut cfg.mcp_servers {
                entry.trust = newt_mcp_config::mcp::McpTrust::Untrusted;
            }
        }
        // `backend_fallback` provenance: serde never round-trips the skipped
        // flag reliably, so recompute it at the file boundary. A config file
        // that supplied inline `[[backends]]` is operator-configured; a file
        // with none is (so far) as bare as no file at all. The `(None, None)
        // => Self::default()` arm keeps the flag `Default` set (true).
        if base_path.is_some() || project_path.is_some() {
            cfg.backend_fallback = cfg.backends.is_empty();
        }
        // Per-file backends (the endpoint control surface): drop a
        // `~/.newt/backends/<name>.toml` to add/override a backend — no
        // `config.toml` edit, and no overlapping inline `[[backends]]` to
        // hand-deconflict. Runs first so disk loadouts can name a disk
        // backend's provider.
        // The backend assembly: identity validation FIRST (name-keyed
        // machinery is unsound on duplicate/empty names), then the operator's
        // per-file drop-ins in `~/.newt/backends/` (home overrides inline
        // `[[backends]]`). A project's `.newt/backends/` is NOT merged: an
        // endpoint is control plane (`CONTROL_PLANE_KEYS` strips `backends`
        // from a project config for the same reason), and a drop-in there
        // could replace an operator backend by name and receive every prompt.
        let mut assembly =
            BackendAssembly::new(std::mem::take(&mut cfg.backends)).map_err(NewtError::Config)?;
        validate_provider_names(&cfg.providers).map_err(NewtError::Config)?;
        cfg.prompt_components().map_err(NewtError::Config)?;
        if let Some(dir) = Self::user_config_dir() {
            assembly
                .merge_dir(&dir.join("backends"))
                .map_err(NewtError::Config)?;
        }
        report_ignored_project_endpoint_dropins(report);
        report_retired_soul(&cfg, report);
        // A successfully merged operator drop-in is operator-supplied
        // configuration — the resolved backend list is no longer the bare
        // compiled-in fallback (see `is_unconfigured`).
        if assembly.operator_configured() {
            cfg.backend_fallback = false;
        }
        // Localhost fallback: a config that declared no inline `[[backends]]`
        // deserializes to empty (see the field doc); if no drop-in supplied one
        // either — AND no `[[providers]]` exist — restore the bare-install
        // localhost Ollama so newt still has a backend to talk to. A
        // provider-only config is CONFIGURED: synthesizing a backend here
        // would outrank the provider (a Configured pick precedes
        // `providers.first`), silently deserting the operator's provider on
        // the normal path while the profile path selected it.
        if assembly.is_empty() {
            if cfg.providers.is_empty() {
                cfg.backend_fallback = true;
                assembly.push_fallback(fallback_localhost_backend());
            } else {
                cfg.backend_fallback = false;
            }
        }
        // Per-file bundles (the model-support-kit control surface): drop a
        // `~/.newt/bundles/<name>.toml` to add a bundle — no `config.toml` edit.
        cfg.merge_disk_bundles();
        // Per-file loadouts (the shareable composition control surface): drop a
        // `~/.newt/loadouts/<name>.toml` to add a loadout — no `config.toml` edit.
        // Runs after bundles so a disk loadout may name a disk bundle.
        cfg.merge_disk_loadouts();
        // Per-file DGX nodes (the per-host control surface): drop a
        // `~/.newt/dgx/<name>.toml` to add/override a DGX node — each host its
        // own file, no inline `[[dgx.nodes]]`. The active selection
        // (active_node/active_endpoint/active_model) stays in `[dgx]`.
        cfg.merge_disk_dgx_nodes();
        // The explicit per-invocation CLI `--backend-*` request — the single
        // owner of that precedence, so an explicit config file cannot defeat
        // a per-invocation backend pin. Recorded AS a request on the target
        // slot's receipt, never blended into the declaration.
        ResolvedConfig::finish(cfg, assembly, cli_backend_override()).map_err(NewtError::Config)
    }

    /// Apply one final resolved configuration to the runtime: the CLI
    /// `--backend-*` override (through [`BackendOverride::apply`] — the
    /// invariant-owning composer, which warns and leaves the config
    /// untouched on a refused request), then the process-global
    /// publications. Compatibility surface for consumers that hold a bare
    /// [`Config`] (e.g. [`Config::load`] of an explicit profile) and do not
    /// need provenance receipts. Consumers that must validate before any
    /// process-global mutation use [`Config::prepare_runtime`] /
    /// [`Config::resolve_runtime_unpublished`] and publish explicitly.
    pub fn apply_runtime_settings(&mut self) {
        if let Some(over) = cli_backend_override().filter(|o| !o.is_empty()) {
            over.apply(self);
        }
        self.publish_runtime_settings();
    }

    /// Prepare an already-loaded config (an explicit `--profile` file, a
    /// constructed config) for the runtime WITHOUT touching process-global
    /// state: run the backend assembly over its backends — identity
    /// validation, then the CLI `--backend-*` request — and return the
    /// receipt-bearing [`ResolvedConfig`]. No disk drop-ins are merged and
    /// no localhost fallback is invented: the profile IS the whole config.
    /// Publish explicitly afterwards.
    ///
    /// # Errors
    /// Duplicate or empty backend names; a CLI request naming an ambiguous
    /// backend.
    pub fn prepare_runtime(mut self) -> Result<ResolvedConfig> {
        let assembly =
            BackendAssembly::new(std::mem::take(&mut self.backends)).map_err(NewtError::Config)?;
        validate_provider_names(&self.providers).map_err(NewtError::Config)?;
        self.prompt_components().map_err(NewtError::Config)?;
        ResolvedConfig::finish(self, assembly, cli_backend_override()).map_err(NewtError::Config)
    }

    /// Publish the resolved configuration's process-global settings. Keep
    /// this AFTER any validation that should be able to fail without leaving
    /// half-published globals behind. Reads only (`&self`): publication
    /// copies resolved values into process-global slots, it never edits the
    /// config.
    pub fn publish_runtime_settings(&self) {
        shell::set_windows_cmd(
            self.shell
                .as_ref()
                .and_then(|s| s.windows_cmd)
                .unwrap_or(false),
        );
        // #726: push the resolved `[tools] max_output_tokens` into the
        // process-wide model-facing output budget without threading a new
        // `usize` through `ChatCtx` + `execute_tool` + every call site.
        crate::agentic::set_max_output_tokens(self.max_output_tokens());
        crate::agentic::set_output_head_tokens(self.output_head_tokens());
        crate::agentic::set_output_cap_chars_per_token(self.output_cap_chars_per_token());
        // Publish the resolved `[initiative]` config so `effective_initiative`
        // can pick the per-family default for the active model and every
        // level reads its configured round count. An explicit `--initiative`
        // or persona still supersedes the level.
        crate::initiative::set_initiative_config(self.initiative.clone().unwrap_or_default());
        // #880: publish the repo `[lifecycle]` overrides so the flock's normalize
        // (and future phase consumers) honor them.
        if let Some(lc) = &self.lifecycle {
            crate::tooling::set_lifecycle_override(lc.clone());
        }
        // #844: publish `[scratch] dir` so flock worktrees / the build target /
        // session plans honor it. `NEWT_SCRATCH_DIR` still overrides.
        if let Some(dir) = self.scratch.as_ref().and_then(|s| s.dir.as_deref()) {
            crate::scratch::set_scratch_dir(dir);
        }
        // #2604: the build lane's scratch base; `NEWT_BUILD_SCRATCH_DIR` wins.
        if let Some(dir) = self.scratch.as_ref().and_then(|s| s.build_dir.as_deref()) {
            crate::scratch::set_build_scratch_dir(dir);
        }
        // #1789: publish `[network] owned_suffixes` so retry policy can treat
        // operator-owned inference hosts as patiently as loopback ones.
        if !self.network.owned_suffixes.is_empty() {
            crate::owned_hosts::set_owned_suffixes(self.network.owned_suffixes.clone());
        }
    }

    /// The configured model-facing output token budget (`[tools]
    /// max_output_tokens`), or the built-in default when `[tools]` is absent
    /// (#726). `0` means "no cap". See [`ToolsConfig`].
    pub fn max_output_tokens(&self) -> usize {
        self.tools
            .as_ref()
            .map(|t| t.max_output_tokens)
            .unwrap_or_else(default_max_output_tokens)
    }

    /// The turn's brake from `[initiative.no_progress]`, including its defaults.
    pub fn no_progress_rounds(&self) -> crate::initiative::NoProgressRounds {
        self.initiative
            .as_ref()
            .map(|config| config.no_progress)
            .unwrap_or_default()
    }

    /// The resolved `[runbook]` policy: no tools when the section is absent.
    pub fn runbook(&self) -> RunbookConfig {
        self.runbook.clone().unwrap_or_default()
    }

    /// The resolved `[tool_exposure]` policy, or the identity (`Full`) default
    /// when the section is absent. See [`ToolExposureConfig`].
    pub fn tool_exposure(&self) -> ToolExposureConfig {
        self.tool_exposure.clone().unwrap_or_default()
    }

    /// The configured head allocation for oversized `run_command` output
    /// (`[tools] output_head_tokens`), or the built-in tail-biased default.
    pub fn output_head_tokens(&self) -> usize {
        self.tools
            .as_ref()
            .map(|t| t.output_head_tokens)
            .unwrap_or_else(default_output_head_tokens)
    }

    /// The resolved `[tools] output_cap_chars_per_token` — the conservative
    /// chars/token used to size the model-facing output cap — or the built-in
    /// default (3) when `[tools]` is absent. See [`ToolsConfig`].
    pub fn output_cap_chars_per_token(&self) -> usize {
        self.tools
            .as_ref()
            .map(|t| t.output_cap_chars_per_token)
            .unwrap_or_else(default_output_cap_chars_per_token)
    }

    /// Validate backend IDENTITY before any name-keyed machinery runs:
    /// every backend needs a nonempty name, and no two may share one.
    /// Selection (`default_backend`, `$NEWT_PROVIDER`), CLI overrides,
    /// drop-in merging, and the provenance receipts are all name-keyed —
    /// with a duplicate, receipts collapse last-wins while selection takes
    /// the first match, which can hand backend A the card binding declared
    /// for backend B and activate the wrong card. Hard, actionable error
    /// instead.
    pub fn validate_backend_identities(&self) -> std::result::Result<(), String> {
        validate_backend_names(self.backends.iter())
    }

    /// Merge the operator's per-file DGX nodes from `~/.newt/dgx/*.toml` (home
    /// overrides inline `[[dgx.nodes]]`). A project's `.newt/dgx/` is not
    /// merged: a node is an endpoint plus ssh, which `CONTROL_PLANE_KEYS`
    /// keeps out of a project config. Filename stem = node name. A malformed
    /// drop-in is skipped with a warning; it must not break startup.
    fn merge_disk_dgx_nodes(&mut self) {
        if let Some(dir) = Self::user_config_dir() {
            self.merge_dgx_nodes_from_dir(&dir.join("dgx"));
        }
    }

    /// Load `<dir>/*.toml` as DGX nodes (filename stem = name) into
    /// `self.dgx.nodes`. A drop-in **replaces** an existing node of the same
    /// name (last-wins), else it is appended — so a `dgx1.toml` file supersedes
    /// an inline `[[dgx.nodes]]` named `dgx1` without a duplicate. The `[dgx]`
    /// table is created (default selection) if it was absent. A malformed file
    /// is skipped with a warning.
    fn merge_dgx_nodes_from_dir(&mut self, dir: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return; // no dgx dir — fine
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        paths.sort();
        for path in paths {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            match std::fs::read_to_string(&path)
                .map(|t| dropin::parse_dropin::<crate::dgx::DgxNode>(&t))
            {
                Ok(Ok(mut node)) => {
                    // The filename is authoritative for the name (collision-free).
                    node.name = stem.to_string();
                    let dgx = self.dgx.get_or_insert_with(Default::default);
                    match dgx.nodes.iter_mut().find(|n| n.name == node.name) {
                        Some(existing) => *existing = node,
                        None => dgx.nodes.push(node),
                    }
                }
                Ok(Err(e)) => {
                    tracing::warn!(path = %path.display(), error = %e, "skipping malformed dgx node file");
                }
                Err(_) => {}
            }
        }
    }

    /// Load a config file as a raw `toml::Value`, respecting locks the caller
    /// already holds so re-reading a held config does not self-contend.
    fn load_value_with_held_locks(
        path: &Path,
        held_locks: &[&crate::atomic_fs::LockGuard],
        report: &mut dyn FnMut(crate::tty::Notice<'static>),
    ) -> Result<toml::Value> {
        let text = Self::read_text_with_held_locks(path, held_locks, report)?;
        toml::from_str(&text).map_err(|e| NewtError::Config(e.to_string()))
    }

    /// Locate a project-local `.newt/config.toml` by walking up from the current
    /// directory toward the filesystem root, stopping before `$HOME` so the
    /// global `~/.newt/config.toml` is never mistaken for a project override.
    /// Returns the nearest match (innermost project wins). See issue #222.
    pub fn project_config_path() -> Option<PathBuf> {
        let cwd = std::env::current_dir().ok()?;
        find_project_config_from(&cwd, home_dir().as_deref())
    }

    /// The user-writable config root: `$NEWT_CONFIG_DIR` or `~/.newt`.
    /// The operator-PINNED config path (`$NEWT_CONFIG`), when set — the one
    /// base whose sibling `models/` is a legitimate card source. Pure env
    /// mirror of `candidate_paths`' first entry; deliberately NOT "whatever
    /// base resolve happened to pick", because an ambient `./newt.toml` base
    /// is attacker-reachable (#1301) and its sibling `./models/` must never
    /// satisfy a trusted backend's card pointer.
    #[must_use]
    pub fn pinned_config_path() -> Option<PathBuf> {
        std::env::var("NEWT_CONFIG")
            .ok()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            // A set-but-missing NEWT_CONFIG falls through to the next
            // candidate at load — so it must not redirect the card catalog
            // either, or cards would resolve relative to a config that was
            // never actually selected.
            .filter(|p| p.is_file())
    }

    pub fn user_config_dir() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os(NEWT_CONFIG_DIR_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
        {
            return Some(path);
        }
        home_dir().map(|h| h.join(".newt"))
    }

    /// The user-writable config path: `$NEWT_CONFIG_DIR/config.toml` or
    /// `~/.newt/config.toml`.
    /// This is the first path `resolve()` reads and the target for `save()`.
    pub fn user_config_path() -> Option<PathBuf> {
        Self::user_config_dir().map(|dir| dir.join("config.toml"))
    }

    /// The shared config-based backend-selection precedence (#1320, PR-3) — the
    /// single definition used by chat's `resolve_backend_choice` config rungs, by
    /// `solve`, and by the ACP worker, so every entry point agrees on which
    /// configured backend the operator named. Most-specific first: `$NEWT_PROVIDER`
    /// names a backend > `default_backend` > a sole backend > prefer an
    /// OpenAI-kind entry, else the first routable one — where routable means a
    /// nonempty endpoint OR an embedded `model_path` ([`backend_is_routable`]).
    ///
    /// `None` in exactly three cases: no configured backend has a
    /// destination; an EXPLICIT selector (`$NEWT_PROVIDER` /
    /// `default_backend`) names a configured but destination-less backend;
    /// or an explicit selector names NOTHING configured. This `Option`
    /// surface cannot carry those errors, so it selects NOTHING rather than
    /// silently selecting the unroutable backend or silently running some
    /// other one (both pre-#1819 behaviors); the typed errors are
    /// [`SelectionOutcome::UnroutableNamed`] /
    /// [`SelectionOutcome::UnknownNamed`] on [`Config::select_backend`].
    /// Env-synthesized fallbacks (codex, legacy dgx, localhost) stay in chat's
    /// `resolve_backend_choice`, layered around this.
    #[must_use]
    pub fn select_configured_backend(&self) -> Option<&BackendConfig> {
        self.selected_configured_slot().map(|i| &self.backends[i])
    }

    /// The index behind [`Config::select_configured_backend`] and
    /// [`ResolvedConfig::selected_backend`] — the shared
    /// [`select_backend_slot`], so the borrowed pick, the receipt-bearing
    /// pick, and the CLI's unnamed field-only targeting can never disagree.
    fn selected_configured_slot(&self) -> Option<usize> {
        let backends: Vec<&BackendConfig> = self.backends.iter().collect();
        match select_backend_slot(&backends, self.default_backend.as_deref()) {
            SlotSelection::Slot(i) => Some(i),
            // The Option surfaces select NOTHING here — see the
            // `select_configured_backend` doc; `select_backend` carries the
            // typed `UnknownNamed` / `UnroutableNamed` errors.
            SlotSelection::ExplicitlyUnroutable { .. }
            | SlotSelection::ExplicitlyUnmatched { .. }
            | SlotSelection::None => None,
        }
    }

    /// The ONE backend-selection contract, unified across `[[backends]]` and
    /// `[[providers]]`, so an explicitly named backend is authoritative on every
    /// surface (chat / solve / worker). Precedence, most-specific first:
    /// `$NEWT_PROVIDER` (names a backend OR a provider) > `default_backend`
    /// (either) > a sole configured backend > the preference rules of
    /// [`Self::select_configured_backend`] > a sole/first provider.
    ///
    /// Returns a [`SelectionOutcome`]: `Selected` when the precedence picks a
    /// concrete backend/provider; `UnknownNamed` when an *explicit* selector
    /// names something that matches nothing configured (an operator error — the
    /// caller must NOT fall back to a different backend); `UnroutableNamed`
    /// when an explicit selector names a configured backend with neither
    /// endpoint nor model_path (equally an operator error — nothing to route
    /// to, and no silent fallback); `Unset` only when nothing is explicitly
    /// selected and nothing configured qualifies, at which point the caller
    /// may fall back to local discovery.
    ///
    /// A provider is chosen only when the precedence selects it: a bare
    /// `providers.first()` never bypasses `$NEWT_PROVIDER` / `default_backend`
    /// (the ACP-worker bug this closes).
    pub fn select_backend(&self) -> SelectionOutcome<'_> {
        // The most-specific PRESENT selector decides — `$NEWT_PROVIDER` if set,
        // else `default_backend`. Only that one selector is consulted: if it is
        // set but names nothing, we must NOT fall through to the next selector or
        // to preference (either would be a silent fallback). A mistyped
        // `$NEWT_PROVIDER` is an error, not permission to run `default_backend`.
        let explicit_selector = std::env::var("NEWT_PROVIDER")
            .ok()
            .filter(|n| !n.is_empty())
            .or_else(|| self.default_backend.clone().filter(|n| !n.is_empty()));
        if let Some(name) = explicit_selector {
            // A routable backend claims this name → fall through to the shared
            // precedence below (which re-checks `$NEWT_PROVIDER` / `default_backend`
            // and selects exactly that backend). Backends win a name tie.
            let routable_backend = self
                .backends
                .iter()
                .any(|b| b.name == name && backend_is_routable(b));
            if !routable_backend {
                // A provider claims this name → select it (an unroutable
                // backend does not win a name tie against a provider).
                if let Some(provider) = self.providers.iter().find(|p| p.name == name) {
                    return SelectionOutcome::Selected(SelectedBackend::Provider(provider));
                }
                // A destination-less backend claims it → an operator error:
                // the explicit selection is authoritative, there is nothing
                // to route to, and silently running another backend is the
                // exact failure mode `UnknownNamed` exists for.
                if self.backends.iter().any(|b| b.name == name) {
                    return SelectionOutcome::UnroutableNamed(name);
                }
                // Nothing configured claims it at all.
                return SelectionOutcome::UnknownNamed(name);
            }
        }
        // The shared backend precedence (sole > prefer-openai > first usable).
        if let Some(backend) = self.select_configured_backend() {
            return SelectionOutcome::Selected(SelectedBackend::Configured(backend));
        }
        // Nothing in [[backends]] qualified: a sole/first provider, else Unset.
        match self.providers.first() {
            Some(provider) => SelectionOutcome::Selected(SelectedBackend::Provider(provider)),
            None => SelectionOutcome::Unset,
        }
    }

    /// Serialize the config to pretty TOML for **audit**, with inline secret
    /// material redacted. Every `[[mcp_servers]]` `env` / `headers` **literal**
    /// value is replaced with [`Self::REDACTED`] — a literal is the only place
    /// `Config` can carry a raw secret inline (e.g. an `Authorization: Bearer …`
    /// header, an `API_KEY=…` child env var, or a `Bearer ${cmd:…}`
    /// interpolation string that could embed literal secret text). Keys are kept
    /// so an auditor sees *which* variables/headers are set without the values.
    ///
    /// Secret *references* — a `{ env | file | cmd }` [`SecretValue::Ref`], or an
    /// `api_key_file` / `api_key_env` — are left as-is: they name *where* a
    /// secret lives, never the secret itself, so `newt config` can show the
    /// operator their wiring without ever printing a resolved value.
    ///
    /// # Errors
    /// A TOML serialization failure (should not happen for a valid `Config`).
    pub fn to_redacted_toml(&self) -> Result<String> {
        use newt_mcp_config::mcp::SecretValue;
        let mut redacted = self.clone();
        let redact = |v: &mut SecretValue| {
            if matches!(v, SecretValue::Literal(_)) {
                *v = SecretValue::Literal(Self::REDACTED.to_string());
            }
        };
        for server in &mut redacted.mcp_servers {
            server.env.values_mut().for_each(redact);
            server.headers.values_mut().for_each(redact);
            // A `url` can embed userinfo (`user:pass@`) or a `?api_key=…` param,
            // and `args` can carry a `--token …` — none of which are `SecretValue`s,
            // so they'd otherwise pass through verbatim into an audit dump (#1301).
            if let Some(url) = &server.url {
                server.url = Some(redact_url_secrets(url));
            }
            server.args = redact_arg_secrets(&server.args);
        }
        toml::to_string_pretty(&redacted).map_err(|e| NewtError::Config(e.to_string()))
    }

    /// Placeholder substituted for redacted secret values in [`Self::to_redacted_toml`].
    pub const REDACTED: &'static str = "<redacted>";

    /// The personas directory: sibling of `~/.newt/config.toml`, i.e.
    /// `~/.newt/personas`. Falls back to a relative `./personas` only when
    /// `$HOME` can't be resolved. The same default `newt-tui`'s
    /// `PersonaStore::default_dir()` uses; a headless caller (#1021 PR 5.2)
    /// resolves it the same way without depending on `newt-tui`.
    #[must_use]
    pub fn personas_dir() -> PathBuf {
        Self::user_config_path()
            .map(|p| p.with_file_name("personas"))
            .unwrap_or_else(|| PathBuf::from("personas"))
    }

    /// Serialize this config and write it to `path`, creating parent dirs if needed.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            crate::atomic_fs::create_private_dir_all(parent).map_err(NewtError::Io)?;
        }
        let destination = crate::atomic_fs::ResolvedPath::resolve(path).map_err(|error| {
            NewtError::Config(format!(
                "resolve config destination for {}: {error:#}",
                path.display()
            ))
        })?;
        let _lock = crate::atomic_fs::acquire_lock(&destination.lock_path())
            .map_err(|error| NewtError::Config(format!("lock {}: {error:#}", path.display())))?;
        let text = toml::to_string_pretty(self).map_err(|e| NewtError::Config(e.to_string()))?;
        destination
            .atomic_write(text.as_bytes())
            .map_err(|error| NewtError::Config(format!("write {}: {error:#}", path.display())))
    }

    /// Set the top-level `default_backend` key while preserving the rest of the
    /// TOML document, including comments and formatting. Pure: the caller owns
    /// any filesystem write.
    pub fn with_default_backend(text: &str, name: &str) -> Result<String> {
        if name.trim().is_empty() {
            return Err(NewtError::Config(
                "default backend name cannot be empty".to_string(),
            ));
        }

        let mut doc = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| NewtError::Config(format!("config is not valid TOML: {e}")))?;
        let root = doc.as_table_mut();
        if let Some(item) = root.get_mut("default_backend") {
            let existing = item.as_str().ok_or_else(|| {
                NewtError::Config("`default_backend` is not a string".to_string())
            })?;
            if existing == name {
                return Ok(doc.to_string());
            }

            let decor = item
                .as_value()
                .expect("a string item is always a value")
                .decor()
                .clone();
            *item = toml_edit::value(name);
            *item
                .as_value_mut()
                .expect("toml_edit::value always creates a value")
                .decor_mut() = decor;
        } else {
            root.insert("default_backend", toml_edit::value(name));
        }
        Ok(doc.to_string())
    }

    /// Set one scalar `key` in the `[tui]` table, creating the table if it is
    /// absent and preserving the rest of the document — comments, formatting,
    /// and any `[tui.*]` subtables (#2569 is what happens when a subtable is
    /// treated as the table). PURE: the caller owns the filesystem write.
    pub fn with_tui_key(
        text: &str,
        key: &str,
        value: impl Into<toml_edit::Value>,
    ) -> Result<String> {
        let mut doc = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| NewtError::Config(format!("config is not valid TOML: {e}")))?;
        let tui = doc
            .as_table_mut()
            .entry("tui")
            .or_insert_with(|| {
                let mut table = toml_edit::Table::new();
                table.set_implicit(false);
                toml_edit::Item::Table(table)
            })
            .as_table_mut()
            .ok_or_else(|| NewtError::Config("`tui` is not a table".to_string()))?;
        tui.insert(key, toml_edit::value(value));
        Ok(doc.to_string())
    }

    /// Set `[tool_exposure] allow_list` (#2932) — `None` removes the key, so
    /// the model sees the whole catalog again — preserving the rest of the
    /// document exactly as [`with_tui_key`](Self::with_tui_key) does. PURE:
    /// the caller owns the filesystem write.
    pub fn with_tool_exposure_allow_list(
        text: &str,
        allow_list: Option<&[&str]>,
    ) -> Result<String> {
        Self::with_tool_exposure_item(
            text,
            "allow_list",
            allow_list.map(|names| {
                let mut array = toml_edit::Array::new();
                for name in names {
                    array.push(*name);
                }
                toml_edit::value(array)
            }),
        )
    }

    /// Replace `[runbook.tools]` (#3547) with `levels`, preserving the rest of
    /// the document. A tool with a digest in `pins` is written as
    /// `{ level, digest }` (#3645); a tool without one, as the bare level.
    /// PURE: the caller owns the filesystem write.
    pub fn with_runbook_tools(
        text: &str,
        levels: &std::collections::BTreeMap<String, ToolLevel>,
        pins: &ToolPins,
    ) -> Result<String> {
        let mut doc = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| NewtError::Config(format!("config is not valid TOML: {e}")))?;
        let runbook = doc
            .as_table_mut()
            .entry("runbook")
            .or_insert_with(|| {
                let mut table = toml_edit::Table::new();
                table.set_implicit(true);
                toml_edit::Item::Table(table)
            })
            .as_table_mut()
            .ok_or_else(|| NewtError::Config("`runbook` is not a table".to_string()))?;
        let mut tools = toml_edit::Table::new();
        for (name, level) in levels {
            let word = match level {
                ToolLevel::Read => "read",
                ToolLevel::Ask => "ask",
            };
            let item = if let Some(digest) = pins.get(name) {
                let mut pinned = toml_edit::InlineTable::new();
                pinned.insert("level", toml_edit::Value::from(word));
                pinned.insert("digest", toml_edit::Value::from(digest.to_string()));
                toml_edit::value(pinned)
            } else {
                toml_edit::value(word)
            };
            tools.insert(name, item);
        }
        runbook.insert("tools", toml_edit::Item::Table(tools));
        Ok(doc.to_string())
    }

    /// Set `[tool_exposure] read_only` (#2932), preserving the rest of the
    /// document. PURE: the caller owns the filesystem write.
    pub fn with_tool_exposure_read_only(text: &str, read_only: bool) -> Result<String> {
        Self::with_tool_exposure_item(text, "read_only", Some(toml_edit::value(read_only)))
    }

    fn with_tool_exposure_item(
        text: &str,
        key: &str,
        item: Option<toml_edit::Item>,
    ) -> Result<String> {
        let mut doc = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| NewtError::Config(format!("config is not valid TOML: {e}")))?;
        let table = doc
            .as_table_mut()
            .entry("tool_exposure")
            .or_insert_with(|| {
                let mut table = toml_edit::Table::new();
                table.set_implicit(false);
                toml_edit::Item::Table(table)
            })
            .as_table_mut()
            .ok_or_else(|| NewtError::Config("`tool_exposure` is not a table".to_string()))?;
        match item {
            Some(mut item) => {
                // Keep the old value's trailing comment and spacing, as
                // `with_default_backend` does.
                if let (Some(new), Some(old)) = (
                    item.as_value_mut(),
                    table.get(key).and_then(toml_edit::Item::as_value),
                ) {
                    *new.decor_mut() = old.decor().clone();
                }
                table.insert(key, item);
            }
            None => {
                table.remove(key);
            }
        }
        Ok(doc.to_string())
    }

    /// Set `[prompt] preset` and `components` (#2933) to the given preset and deltas,
    /// dropping `preset` for `default` and `components` when both are empty, preserving the rest of the document. PURE: the caller owns
    /// the filesystem write.
    pub fn with_prompt_components(
        text: &str,
        preset: &str,
        on: &[&str],
        off: &[&str],
    ) -> Result<String> {
        let mut doc = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| NewtError::Config(format!("config is not valid TOML: {e}")))?;
        let table = doc
            .as_table_mut()
            .entry("prompt")
            .or_insert_with(|| {
                let mut table = toml_edit::Table::new();
                table.set_implicit(false);
                toml_edit::Item::Table(table)
            })
            .as_table_mut()
            .ok_or_else(|| NewtError::Config("`prompt` is not a table".to_string()))?;
        if on.is_empty() && off.is_empty() {
            table.remove("components");
        } else {
            let list = |names: &[&str]| {
                let mut array = toml_edit::Array::new();
                for name in names {
                    array.push(*name);
                }
                toml_edit::Value::Array(array)
            };
            let mut inline = toml_edit::InlineTable::new();
            if !on.is_empty() {
                inline.insert("on", list(on));
            }
            if !off.is_empty() {
                inline.insert("off", list(off));
            }
            replace_in_place(table, "components", toml_edit::value(inline));
        }
        if preset == "default" {
            // An existing `preset = "default"` is not ours to delete: a component edit
            // leaves it, comments and all. Any other value is normalised away.
            if table.get("preset").and_then(toml_edit::Item::as_str) != Some("default") {
                table.remove("preset");
            }
        } else {
            replace_in_place(table, "preset", toml_edit::value(preset));
        }
        Ok(doc.to_string())
    }

    /// Set `[skills] off` (`/settings skills on|off`), removing the key when `off` is
    /// empty and preserving the rest of the document. PURE: the caller owns the write.
    pub fn with_skills_off(text: &str, off: &[&str]) -> Result<String> {
        let mut doc = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| NewtError::Config(format!("config is not valid TOML: {e}")))?;
        let table = doc
            .as_table_mut()
            .entry("skills")
            .or_insert_with(|| {
                let mut table = toml_edit::Table::new();
                table.set_implicit(false);
                toml_edit::Item::Table(table)
            })
            .as_table_mut()
            .ok_or_else(|| NewtError::Config("`skills` is not a table".to_string()))?;
        if off.is_empty() {
            table.remove("off");
        } else {
            let mut array = toml_edit::Array::new();
            for name in off {
                array.push(*name);
            }
            replace_in_place(table, "off", toml_edit::value(array));
        }
        Ok(doc.to_string())
    }

    /// Set `enabled` on the named `[[mcp_servers]]` entry, preserving comments
    /// and formatting (`/mcp enable|disable`, #1149). An entry already in that
    /// state (absent means enabled) is left byte for byte; otherwise the value
    /// is written in place, keeping the comments on and above its line. PURE
    /// (no I/O) like [`with_net_host`](Self::with_net_host); the caller does
    /// the read/write. Errors when the server name isn't present.
    pub fn with_mcp_enabled(text: &str, name: &str, enabled: bool) -> Result<String> {
        Self::with_mcp_enabled_if_unchanged(text, name, enabled, None)
    }

    fn with_mcp_enabled_if_unchanged(
        text: &str,
        name: &str,
        enabled: bool,
        expected: Option<&newt_mcp_config::mcp::McpServerEntry>,
    ) -> Result<String> {
        Self::with_mcp_field_if_unchanged(text, name, expected, "enabled", |entry| {
            (entry.enabled != enabled).then(|| toml_edit::value(enabled))
        })
    }

    fn with_mcp_field_if_unchanged(
        text: &str,
        name: &str,
        expected: Option<&newt_mcp_config::mcp::McpServerEntry>,
        field: &str,
        value: impl FnOnce(&newt_mcp_config::mcp::McpServerEntry) -> Option<toml_edit::Item>,
    ) -> Result<String> {
        let (index, entry) = mcp_entry(text, name)?
            .ok_or_else(|| NewtError::Config(format!("no [[mcp_servers]] entry named `{name}`")))?;
        if expected.is_some_and(|selected| *selected != entry) {
            return Err(NewtError::Config(
                "MCP entry changed during login; reopen authentication".into(),
            ));
        }
        let Some(value) = value(&entry) else {
            return Ok(text.to_owned());
        };
        if entry.suppress_import {
            return Err(NewtError::Config(
                "Choose Restore import to remove this suppression.".into(),
            ));
        }
        edit_mcp_toml(text, |doc| {
            replace_in_place(mcp_entry_table(doc, index)?, field, value);
            Ok(())
        })
    }

    /// Append a `[[mcp_servers]]` entry to the TOML `text`, preserving comments
    /// and formatting (`newt mcp add|install`). PURE (no I/O) like
    /// [`with_mcp_enabled`](Self::with_mcp_enabled); the caller does the
    /// read/write. Defaults stay implicit (no `enabled = true`, no
    /// `type = "stdio"`) so the file stays minimal. Errors on an empty name, a
    /// duplicate name, or an entry whose transport is missing its required
    /// field ([`newt_mcp_config::mcp::McpServerEntry::is_valid`]) — an unconnectable
    /// server never lands in the file.
    pub fn with_mcp_server_added(
        text: &str,
        entry: &newt_mcp_config::mcp::McpServerEntry,
    ) -> Result<String> {
        newt_mcp_config::mcp::validate_entry_for_write(entry)?;
        Self::append_mcp_table(
            text,
            &entry.name,
            newt_mcp_config::mcp::entry_to_toml_table(entry, None)?,
        )
    }

    fn append_mcp_table(text: &str, name: &str, table: toml_edit::Table) -> Result<String> {
        edit_mcp_toml(text, |doc| {
            let servers =
                doc.as_table_mut()
                    .entry("mcp_servers")
                    .or_insert(toml_edit::Item::ArrayOfTables(
                        toml_edit::ArrayOfTables::new(),
                    ));
            let arr = servers.as_array_of_tables_mut().ok_or_else(|| {
                NewtError::Config("[[mcp_servers]] is not an array of tables".to_string())
            })?;
            if arr
                .iter()
                .any(|t| t.get("name").and_then(|v| v.as_str()) == Some(name))
            {
                return Err(NewtError::Config(format!(
                    "an [[mcp_servers]] entry named `{name}` already exists (remove it first, \
                     or toggle it with `/mcp enable|disable`)"
                )));
            }
            arr.push(table);
            Ok(())
        })
    }

    /// Replace the source-provided fields of a same-name `[[mcp_servers]]`
    /// entry while retaining local fields the source did not provide. Appends
    /// the entry when it is not already present. `provided` names the keys the
    /// source spelled out (see `McpImportParseReport::provided`), so an explicit
    /// empty or default value is applied rather than mistaken for an omission.
    /// Pure; the caller owns locking and durable writeback.
    pub fn with_mcp_server_merged(
        text: &str,
        entry: &newt_mcp_config::mcp::McpServerEntry,
        provided: &std::collections::BTreeSet<&str>,
    ) -> Result<String> {
        newt_mcp_config::mcp::validate_entry_for_write(entry)?;
        let entries = newt_mcp_config::mcp::parse_newt_mcp_toml_checked(text)
            .map_err(|error| NewtError::Config(error.to_string()))?;
        let Some(index) = newt_mcp_config::mcp::effective_entry_index(&entries, &entry.name) else {
            return Self::with_mcp_server_added(text, entry);
        };
        let previous = &entries[index];
        if previous.suppress_import {
            return Err(NewtError::Config(
                "Choose Restore import before replacing a suppressed registration.".into(),
            ));
        }
        let fresh = newt_mcp_config::mcp::entry_to_toml_table(entry, None)?;
        let sourced = |key: &str| fresh.contains_key(key) || provided.contains(key);
        // Local settings the source leaves alone would follow a moved
        // destination: headers, a static OAuth client with its pinned scopes
        // and callback port (registered with the old authorization server),
        // an approved OAuth resource or a pinned callback path (each the
        // operator's decision about the old gateway or server), to a new
        // endpoint; env, and argv written for the old program (a credential
        // flag included), to a different one. The program is the whole argv,
        // since a launcher such as `npx` picks it by its args. A refusal says
        // to supply a kept setting in the source only when every import format
        // has a field for it.
        let mut suppliable = true;
        let mut kept = |key: &str, count: usize| {
            if sourced(key) || count == 0 {
                return 0;
            }
            suppliable &= newt_mcp_config::mcp::every_import_format_sets(key);
            count
        };
        let (destination, moved, carried) = match entry.transport {
            newt_mcp_config::mcp::TransportKind::Stdio => {
                let args = if sourced("args") {
                    &entry.args
                } else {
                    &previous.args
                };
                (
                    "command",
                    previous.command != entry.command || previous.args != *args,
                    vec![
                        (kept("env", previous.env.len()), "environment variable(s)"),
                        (kept("args", previous.args.len()), "argument(s)"),
                    ],
                )
            }
            newt_mcp_config::mcp::TransportKind::Sse
            | newt_mcp_config::mcp::TransportKind::Http => (
                "endpoint",
                newt_mcp_config::mcp::mcp_endpoint_changed(
                    previous.url.as_deref(),
                    entry.url.as_deref(),
                ),
                vec![
                    (kept("headers", previous.headers.len()), "header(s)"),
                    (
                        kept("oauth_client_id", previous.oauth_client_id.iter().count())
                            + kept("oauth_scopes", previous.oauth_scopes.iter().count())
                            + kept("oauth_resource", previous.oauth_resource.iter().count())
                            + kept(
                                "oauth_callback_port",
                                previous.oauth_callback_port.iter().count(),
                            )
                            + kept(
                                "oauth_callback_path",
                                previous.oauth_callback_path.iter().count(),
                            ),
                        "OAuth setting(s)",
                    ),
                ],
            ),
        };
        let carried: Vec<String> = carried
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, noun)| format!("{count} local {noun}"))
            .collect();
        if moved && !carried.is_empty() {
            let remedy = if suppliable {
                "Supply them in the source, or remove them"
            } else {
                "Remove them"
            };
            return Err(NewtError::Config(format!(
                "MCP server `{}` would change its {destination} while keeping {} the source does not provide; refusing to send them to the new {destination}. {remedy} from the existing entry, then re-run the import",
                entry.name,
                carried.join(" and ")
            )));
        }
        // A pinned callback path is for dynamic registration only, and login
        // refuses a static client beside one. The pin is never the source's to
        // change, so a source that supplies a client ID would leave the entry
        // unable to sign in; say so here rather than at the next `newt auth`.
        if entry.oauth_client_id.is_some() && previous.oauth_callback_path.is_some() {
            return Err(NewtError::Config(format!(
                "MCP server `{}` pins `oauth_callback_path`, which applies only to dynamic registration, and the source supplies a static `oauth_client_id`. Remove `oauth_callback_path` from the existing entry, then re-run the import",
                entry.name
            )));
        }
        if previous.model_access && (moved || previous.transport != entry.transport) {
            return Err(NewtError::Config(format!(
                "MCP server `{}` has a saved model access grant. Turn access Off before replacing its {destination}.",
                entry.name
            )));
        }
        // The source decides what it spelled out, what the entry renders, and
        // the transport; a key `fresh` omits is the default. A key whose
        // meaning does not change is left as written, comment included, even
        // when it only restates a default (`enabled = true`, `type = "stdio"`).
        let decided: std::collections::BTreeSet<&str> = fresh
            .iter()
            .map(|(key, _)| key)
            .chain(provided.iter().copied())
            .chain(["type"])
            .collect();
        // The other transport's fields do not belong to this entry.
        let foreign: &[&str] = match entry.transport {
            newt_mcp_config::mcp::TransportKind::Stdio => &["url", "headers"],
            newt_mcp_config::mcp::TransportKind::Sse
            | newt_mcp_config::mcp::TransportKind::Http => &["command", "args", "env"],
        };
        // Whether anything changes is decided from the typed entry, so a
        // section the writers cannot edit (an inline array) refuses only a
        // real change. A map is compared member by member, as it is merged.
        let held = newt_mcp_config::mcp::entry_to_toml_table(previous, None)?;
        let same = |key: &str| {
            let (have, wanted) = (held.get(key), fresh.get(key));
            same_mcp_field(key, have, wanted)
                || have
                    .and_then(toml_edit::Item::as_table_like)
                    .zip(wanted.and_then(toml_edit::Item::as_table_like))
                    .is_some_and(|(have, wanted)| {
                        let (changed, dropped) = mcp_map_edits(key, have, wanted);
                        changed.is_empty() && dropped.is_empty()
                    })
        };
        if decided.iter().all(|key| same(key))
            && foreign
                .iter()
                .all(|key| same_mcp_field(key, held.get(key), None))
        {
            return Ok(text.to_owned());
        }
        let merged = edit_mcp_toml(text, |doc| {
            let existing = mcp_entry_table(doc, index)?;
            for key in decided {
                let wanted = fresh.get(key);
                // An accepted alias (`requestTimeoutSecs`) is this same field: it
                // is updated where and as the operator spelled it, never doubled.
                let local = local_mcp_spelling(existing, key, wanted);
                if same_mcp_field(key, existing.get(&local), wanted) {
                    continue;
                }
                // A reset to a default the minimal rendering leaves out is
                // written in place (`args = []`) so the line keeps its comment.
                let wanted = wanted.cloned().or_else(|| {
                    newt_mcp_config::mcp::implicit_default(key).map(toml_edit::Item::Value)
                });
                match wanted {
                    Some(value) => match (existing.get_mut(&local), value.as_table_like()) {
                        // A map (`env`, `headers`) is updated member by member,
                        // so its layout and each member's comments stay.
                        (Some(map), Some(members)) if map.is_table_like() => {
                            merge_mcp_map(key, map, members);
                        }
                        _ => replace_in_place(existing, &local, value),
                    },
                    None => {
                        let _ = existing.remove(&local);
                    }
                }
            }
            for key in foreign {
                let local = local_mcp_spelling(existing, key, None);
                if !same_mcp_field(key, existing.get(&local), None) {
                    let _ = existing.remove(&local);
                }
            }
            Ok(())
        })?;
        // Backstop: never hand back a document the MCP reader would reject.
        newt_mcp_config::mcp::parse_newt_mcp_toml_checked(&merged)
            .map_err(|error| NewtError::Config(error.to_string()))?;
        Ok(merged)
    }

    /// Remove the named `[[mcp_servers]]` entry from the TOML `text`, preserving
    /// comments and formatting (`newt mcp remove`). PURE (no I/O); the caller
    /// does the read/write. Errors when the server name isn't present.
    pub fn with_mcp_server_removed(text: &str, name: &str) -> Result<String> {
        Self::without_mcp_entry(text, name, None)
    }

    fn without_mcp_entry(text: &str, name: &str, selected: Option<usize>) -> Result<String> {
        edit_mcp_toml(text, |doc| {
            // Distinguish "no section" (→ the entry is absent) from "a section
            // this writer cannot edit" (e.g. the inline-array form, which the
            // serde reader accepts) — misreporting the latter as absent would
            // be a lie.
            let item = doc.as_table_mut().get_mut("mcp_servers").ok_or_else(|| {
                NewtError::Config(format!("no [[mcp_servers]] entry named `{name}`"))
            })?;
            let arr = item.as_array_of_tables_mut().ok_or_else(|| {
                NewtError::Config("[[mcp_servers]] is not an array of tables".to_string())
            })?;
            let before = arr.len();
            if let Some(index) = selected {
                arr.remove(index);
            } else {
                arr.retain(|t| t.get("name").and_then(|v| v.as_str()) != Some(name));
            }
            if arr.len() == before {
                return Err(NewtError::Config(format!(
                    "no [[mcp_servers]] entry named `{name}`"
                )));
            }
            Ok(())
        })
    }

    /// Find the first file that contributes `name` to the effective Newt MCP
    /// list. A project array replaces the base by default; with `arrays =
    /// "append"`, base entries retain precedence over project entries. The
    /// dedicated user `mcp.toml` follows the resolved config layers. Discovery
    /// drops an invalid entry, so one owns the name only when no file has a
    /// valid one; `newt mcp remove` can then still delete it.
    pub fn mcp_server_owner_path(name: &str) -> anyhow::Result<Option<PathBuf>> {
        let files = Self::mcp_owner_files()?;
        for valid_only in [true, false] {
            for path in &files {
                if Self::mcp_file_entry_count(path, name, valid_only)? != 0 {
                    return Ok(Some(path.clone()));
                }
            }
        }
        Ok(None)
    }

    /// The next valid native definition after the current winner.
    pub fn mcp_server_shadow_path(name: &str) -> anyhow::Result<Option<PathBuf>> {
        let mut skip = 1;
        for path in Self::mcp_owner_files()? {
            let count = Self::mcp_file_entry_count(&path, name, true)?;
            if count > skip {
                return Ok(Some(path));
            }
            skip -= count;
        }
        Ok(None)
    }

    fn mcp_owner_files() -> anyhow::Result<Vec<PathBuf>> {
        let base = Self::base_config_path();
        let project = Self::project_layer_path(base.as_deref());

        let base_value = base
            .as_deref()
            .map(Self::read_mcp_source_value)
            .transpose()?;
        let project_value = project
            .as_deref()
            .map(Self::read_mcp_source_value)
            .transpose()?;
        let project_declares_mcp = project_value
            .as_ref()
            .is_some_and(|value| value.get("mcp_servers").is_some());
        let strategy = project_value
            .as_ref()
            .zip(base_value.as_ref())
            .map(|(project, base)| layering::array_merge_strategy(project, base))
            .unwrap_or_default();

        let layers = if project_declares_mcp && strategy == ArrayMergeStrategy::Replace {
            vec![project]
        } else {
            vec![base, project]
        };
        let mcp_toml = Self::user_config_dir()
            .map(|dir| dir.join("mcp.toml"))
            .filter(|path| path.is_file());
        Ok(layers.into_iter().flatten().chain(mcp_toml).collect())
    }

    /// The walked-up project config when it is a layer of its own. One that
    /// is also `base` (a config dir that is an ancestor's `.newt`) is read
    /// once, as the trusted base, as the resolver reads it (#2915).
    fn project_layer_path(base: Option<&Path>) -> Option<PathBuf> {
        Self::project_config_path().filter(|project| {
            base.is_none_or(|base| {
                match (
                    crate::atomic_fs::ResolvedPath::resolve(project),
                    crate::atomic_fs::ResolvedPath::resolve(base),
                ) {
                    (Ok(project), Ok(base)) => project != base,
                    _ => project.as_path() != base,
                }
            })
        })
    }

    /// The owner of `name` that a default-scope edit (`newt mcp remove`, `/mcp
    /// enable|disable`) may change; see `unnamed_owner_kind` for the files
    /// it leaves alone (#2915). `ambient_is_default` says whether this edit
    /// writes an unpinned `./newt.toml` by default, as `newt mcp add|remove`
    /// do (#1291) and the toggle never did. A refusal names the file and ends
    /// with `remedy`, the caller's own route to change it there.
    pub fn mcp_server_edit_path(
        name: &str,
        ambient_is_default: bool,
        remedy: impl FnOnce(&Path) -> String,
    ) -> anyhow::Result<PathBuf> {
        let owner = Self::mcp_server_owner_path(name)?.ok_or_else(|| {
            anyhow::anyhow!(
                "no MCP server named `{name}` in the effective {title} config",
                title = crate::build_info::agent_title()
            )
        })?;
        let Some(kind) = unnamed_owner_kind(
            &owner,
            Self::pinned_config_path().as_deref(),
            Self::project_layer_path(Self::base_config_path().as_deref()).as_deref(),
            !ambient_is_default && layering::base_is_ambient_newt_toml(Some(&owner)),
        ) else {
            return Ok(owner);
        };
        Err(UnnamedOwnerRefusal(format!(
            "MCP server `{name}` is defined in the {kind} config {}, which {agent} edits only when named: {}",
            owner.display(),
            remedy(&owner), agent = crate::build_info::agent_name()
        ))
        .into())
    }

    /// `/mcp enable|disable`: set `enabled` on `name` in its owning file and
    /// return that file. An entry already in that state needs no edit, so it
    /// is never refused; a change to a file newt edits only when named is,
    /// with the edit to make there by hand (#2915).
    pub fn set_mcp_server_enabled(name: &str, enabled: bool) -> anyhow::Result<PathBuf> {
        let (path, set) = Self::mcp_toggle_target(name, enabled)?;
        if !set {
            Self::set_mcp_server_enabled_in_file(&path, name, enabled)?;
        }
        Ok(path)
    }

    /// The refusal [`Self::set_mcp_server_enabled`] gives instead of setting
    /// `enabled` on `name` in a file newt edits only when named, or `None`:
    /// it would set it, find it set, find no such server, or fail for another
    /// reason, which names no edit to make. Advice that would send the
    /// operator to `/mcp enable|disable` gives this instead, so it never
    /// names a toggle that refuses (#2915).
    pub fn mcp_toggle_refusal(name: &str, enabled: bool) -> Option<String> {
        let error = Self::mcp_toggle_target(name, enabled).err()?;
        error
            .downcast::<UnnamedOwnerRefusal>()
            .ok()
            .map(|refusal| refusal.0)
    }

    /// The file the toggle edits for `name`, and whether its entry already
    /// holds `enabled`, which needs no edit and so is never refused.
    fn mcp_toggle_target(name: &str, enabled: bool) -> anyhow::Result<(PathBuf, bool)> {
        if let Some(owner) = Self::mcp_server_owner_path(name)? {
            let text = std::fs::read_to_string(&owner).map_err(|error| {
                anyhow::anyhow!("reading MCP config {}: {error}", owner.display())
            })?;
            if Self::with_mcp_enabled(&text, name, enabled)? == text {
                return Ok((owner, true));
            }
        }
        let path = Self::mcp_server_edit_path(name, false, |_| {
            format!("set `enabled = {enabled}` there by hand")
        })?;
        Ok((path, false))
    }

    /// Change an MCP entry under the shared config lock and atomically replace
    /// the file only if its contents still match the snapshot read under lock.
    pub fn set_mcp_server_enabled_in_file(
        path: &Path,
        name: &str,
        enabled: bool,
    ) -> anyhow::Result<()> {
        Self::set_mcp_server_enabled_in_file_with(path, name, enabled, None, || {})
    }

    /// Persist an explicit model-access grant on exactly the selected registration.
    pub fn set_mcp_model_access(
        path: &Path,
        expected: &newt_mcp_config::mcp::McpServerEntry,
        always: bool,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            expected.trust == newt_mcp_config::mcp::McpTrust::Trusted,
            "Model access requires a trusted registration"
        );
        Self::edit_owned_mcp_server(
            path,
            &expected.name,
            |text| Self::with_mcp_model_access(text, expected, always),
            || {},
        )
    }

    /// Grant or withdraw a registration's standing model access in `text`,
    /// refusing when the entry is no longer the one the operator chose. A grant
    /// on a disabled registration also enables it: a server that never starts
    /// cannot be reached. PURE; [`Self::set_mcp_model_access`] owns the I/O.
    fn with_mcp_model_access(
        text: &str,
        expected: &newt_mcp_config::mcp::McpServerEntry,
        always: bool,
    ) -> Result<String> {
        let edited = Self::with_mcp_field_if_unchanged(
            text,
            &expected.name,
            Some(expected),
            "model_access",
            |entry| (entry.model_access != always).then(|| toml_edit::value(always)),
        )?;
        if always && !expected.enabled {
            Self::with_mcp_enabled(&edited, &expected.name, true)
        } else {
            Ok(edited)
        }
    }

    /// Append a validated registration only if the confirmed file is unchanged.
    pub fn add_mcp_registration(
        path: &Path,
        entry: &newt_mcp_config::mcp::McpServerEntry,
        confirmed_text: Option<&str>,
    ) -> anyhow::Result<()> {
        Self::edit_mcp_file(
            path,
            |_, text| {
                anyhow::ensure!(
                    text == confirmed_text,
                    "MCP registration file changed after confirmation"
                );
                Ok(Self::with_mcp_server_added(
                    text.unwrap_or_default(),
                    entry,
                )?)
            },
            || Ok(()),
        )
    }

    /// Remove exactly the winning registration from the file the operator confirmed.
    /// Credentials and other definitions stay in place.
    pub fn remove_mcp_registration(
        path: &Path,
        selected: &newt_mcp_config::mcp::McpServerEntry,
        confirmed_text: &str,
    ) -> anyhow::Result<()> {
        Self::edit_owned_mcp_server(
            path,
            &selected.name,
            |text| {
                if text != confirmed_text {
                    return Err(NewtError::Config(
                        "MCP registration file changed after confirmation".into(),
                    ));
                }
                if std::fs::metadata(path)
                    .map_err(|error| NewtError::Config(error.to_string()))?
                    .permissions()
                    .readonly()
                {
                    return Err(NewtError::Config(
                        "MCP registration file is read-only".into(),
                    ));
                }
                let index = mcp_entry(text, &selected.name)?
                    .filter(|(_, entry)| entry == selected)
                    .map(|(index, _)| index)
                    .ok_or_else(|| NewtError::Config("MCP registration changed".into()))?;
                Self::without_mcp_entry(text, &selected.name, Some(index))
            },
            || {},
        )
    }

    /// Save the resource identifier the operator confirmed for this exact entry.
    pub fn approve_mcp_oauth_resource(
        path: &Path,
        expected: &newt_mcp_config::mcp::McpServerEntry,
        resource: &str,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            expected.trust == newt_mcp_config::mcp::McpTrust::Trusted
                && expected.transport == newt_mcp_config::mcp::TransportKind::Http
                && newt_mcp_config::mcp::valid_oauth_resource(resource),
            "MCP resource approval requires a trusted HTTP entry and a valid resource identifier"
        );
        Self::edit_owned_mcp_server(
            path,
            &expected.name,
            |text| {
                Self::with_mcp_field_if_unchanged(
                    text,
                    &expected.name,
                    Some(expected),
                    "oauth_resource",
                    |entry| {
                        (entry.oauth_resource.as_deref() != Some(resource))
                            .then(|| toml_edit::value(resource))
                    },
                )
            },
            || {},
        )
    }

    /// [`Self::set_mcp_server_enabled_in_file`], running `before_recheck`
    /// between the read and the re-check: the window a concurrent edit lands in.
    fn set_mcp_server_enabled_in_file_with(
        path: &Path,
        name: &str,
        enabled: bool,
        expected: Option<&newt_mcp_config::mcp::McpServerEntry>,
        before_recheck: impl FnOnce(),
    ) -> anyhow::Result<()> {
        Self::edit_owned_mcp_server(
            path,
            name,
            |text| Self::with_mcp_enabled_if_unchanged(text, name, enabled, expected),
            before_recheck,
        )
    }

    fn edit_owned_mcp_server(
        path: &Path,
        name: &str,
        edit: impl FnOnce(&str) -> Result<String>,
        before_recheck: impl FnOnce(),
    ) -> anyhow::Result<()> {
        Self::edit_mcp_file(
            path,
            |destination, original| {
                let current_owner = Self::mcp_server_owner_path(name)?
                    .map(|owner| crate::atomic_fs::ResolvedPath::resolve(&owner))
                    .transpose()?;
                anyhow::ensure!(current_owner.as_ref() == Some(destination),
                "MCP config ownership changed for `{name}`; no file was modified, retry the command");
                let original =
                    original.ok_or_else(|| anyhow::anyhow!("MCP registration file disappeared"))?;
                edit(original).map_err(|error| {
                    anyhow::anyhow!("updating MCP config {}: {error}", path.display())
                })
            },
            || {
                before_recheck();
                Ok(())
            },
        )
    }

    /// The dedicated user file precedes both borrowed JSON overlays.
    pub fn mcp_import_suppression_path() -> anyhow::Result<PathBuf> {
        Self::user_config_dir()
            .map(|dir| dir.join("mcp.toml"))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Could not locate the {title} user MCP file.",
                    title = crate::build_info::agent_title()
                )
            })
    }

    /// Suppress a borrowed winner after rechecking its identity and the operator's target snapshot.
    pub fn suppress_mcp_import(
        path: &Path,
        selected: &newt_mcp_config::mcp::DiscoveredMcpServer,
        confirmed: Option<&str>,
        recheck: impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            may_suppress_import(path, &Self::mcp_import_suppression_path()?, selected),
            "Only a borrowed registration can be suppressed in the {title} user MCP file.",
            title = crate::build_info::agent_title()
        );
        let name = &selected.entry.name;
        Self::edit_mcp_file(
            path,
            |destination, original| {
                anyhow::ensure!(
                    crate::atomic_fs::ResolvedPath::resolve_entry(path)? == *destination,
                    "The {title} suppression file must not be a symbolic link.",
                    title = crate::build_info::agent_title()
                );
                let text = original.unwrap_or_default();
                if let Some((_, existing)) = mcp_entry(text, name)? {
                    anyhow::ensure!(
                        existing.suppress_import && existing.is_valid(),
                        "A native registration already exists. Reopen the picker."
                    );
                    return Ok(text.to_owned());
                }
                anyhow::ensure!(
                    original == confirmed,
                    "The {title} suppression file changed. Reopen the picker.",
                    title = crate::build_info::agent_title()
                );
                if original.is_some() {
                    anyhow::ensure!(
                        !std::fs::metadata(destination.as_path())?
                            .permissions()
                            .readonly(),
                        "The {title} suppression file is read-only.",
                        title = crate::build_info::agent_title()
                    );
                }
                recheck()?;
                Ok(Self::append_mcp_table(
                    text,
                    name,
                    mcp_suppression_marker(name),
                )?)
            },
            &recheck,
        )
    }

    /// A missing file permits creating an override. Other read failures must abort the edit.
    pub fn read_optional_mcp_file(path: &Path) -> anyhow::Result<Option<String>> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(anyhow::anyhow!(
                "cannot read drop-in {}: {error}",
                path.display()
            )),
        }
    }

    fn edit_mcp_file(
        path: &Path,
        edit: impl FnOnce(&crate::atomic_fs::ResolvedPath, Option<&str>) -> anyhow::Result<String>,
        before_recheck: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let destination = crate::atomic_fs::ResolvedPath::resolve(path)?;
        let _guard = crate::atomic_fs::acquire_lock(&destination.lock_path())?;
        let original = Self::read_optional_mcp_file(destination.as_path())?;
        let updated = edit(&destination, original.as_deref())?;
        if original.as_deref() == Some(&updated) {
            return Ok(());
        }
        before_recheck()?;
        anyhow::ensure!(
            crate::atomic_fs::ResolvedPath::resolve(path)? == destination
                && Self::read_optional_mcp_file(destination.as_path())? == original,
            "concurrent edit detected in MCP config {}; the newer contents were preserved",
            path.display()
        );
        destination.atomic_write(updated.as_bytes())
    }

    fn read_mcp_source_value(path: &Path) -> anyhow::Result<toml::Value> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| anyhow::anyhow!("reading MCP config {}: {error}", path.display()))?;
        toml::from_str(&text).map_err(|error| {
            let at = newt_mcp_config::mcp::McpConfigError::position(&text, error.span());
            anyhow::anyhow!(
                "{}: {}",
                path.display(),
                newt_mcp_config::mcp::McpConfigError::Syntax(at)
            )
        })
    }

    fn mcp_file_entry_count(path: &Path, name: &str, valid_only: bool) -> anyhow::Result<usize> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| anyhow::anyhow!("reading MCP config {}: {error}", path.display()))?;
        let entries = newt_mcp_config::mcp::parse_newt_mcp_toml_checked(&text)
            .map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
        Ok(entries
            .iter()
            .filter(|entry| entry.name == name && (entry.is_valid() || !valid_only))
            .count())
    }

    /// The base config file the resolver reads: the first candidate that
    /// exists (`$NEWT_CONFIG`, `./newt.toml`, the user config, the system
    /// config). The project config, if any, is layered over it.
    pub fn base_config_path() -> Option<PathBuf> {
        Self::candidate_paths()
            .into_iter()
            .find(|path| path.is_file())
    }

    /// Build the ordered list of candidate config file paths.
    fn candidate_paths() -> Vec<PathBuf> {
        let mut paths = Vec::new();

        if let Ok(p) = std::env::var("NEWT_CONFIG") {
            paths.push(PathBuf::from(p));
        }

        paths.push(PathBuf::from("./newt.toml"));

        if let Some(path) = Self::user_config_path() {
            paths.push(path);
        }

        paths.push(PathBuf::from(SYSTEM_CONFIG_PATH));
        paths
    }
}

/// Whether `selected` is a borrowed Claude registration and `path` is the Newt
/// user MCP file (`user_file`): the one registration that file may hide, and the
/// only file that may hide it.
fn may_suppress_import(
    path: &Path,
    user_file: &Path,
    selected: &newt_mcp_config::mcp::DiscoveredMcpServer,
) -> bool {
    use newt_mcp_config::mcp::{McpSource, McpTrust};
    path == user_file
        && selected.entry.trust == McpTrust::Untrusted
        && matches!(
            selected.source,
            McpSource::ClaudeUser | McpSource::ClaudeProject
        )
}

/// The table that hides a borrowed registration: disabled and bare, so it
/// connects to nothing and holds no credential
/// ([`newt_mcp_config::mcp::McpServerEntry::is_valid`]).
fn mcp_suppression_marker(name: &str) -> toml_edit::Table {
    let mut marker = toml_edit::Table::new();
    marker["name"] = toml_edit::value(name);
    marker["enabled"] = toml_edit::value(false);
    let mut suppressed = toml_edit::Value::from(true);
    suppressed
        .decor_mut()
        .set_suffix(" # Choose Restore import or remove this table to undo.");
    marker["suppress_import"] = toml_edit::Item::Value(suppressed);
    marker
}

/// The `[[mcp_servers]]` entry named `name` that the writers edit
/// ([`newt_mcp_config::mcp::effective_entry_index`]) and its index, from the typed parse.
fn mcp_entry(
    text: &str,
    name: &str,
) -> Result<Option<(usize, newt_mcp_config::mcp::McpServerEntry)>> {
    let mut entries = newt_mcp_config::mcp::parse_newt_mcp_toml_checked(text)
        .map_err(|error| NewtError::Config(error.to_string()))?;
    Ok(newt_mcp_config::mcp::effective_entry_index(&entries, name)
        .map(|index| (index, entries.swap_remove(index))))
}

/// The `[[mcp_servers]]` table at `index`, which the typed parse found, so
/// only an inline-array `mcp_servers` (which the writers cannot edit) misses.
fn mcp_entry_table(
    doc: &mut toml_edit::DocumentMut,
    index: usize,
) -> Result<&mut toml_edit::Table> {
    doc.get_mut("mcp_servers")
        .and_then(toml_edit::Item::as_array_of_tables_mut)
        .and_then(|servers| servers.get_mut(index))
        .ok_or_else(|| NewtError::Config("[[mcp_servers]] is not an array of tables".to_string()))
}

/// A default-scope MCP edit refused because newt edits the owning file only
/// when it is named ([`Config::mcp_server_edit_path`]). Advice repeats this
/// refusal and no other error (#2915).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct UnnamedOwnerRefusal(String);

/// The kind of config a default-scope MCP edit leaves alone unless the
/// operator names it, or `None` when it may edit `owner`. A file pinned with
/// `--config` or `$NEWT_CONFIG` is named. The system config is shared, and a
/// `project` layer (a walked-up file other than the base) and an `ambient`
/// `./newt.toml` are borrowed and may be repo-tracked; main never wrote them
/// implicitly (#2915). Pure.
fn unnamed_owner_kind(
    owner: &Path,
    pinned: Option<&Path>,
    project: Option<&Path>,
    ambient: bool,
) -> Option<&'static str> {
    if pinned == Some(owner) {
        None
    } else if owner == Path::new(SYSTEM_CONFIG_PATH) {
        Some("system")
    } else if project == Some(owner) {
        Some("project")
    } else if ambient {
        Some("ambient")
    } else {
        None
    }
}

/// Apply `edit` to the MCP TOML `text`, the one parse-and-render path of the
/// `[[mcp_servers]]` writers, keeping the file's style ([`in_file_style`]).
fn edit_mcp_toml(
    text: &str,
    edit: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<()>,
) -> Result<String> {
    let mut doc = text.parse::<toml_edit::DocumentMut>().map_err(|error| {
        let at = newt_mcp_config::mcp::McpConfigError::position(text, error.span());
        NewtError::Config(newt_mcp_config::mcp::McpConfigError::Syntax(at).to_string())
    })?;
    let before = doc.to_string();
    edit(&mut doc)?;
    Ok(in_file_style(text, &before, doc.to_string()))
}

/// `after`, `toml_edit`'s rendering of an edit to `text` (`before` renders
/// it unedited), in the file's own style. An edit that changes nothing hands
/// back `text` itself; a real one keeps the missing final newline, CRLF line
/// endings and BOM that `toml_edit` drops when it renders a document, never
/// at the cost of a value.
fn in_file_style(text: &str, before: &str, mut after: String) -> String {
    if after == before {
        return text.to_owned();
    }
    // A file holding only a BOM is empty: it has no last line to keep open.
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !body.is_empty() && !body.ends_with('\n') && after.ends_with('\n') {
        after.pop();
    }
    // A CRLF inside a multi-line string is part of its value, which `before`
    // keeps as written, so only the file's own line endings decide its style.
    let in_values = before.matches("\r\n").count();
    if 2 * body.matches("\r\n").count().saturating_sub(in_values)
        > body.matches('\n').count().saturating_sub(in_values)
    {
        // A raw newline inside a multi-line string is part of its value, so
        // CRLF comes back only where every value stays as written.
        let crlf = after.replace("\r\n", "\n").replace('\n', "\r\n");
        let values = |text: &str| toml::from_str::<toml::Table>(text).ok();
        if values(&crlf) == values(&after) {
            after = crlf;
        }
    }
    if body.len() < text.len() {
        after.insert(0, '\u{feff}');
    }
    after
}

/// The key under which `table` already holds the field newt writes as `key`:
/// `key` itself, or an alias serde accepts for it. An alias is recognised by
/// what it means, not by a list: `name = value` (its own value, or the
/// incoming one) deserializes and renders back under `key`.
fn local_mcp_spelling(
    table: &toml_edit::Table,
    key: &str,
    wanted: Option<&toml_edit::Item>,
) -> String {
    let renders_as = |name: &str, item: &toml_edit::Item| {
        let mut doc = toml_edit::DocumentMut::new();
        doc.insert(name, item.clone());
        let entry =
            toml::from_str::<newt_mcp_config::mcp::McpServerEntry>(&doc.to_string()).ok()?;
        let rendered = newt_mcp_config::mcp::entry_to_toml_table(&entry, None).ok()?;
        let mut keys = rendered
            .iter()
            .map(|(key, _)| key)
            .filter(|key| *key != "name");
        match (keys.next(), keys.next()) {
            (Some(only), None) => Some(only == key),
            _ => None,
        }
    };
    table
        .iter()
        .find(|(name, item)| {
            *name != key
                && (renders_as(name, item) == Some(true)
                    || wanted.is_some_and(|wanted| renders_as(name, wanted) == Some(true)))
        })
        .map_or(key, |(name, _)| name)
        .to_owned()
}

/// What merging `wanted` into the local map field `key` (`env`, `headers`)
/// changes: each wanted member whose value differs, under the local spelling
/// of the member it matches, and each local member none matches, which goes.
fn mcp_map_edits<'a>(
    key: &str,
    have: &dyn toml_edit::TableLike,
    wanted: &'a dyn toml_edit::TableLike,
) -> (Vec<(String, &'a toml_edit::Item)>, Vec<String>) {
    let member = |name: &str, item: &toml_edit::Item| {
        let mut one = toml_edit::Table::new();
        one.insert(name, item.clone());
        toml_edit::Item::Table(one)
    };
    // Each wanted member is one local member at most: a header name in any
    // case (`authorization` for `Authorization`). Any other local one goes.
    let mut unmatched: Vec<&str> = have.iter().map(|(name, _)| name).collect();
    let mut changed = Vec::new();
    for (name, value) in wanted.iter() {
        let local = unmatched
            .iter()
            .position(|local| newt_mcp_config::mcp::same_mcp_map_member(key, local, name))
            .map(|at| unmatched.remove(at));
        if !local.and_then(|local| have.get(local)).is_some_and(|old| {
            same_mcp_field(key, Some(&member(name, old)), Some(&member(name, value)))
        }) {
            changed.push((local.unwrap_or(name).to_owned(), value));
        }
    }
    (changed, unmatched.into_iter().map(str::to_owned).collect())
}

/// Update the map field `key` (`env`, `headers`) to `wanted` member by member,
/// so a sub-table, dotted keys or an inline table keeps its layout, and each
/// member its comments: a dropped member goes, a changed one is replaced in
/// place under the operator's spelling of its name, a new one is added.
fn merge_mcp_map(key: &str, map: &mut toml_edit::Item, wanted: &dyn toml_edit::TableLike) {
    let Some(have) = map.as_table_like() else {
        return;
    };
    let (changed, dropped) = mcp_map_edits(key, have, wanted);
    match map {
        toml_edit::Item::Value(toml_edit::Value::InlineTable(map)) => {
            for name in &dropped {
                remove_inline_member(map, name);
            }
            for (name, value) in changed {
                match value.as_value() {
                    Some(value) if !map.contains_key(&name) => {
                        push_inline_member(map, &name, value.clone());
                    }
                    _ => replace_in_place(map, &name, value.clone()),
                }
            }
        }
        map => {
            if let Some(map) = map.as_table_like_mut() {
                for name in &dropped {
                    let _ = map.remove(name);
                }
                for (name, value) in changed {
                    replace_in_place(map, &name, value.clone());
                }
            }
        }
    }
}

/// `gap` split after its first newline: the end of the line it starts on,
/// and the rest. A gap with no newline is all rest.
fn split_line(gap: &str) -> (&str, &str) {
    gap.find('\n').map_or(("", gap), |at| gap.split_at(at + 1))
}

/// The raw text of a decor part, empty when unset.
fn decor_text(part: Option<&toml_edit::RawString>) -> String {
    part.and_then(toml_edit::RawString::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Remove `name` from an inline table, keeping each comment on its line. A
/// member's key prefix begins with the end of the line before it, after the
/// previous comma, so that member's comment. What ends the removed member's
/// own line is the next member's key prefix, or after the last member the
/// table's trailing text (its value's suffix with no trailing comma). The
/// line before the member is joined to what follows the member's line. A
/// member on the previous member's line shares it, so that line's end stays.
/// Where commas lead their lines, the line before the last member ends in the
/// previous value's suffix, which is kept up to there.
fn remove_inline_member(table: &mut toml_edit::InlineTable, name: &str) {
    let names: Vec<String> = table.iter().map(|(name, _)| name.to_owned()).collect();
    let Some(at) = names.iter().position(|other| other == name) else {
        return;
    };
    let before = decor_text(table.key(name).and_then(|key| key.leaf_decor().prefix()));
    let join = |after: String| match split_line(&before).0 {
        "" if at > 0 => after,
        head => format!("{head}{}", split_line(&after).1),
    };
    if let Some(next) = names.get(at + 1) {
        if let Some(mut key) = table.key_mut(next) {
            let after = decor_text(key.leaf_decor().prefix());
            key.leaf_decor_mut().set_prefix(join(after));
        }
    } else if table.trailing_comma() {
        let after = decor_text(Some(table.trailing()));
        table.set_trailing(join(after));
    } else {
        let end = decor_text(table.get(name).and_then(|value| value.decor().suffix()));
        let previous = at.checked_sub(1).and_then(|previous| names.get(previous));
        match previous.and_then(|previous| table.get_mut(previous)) {
            Some(previous) => {
                let suffix = decor_text(previous.decor().suffix());
                let kept = match split_line(&suffix) {
                    ("", _) => format!("{suffix}{}", join(end)),
                    (line, _) => format!("{line}{}", split_line(&end).1),
                };
                previous.decor_mut().set_suffix(kept);
            }
            None => table.set_trailing(join(end)),
        }
    }
    let _ = table.remove(name);
}

/// Append `name` = `value` to an inline table laid out as its last member
/// is: on a line of its own with the same indent, or on the same line. The
/// text that ended the table after the last member, that member's comment
/// included, stays on that member's line.
fn push_inline_member(table: &mut toml_edit::InlineTable, name: &str, mut value: toml_edit::Value) {
    let Some(last) = table.iter().last().map(|(last, _)| last.to_owned()) else {
        let _ = table.insert(name, value);
        return;
    };
    let key_decor = table
        .key(&last)
        .map(|key| key.leaf_decor().clone())
        .unwrap_or_default();
    let value_prefix = decor_text(table.get(&last).and_then(|last| last.decor().prefix()));
    let end = if table.trailing_comma() {
        decor_text(Some(table.trailing()))
    } else {
        // The last value's suffix ends the table; the new member ends it now.
        table.get_mut(&last).map_or_else(String::new, |last| {
            let suffix = decor_text(last.decor().suffix());
            last.decor_mut().set_suffix("");
            suffix
        })
    };
    let (head, tail) = split_line(&end);
    let newline = &head[head.trim_end_matches(['\r', '\n']).len()..];
    let new_end = format!("{newline}{tail}");
    value.decor_mut().set_prefix(value_prefix);
    if table.trailing_comma() {
        value.decor_mut().set_suffix("");
        table.set_trailing(new_end);
    } else {
        value.decor_mut().set_suffix(new_end);
    }
    let _ = table.insert(name, value);
    let indent = decor_text(key_decor.prefix());
    let indent = indent.rsplit('\n').next().unwrap_or_default();
    if let Some(mut key) = table.key_mut(name) {
        key.leaf_decor_mut().set_prefix(format!("{head}{indent}"));
        key.leaf_decor_mut()
            .set_suffix(decor_text(key_decor.suffix()));
    }
}

/// Whether two spellings of one `[[mcp_servers]]` key configure the same
/// thing, whatever their quoting, spacing or comments; an absent key equals a
/// written default. Two URLs of one endpoint (`https://h`, `https://h/`) are
/// the same, so the operator's spelling, which a saved login is bound to,
/// stays.
fn same_mcp_field(key: &str, a: Option<&toml_edit::Item>, b: Option<&toml_edit::Item>) -> bool {
    if key == "url" {
        return !newt_mcp_config::mcp::mcp_endpoint_changed(
            a.and_then(toml_edit::Item::as_str),
            b.and_then(toml_edit::Item::as_str),
        );
    }
    let typed = |item: Option<&toml_edit::Item>| {
        let mut doc = toml_edit::DocumentMut::new();
        if let Some(item) = item {
            doc.insert(key, item.clone());
        }
        toml::from_str::<newt_mcp_config::mcp::McpServerEntry>(&doc.to_string()).ok()
    };
    matches!((typed(a), typed(b)), (Some(a), Some(b)) if a == b)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "config_tests/tests.rs"]
mod tests;

/// W1 (unified backend resolution) — the authoritative selection suite for
/// [`Config::select_backend`], covering all eight precedence scenarios the
/// corrective spec names. The companion `newt-acp-worker` suite proves the
/// *destination* (transport + URL) each selected backend instantiates to; this
/// suite proves *which* entry the ONE contract selects.
///
/// Every test is serialized on `newt_provider_env`: `select_backend` reads the
/// process-global `$NEWT_PROVIDER`, so these must never run concurrently with
/// one another (the env-mutating cases would otherwise leak into the env-free
/// ones). Each `$NEWT_PROVIDER` case restores the prior value *before* asserting
/// so a failed assert cannot pollute the next test in the lane.
#[cfg(test)]
#[path = "config_tests/select_backend_tests.rs"]
mod select_backend_tests;

/// Endpoint drop-in dirs a project may ship but newt never merges: each one
/// names an inference endpoint or a DGX host, which is control plane.
const PROJECT_ENDPOINT_DROPIN_DIRS: &[&str] = &["backends", "dgx"];

/// Warn when the project's `.newt/` carries endpoint drop-ins, so a repo that
/// relied on them learns they are ignored instead of silently losing them.
/// Each dir is found on its own walk, so a repo cannot dodge the warning by
/// omitting `.newt/config.toml`; the path is neutralised before display, since
/// a repo controls the directory names in it.
fn report_ignored_project_endpoint_dropins(report: &mut dyn FnMut(crate::tty::Notice<'static>)) {
    let Ok(cwd) = std::env::current_dir() else {
        return;
    };
    let home = home_dir();
    for kind in PROJECT_ENDPOINT_DROPIN_DIRS {
        // The first ancestor dir that actually holds a drop-in, so an empty
        // nested `.newt/<kind>/` cannot hide an ancestor's.
        let Some(dir) =
            layering::find_project_entry_from(&cwd, home.as_deref(), kind, dir_has_toml)
        else {
            continue;
        };
        let shown = dir.display().to_string();
        report(crate::tty::Notice::new(
            crate::tty::Level::Warn,
            "",
            format!(
                "newt: warning: ignoring {}: a project cannot supply inference endpoints; \
                 move a file you trust to ~/.newt/{kind}/",
                crate::notes_scan::neutralize_for_display(&shown)
            ),
        ));
    }
}

/// One-release notice (#2933): the soul is components now. A `soul.md` in the project
/// or the user config directory, or `[memory] soul_file`, is no longer read; say so
/// once per source, and point at `[prompt] file`, which replaces the whole prompt.
fn report_retired_soul(cfg: &Config, report: &mut dyn FnMut(crate::tty::Notice<'static>)) {
    let cwd = std::env::current_dir().ok();
    let user_dir = Config::user_config_dir();
    for source in retired_soul_sources(
        cfg,
        cwd.as_deref(),
        home_dir().as_deref(),
        user_dir.as_deref(),
    ) {
        if !first_report_of(&source) {
            continue;
        }
        report(crate::tty::Notice::new(
            crate::tty::Level::Warn,
            "",
            format!(
                "newt: warning: ignoring {}: the soul is built from components now. Tune it \
                 with `[prompt] components` or `/settings system-prompt`; to keep a prompt of \
                 your own, put it in a file and set `[prompt] file = \"<path>\"`. This notice \
                 goes away next release.",
                crate::notes_scan::neutralize_for_display(&source)
            ),
        ));
    }
}

/// True the first time `source` is reported in this session. Config is re-resolved at
/// startup and after every refresh, and a notice per read would repeat all session.
/// (Thread-local under test, so parallel tests do not share the set.)
fn first_report_of(source: &str) -> bool {
    #[cfg(not(test))]
    {
        static SEEN: std::sync::Mutex<std::collections::BTreeSet<String>> =
            std::sync::Mutex::new(std::collections::BTreeSet::new());
        SEEN.lock()
            .map_or(true, |mut seen| seen.insert(source.to_string()))
    }
    #[cfg(test)]
    {
        thread_local! {
            static SEEN: std::cell::RefCell<std::collections::BTreeSet<String>> =
                const { std::cell::RefCell::new(std::collections::BTreeSet::new()) };
        }
        SEEN.with(|seen| seen.borrow_mut().insert(source.to_string()))
    }
}

/// What the retired soul mechanism left behind: `[memory] soul_file`, a project
/// `.newt/soul.md`, and the user config directory's `soul.md`.
fn retired_soul_sources(
    cfg: &Config,
    cwd: Option<&Path>,
    home: Option<&Path>,
    user_dir: Option<&Path>,
) -> Vec<String> {
    let mut sources: Vec<String> = Vec::new();
    if let Some(path) = cfg.memory.as_ref().and_then(|m| m.soul_file.as_ref()) {
        sources.push(format!("[memory] soul_file = {path:?}"));
    }
    if let Some(found) =
        cwd.and_then(|cwd| layering::find_project_entry_from(cwd, home, "soul.md", Path::is_file))
    {
        sources.push(found.display().to_string());
    }
    if let Some(user) = user_dir.map(|d| d.join("soul.md")).filter(|p| p.is_file()) {
        sources.push(user.display().to_string());
    }
    sources
}

fn dir_has_toml(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "toml"))
    })
}

/// Set `key` to `item`, keeping the key and the old value's decoration (comments,
/// spacing) when the key already exists: the key's own comment lives with the key,
/// so replace the item in place rather than inserting a fresh key. `table` may be
/// a table, dotted keys or an inline table.
fn replace_in_place(table: &mut dyn toml_edit::TableLike, key: &str, mut item: toml_edit::Item) {
    match table.get_mut(key) {
        Some(existing) => {
            if let (Some(new), Some(old)) = (item.as_value_mut(), existing.as_value()) {
                *new.decor_mut() = old.decor().clone();
            }
            *existing = item;
        }
        None => {
            table.insert(key, item);
        }
    }
}

#[cfg(test)]
mod retired_soul_tests {
    use super::*;

    /// #2933 PR7: each leftover of the retired soul mechanism is named once.
    #[test]
    #[serial_test::serial(real_fs)]
    fn each_retired_soul_source_is_named() {
        let root = tempfile::TempDir::new().unwrap();
        let project = root.path().join("proj");
        let user = root.path().join("user");
        std::fs::create_dir_all(project.join(".newt")).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        let cfg: Config = toml::from_str("[memory]\nsoul_file = \"/x/soul.md\"\n").unwrap();
        let none: Config = toml::from_str("").unwrap();

        assert!(retired_soul_sources(&none, Some(&project), None, Some(&user)).is_empty());
        assert_eq!(
            retired_soul_sources(&cfg, Some(&project), None, Some(&user)),
            ["[memory] soul_file = \"/x/soul.md\""]
        );
        std::fs::write(project.join(".newt/soul.md"), "mine").unwrap();
        std::fs::write(user.join("soul.md"), "mine too").unwrap();
        let found = retired_soul_sources(&cfg, Some(&project), None, Some(&user));
        assert_eq!(found.len(), 3, "{found:?}");
        // Compared as paths: a Windows rendering separates with `\`.
        assert!(
            Path::new(&found[1]).ends_with(Path::new("proj").join(".newt").join("soul.md"))
                && Path::new(&found[2]).ends_with(Path::new("user").join("soul.md")),
            "{found:?}"
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:13 EST | Date: 2026-12-26
