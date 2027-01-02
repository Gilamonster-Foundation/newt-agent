//! State that survives the boundary between operator requests.
use super::*;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

pub(super) struct Session<'a> {
    pub(super) ui: Surface<'a>,
    pub(super) env: Environment<'a>,
    pub(super) permissions: Permissions,
    pub(super) backend: Backend<'a>,
    pub(super) preferences: Preferences,
    pub(super) tools: Tools,
    pub(super) history: History,
    pub(super) context: Context,
    pub(super) memory: SessionMemory,
    pub(super) stores: Stores<'a>,
    pub(super) indexes: Indexes,
    pub(super) plans: Plans,
    pub(super) members: Members,
}

pub(super) struct Surface<'a> {
    pub(super) surface: Box<dyn InputSurface>,
    pub(super) color: bool,
    pub(super) verbose: bool,
    pub(super) interactive: bool,
    pub(super) surface_is_rich: bool,
    pub(super) terminal_owns_turn: bool,
    pub(super) in_herdr: bool,
    pub(super) footer_on: bool,
    pub(super) is_vi: bool,
    pub(super) ask_surface: &'a (dyn Fn(
        &newt_core::interaction_surface::SurfaceInteraction,
    ) -> newt_policy::HumanQuestionOutcome
             + Sync),
    #[cfg(feature = "rich-tui")]
    pub(super) open_permission_panel: &'a dyn Fn(u16) -> Option<crate::session_worker::PanelWindow>,
    #[cfg(all(unix, feature = "rich-tui"))]
    pub(super) configure_frame: &'a mut dyn FnMut(&newt_core::Config),
    #[cfg(all(unix, feature = "rich-tui"))]
    pub(super) signal: &'a dyn Fn(crate::cockpit::session::Signal),
    pub(super) show_resume: &'a dyn Fn(crate::resume_preview::Notice),
    pub(super) show_conversation: &'a dyn Fn(anyhow::Result<crate::ConversationReply>),
}

pub(super) struct Environment<'a> {
    pub(super) rt: tokio::runtime::Handle,
    pub(super) workspace: &'a str,
    pub(super) cfg: newt_core::ResolvedConfig,
    pub(super) session_cwd: PathBuf,
    pub(super) command_budget: newt_core::RunCommandBudget,
    pub(super) shell_dialect: &'static str,
    pub(super) worktree_session: newt_core::worktree_adoption::WorktreeSession,
    pub(super) workspace_settings: crate::workspace_launch::WorkspaceSession,
    pub(super) bang_escape_enabled: bool,
    pub(super) authority: newt_core::launch_authority::LaunchAuthority,
}

pub(super) struct Permissions {
    pub(super) session_caveats: crate::caveats_panel::SessionCaveats,
    pub(super) permission_config_path: Option<PathBuf>,
    pub(super) key_path: Option<PathBuf>,
    pub(super) permission_log_path: Option<PathBuf>,
    pub(super) permission_denials_path: Option<PathBuf>,
    pub(super) permission_state: PermissionPromptState,
    pub(super) cap: SessionCapability,
    pub(super) approve: crate::approve::Approve,
    pub(super) prompt_permissions_enabled: bool,
}

pub(super) struct Backend<'a> {
    pub(super) choice: BackendChoice,
    pub(super) cap_id: probe::CapKey,
    pub(super) cap_cache: probe::CapabilityCache,
    pub(super) community_tunings: newt_core::tuning::CommunityTunings,
    pub(super) ctx_window_probed: HashSet<probe::CapKey>,
    pub(super) recovered_context_windows: HashMap<probe::CapKey, u32>,
    pub(super) window_discovery: crate::window_discovery::WindowDiscovery,
    pub(super) active_profile: Option<newt_core::config::ProfileConfig>,
    pub(super) dgx_rx: Option<tokio::sync::watch::Receiver<dgx_probe::TelemetrySnapshot>>,
    pub(super) inf_url: String,
    pub(super) inf_model: String,
    pub(super) inf_context_window: Option<u32>,
    pub(super) inf_kind: newt_core::BackendKind,
    pub(super) inf_key: Option<String>,
    pub(super) fallback_session: Option<FallbackSession>,
    pub(super) parked_fallbacks: HashMap<String, FallbackSession>,
    pub(super) sovereign_route_pinned: &'a mut dyn FnMut() -> bool,
    pub(super) run_allowance: Option<Arc<newt_core::agentic::run_allowance::RunAllowance>>,
}

pub(super) struct Preferences {
    pub(super) base_provider: Option<String>,
    pub(super) base_model: Option<String>,
    pub(super) preference_baseline: PreferenceBaseline,
    pub(super) pending_preference_actions: newt_core::PreferenceActions,
    pub(super) cognition_scope_noted: bool,
    pub(super) runbook_hold_notes: std::collections::BTreeSet<String>,
    pub(super) active_operating_mode: OperatingMode,
    /// The mode `/mode plan` replaced, which `/plan clear` returns to.
    pub(super) mode_before_plan: OperatingMode,
    pub(super) conversation_mode_states: ConversationModeStates,
}

pub(super) struct Tools {
    #[cfg(feature = "mesh")]
    dock: Option<Box<mesh::ActiveDock>>,
    pub(super) smart_config: Option<newt_core::config::SmartHarnessConfig>,
    pub(super) smart_sessions: smart_sessions::Sessions,
    pub(super) devops: Option<crate::devops::DevOps>,
    pub(super) herdr_panes: Option<crate::herdr_panes::Panes>,
    pub(super) mcp: crate::mcp::Mcp,
    pub(super) session_git_tool: Option<newt_git::LocalGitTool>,
    pub(super) session_identity: newt_core::AgentIdentity,
    pub(super) session_operator_name: Option<String>,
    pub(super) session_operator_email: Option<String>,
    pub(super) attribution_ledger: std::cell::RefCell<newt_core::attribution::AttributionLedger>,
}

pub(super) struct History {
    pub(super) ephemeral_session: bool,
    pub(super) conversation_store: Option<newt_core::ConversationStore>,
    pub(super) active_conversation_id: String,
    pub(super) turns_this_conversation: usize,
    pub(super) last_resume_listing: Vec<String>,
    pub(super) active_roadmap_id: Option<String>,
    pub(super) last_adjudicated: Option<PendingClarification>,
    pub(super) pending_clarification: Option<PendingClarification>,
    pub(super) active_prompt_context: Option<newt_core::TurnPromptContext>,
    pub(super) recorded_dispositions: RecordedDispositions,
    pub(super) interrupted_objective: Option<newt_core::TurnPromptContext>,
    pub(super) session_opted_fresh: bool,
    pub(super) tabs: crate::tabs::TabSet,
    pub(super) tab_input_stash: String,
    pub(super) resumed_untold: bool,
    pub(super) operator_commands_untold: usize,
}

pub(super) struct Context {
    pub(super) context_manager_override: Option<newt_core::ContextManager>,
    pub(super) context_features_override: newt_core::ContextFeatures,
    pub(super) token_gauge: Option<(u32, Option<u32>)>,
    pub(super) context_size_override: Option<u32>,
    pub(super) last_exposure_budget: Option<usize>,
    pub(super) system: String,
    pub(super) persona_store: PersonaStore,
    pub(super) active_persona: Option<Persona>,
    pub(super) last_override: Result<Option<newt_core::SystemPromptOverride>, String>,
    pub(super) last_components: newt_core::prompt_components::ComponentSet,
    pub(super) skills_off: fn(&newt_core::Config) -> Option<Vec<String>>,
    pub(super) last_skills_off: Option<Vec<String>>,
    pub(super) report_sink: Arc<newt_core::agentic::request_report::ReportSink>,
}

pub(super) struct SessionMemory {
    pub(super) manager: newt_core::MemoryManager,
    pub(super) mem_cfg: newt_core::MemoryConfig,
    pub(super) mem_budget: u32,
    pub(super) summarizer_follows_route: bool,
    pub(super) last_summarizer_route: (String, String, newt_core::BackendKind),
    pub(super) sum_cfg: newt_core::SummarizerConfig,
    pub(super) note_nudge: newt_core::NoteNudge,
    pub(super) compress_state: newt_core::CompressState,
    pub(super) extract_on_close: bool,
}

pub(super) struct Stores<'a> {
    pub(super) context_recorder: crate::context_browser::Recorder,
    pub(super) spill_store: newt_core::SessionSpillStore,
    pub(super) compaction_store: newt_core::SessionSpillStore,
    pub(super) ephemeral_prompt_store: newt_core::agentic::SessionPromptStore,
    pub(super) ephemeral_artifact_store: Option<newt_core::agentic::SessionArtifactStore>,
    pub(super) scratchpad_store: newt_core::SessionScratchpadStore,
    pub(super) spill_summary_override: Option<bool>,
    #[cfg(feature = "live-spill")]
    pub(super) completed_spills: Arc<crate::completed_spill::CompletedSpillArchive>,
    pub(super) experience_store: newt_core::SessionExperienceStore,
    pub(super) step_ledger: &'a newt_core::SessionStepLedger,
}

pub(super) struct Indexes {
    pub(super) semantic_index: Arc<newt_core::SessionSemanticIndex>,
    pub(super) semantic_indexed: bool,
    pub(super) semantic_warmup: Option<SemanticIndexWarmup>,
    pub(super) retrieval_steer: newt_core::RetrievalSteer,
    pub(super) index_status: newt_core::IndexStatus,
    pub(super) last_search: Option<newt_core::RetrievalResult>,
    pub(super) nav_session: newt_core::NavigatorSession,
    pub(super) where_is_index: Option<newt_core::WhereIsIndex>,
    pub(super) nav_warmup: Option<background_warmup::NavWarmup>,
}

pub(super) struct Plans {
    pub(super) retry_max: u32,
    pub(super) pending_retry: Option<PendingRetry>,
    pub(super) retry_budget: u32,
    pub(super) pending_plan_turn: Option<PendingPlanTurn>,
    pub(super) last_member_host: Option<crate::ShepherdHost>,
    pub(super) pending_shepherd: Option<crate::shepherd_run::ShepherdStart>,
    pub(super) pending_reapproval: Option<AwaitingApproval>,
    pub(super) waiting_plan: Option<WaitingPlan>,
    pub(super) repeated_failures: newt_core::loop_watch::RepeatedFailureWatch,
}

pub(super) struct Members {
    pub(super) worker_feedback: Option<newt_core::agentic::flock::triage::Triage>,
    pub(super) shepherd_host: Option<crate::ShepherdHost>,
    pub(super) flock_gate: crate::flock_intake::FlockTurnGate,
    pub(super) roster: Arc<newt_core::agentic::roster::Roster>,
    pub(super) flock: Option<Arc<newt_core::agentic::flock::Flock>>,
    pub(super) steering: Arc<newt_core::agentic::SessionSteeringInbox>,
}

/// Read-only inputs shared by the startup steps. The session owns the
/// configuration once all the launch decisions have succeeded.
pub(super) struct Launch<'a> {
    pub(super) cfg: &'a newt_core::ResolvedConfig,
    pub(super) rt: &'a tokio::runtime::Handle,
    pub(super) workspace: &'a str,
    pub(super) color: bool,
    pub(super) verbose: bool,
    pub(super) interactive: bool,
    pub(super) surface_is_rich: bool,
    pub(super) terminal_owns_turn: bool,
}

pub(super) struct Access {
    pub(super) permissions: Permissions,
    pub(super) workspace_settings: crate::workspace_launch::WorkspaceSession,
    pub(super) worktree_session: newt_core::worktree_adoption::WorktreeSession,
    pub(super) worker_feedback: Option<newt_core::agentic::flock::triage::Triage>,
    pub(super) smart_config: Option<newt_core::config::SmartHarnessConfig>,
    pub(super) smart_startup_caveats: newt_core::Caveats,
    pub(super) adoption_request: Option<String>,
}

/// The startup claim can reset the initial conversation, change its
/// preferences and select a different provider. Borrow only those parts
/// of the session before handing them to the turn loop.
pub(super) struct Restore<'a, 'session> {
    pub(super) context: &'a mut Context,
    pub(super) preferences: &'a mut Preferences,
    pub(super) backend: &'a mut Backend<'session>,
    pub(super) memory: &'a mut SessionMemory,
    pub(super) stores: &'a Stores<'session>,
    pub(super) worktree_session: &'a newt_core::worktree_adoption::WorktreeSession,
    pub(super) smart_sessions: &'a mut smart_sessions::Sessions,
    pub(super) lifecycle_session: &'a newt_core::lifecycle::SessionId,
}

struct Turn {
    herd_owner: Option<newt_core::agentic::flock::Owner>,
    herd_enabled: bool,
    task: String,
    model_input_origin: ModelInputOrigin,
    pane_intent: newt_core::operating_mode::PaneIntent,
    turn_posture: Option<ActivePosture>,
    prompt_intake: newt_core::agentic::PromptIntake,
    turn_operating_mode: OperatingMode,
    is_clarification_answer: bool,
}

// A handler yields the next step when it recognizes the command.
// Otherwise the next family gets a chance to handle it.
#[derive(Clone, Copy)]
struct Command<'a> {
    task: &'a str,
    body: &'a str,
}

type CommandResult = anyhow::Result<Option<Step>>;
use cycle::{run_until_exit, Exit, Step};

#[macro_use]
mod review;
#[macro_use]
mod switch_tab;
#[macro_use]
mod mcp_actions;
mod admission;
mod commit;
mod context_commands;
mod conversation_commands;
mod cycle;
mod diagnostics_commands;
mod finish;
mod general_commands;
mod grants_commands;
mod limits;
#[cfg(feature = "mesh")]
mod mesh;
#[cfg(feature = "rich-tui")]
mod model_panels;
mod navigation_commands;
mod operations_commands;
mod options;
mod persona_commands;
mod plan_commands;
mod psyche_commands;
mod read;
mod reply;
mod resume_commands;
mod roadmap_commands;
mod search_commands;
mod settings_commands;
mod slash;
mod startup_access;
mod startup_backend;
mod startup_context;
mod startup_history;
mod startup_mcp;
mod startup_stores;
mod startup_tools;
mod step;
mod turn;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
