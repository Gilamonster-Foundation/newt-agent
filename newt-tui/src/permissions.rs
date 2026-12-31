//! Interactive OCAP decisions. One typed [`newt_core::Question`] supplies both
//! terminal and web rendering, parsing, and the set of actions that may pass.

use std::io;
#[cfg(feature = "rich-tui")]
use std::io::IsTerminal as _;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::danger;
use crate::mint_operating_key;
use newt_core::agentic::{newt_line, print_newt};
use newt_core::interaction_adapter::{action_for_option, role_of, DECISION_CONTROL};
use newt_core::interaction_surface::{CommandReview, SurfaceInteraction};
use newt_core::markup::plain;
use newt_core::notes_scan::display_field;
use newt_core::tty::{
    modal_prompt_controls, read_prompt_window_line, ControlReader, Echo, PromptLine as ModalLine,
    PromptWindow, Terminal, MODAL_CONTROL_HINT, MODAL_INPUT_GLYPH,
};
use newt_policy::HumanQuestionOutcome;
#[path = "permissions_revoke.rs"]
mod revoke;
#[path = "permission_workflow.rs"]
mod workflow;
pub(crate) use newt_policy::PermissionAction as PromptChoice;
#[cfg(any(test, feature = "rich-tui"))]
pub(crate) use revoke::kinds_of as revoke_kinds;
pub(crate) use revoke::same_target;
#[cfg(any(test, feature = "rich-tui"))]
pub(crate) use workflow::remove_saved_grant;
pub(crate) use workflow::{load_session_grants, PermissionWorkflow};
// D0 (#1878): the legacy form is not named here at all any more. C0a moved
// rendering off it; C3c removed the web card's reconstruction; D0 moved the
// decode onto `newt_interaction::binding::resolve_typed` and deleted the
// reverse adapter. The `#[cfg(test)]` that stood here belonged to the
// `newt_core::Question` import beside it — both are gone, and these protocol
// types are production imports.
use newt_interaction::{
    Audience, ChoiceOption, Control, ControlId, ControlKind, InteractionDefinition,
    InteractionKind, OptionId, Requirement,
};

/// The reserved control id of the free-text form's single answer field.
///
/// Sibling of `interaction_adapter::DECISION_CONTROL`, kept here because
/// the free-text form is `newt-tui`'s, not the adapter's. D0 owns promoting
/// it when `request_user_input` moves onto the controller.
const ANSWER_CONTROL: &str = "answer";

// ---------------------------------------------------------------------------

/// Whether prompted permissions were explicitly enabled for this session.
pub(crate) fn permission_prompting_configured(
    env_flag: bool,
    tui: Option<&newt_core::TuiConfig>,
) -> bool {
    env_flag || tui.is_some_and(|t| t.permissions.prompt)
}

/// Match the trusted prefix of Config's base precedence. An ambient newt.toml
/// shadows user config while its own permissions are stripped as untrusted.
pub(crate) fn durable_permission_config_target(
    pinned: Option<std::path::PathBuf>,
    ambient_base_exists: bool,
    user: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    pinned.or(if ambient_base_exists { None } else { user })
}

const INTERACTIVE_PROMPT_DEFAULT: bool = true;

/// Headless/non-TTY and explicit-off are fail-closed; interactive defaults on.
pub(crate) fn should_prompt_permissions(
    configured_on: bool,
    explicit_off: bool,
    interactive: bool,
    headless: bool,
) -> bool {
    if headless || !interactive {
        return false;
    }
    if explicit_off {
        return false;
    }
    configured_on || INTERACTIVE_PROMPT_DEFAULT
}

pub(crate) fn reason_is_model_authored(req: &newt_policy::PermissionRequest) -> bool {
    // #2636 finding 4: use the typed harness_bound field, not the string prefix
    // check. The model can forge BOUND_REASON_PREFIX in its reason text; it
    // cannot set harness_bound, which is only set by execute_request_permissions.
    req.tool == "request_permissions" && !req.harness_bound
}

/// How long the gate waits for a web decision before failing closed.
///
/// **Load bearing, and until B0b-1 untested** (#1842): this must be
/// SHORTER than `ConversationStore::PERMISSION_REQUEST_TTL_NANOS`, or the
/// gate could still be waiting on an offer the store has already aged out
/// — and a decision could land against a row nothing will honour. The two
/// numbers used to live in different crates with nothing relating them
/// (a literal here, a constant there);
/// `b0b::the_gate_timeout_is_shorter_than_the_store_ttl` now asserts the
/// relationship instead of leaving it to coincidence.
pub(crate) const WEB_DECISION_TIMEOUT: Duration = Duration::from_secs(4 * 60);

/// One action this policy offers, already decided.
///
/// The POLICY half hands these to the MARSHALLING half. The split is what
/// lets tier and audience be consulted TOGETHER — they decide the action
/// list *and* the note text in the same branches, exactly as before — while
/// the construction of protocol records stays mechanical.
struct OfferedAction {
    action: PromptChoice,
    key: &'static str,
    label: &'static str,
}

/// May this request be answered with a session allow? The one rule the
/// form and the enforcement share: every Low grant, a `Build` grant (bounded by
/// its fence), and, at the terminal only, an interpreter the operator opted in.
/// An interpreter has no fence, so the web is never offered it. `terminal`
/// means the offer is scoped to the terminal alone.
fn session_allowable(
    req: &newt_policy::PermissionRequest,
    danger: &danger::DangerTable,
    terminal: bool,
) -> bool {
    danger.classify(req.kind, &req.target) == danger::DangerTier::Low
        || req.kind == newt_policy::DenialKind::Build
        || (terminal && danger.session_interpreter(req.kind, &req.target))
}

/// **The POLICY half** (B0a, #1841): which actions this `(tier, audience)`
/// pair offers, and the note that accompanies them.
///
/// This is a RESTRUCTURING of the old `permission_question_for`, not a
/// relocation: the high-tier arms produce genuinely different per-surface
/// text, and the durable grants are terminal-only, so tier and audience
/// must still be known simultaneously.
fn permission_policy(
    req: &newt_policy::PermissionRequest,
    danger: &danger::DangerTable,
    audience: Audience,
) -> (Vec<OfferedAction>, Option<String>) {
    use newt_policy::DenialKind;
    let tier = danger.classify(req.kind, &req.target);
    // ONE audience test, bound once. The A0 shape asked it twice; the two
    // asks were always the same question, so the ratchet baseline goes
    // DOWN by one branch rather than up.
    let terminal = matches!(audience, Audience::Terminal);

    let mut actions = vec![OfferedAction {
        action: PromptChoice::AllowOnce,
        key: "a",
        label: "allow once",
    }];
    // dec1-build-grant (F30): `Build` stays High tier — the blast-radius
    // banner below still fires — but IS session-allowable. It is not an
    // open-ended interpreter/broad-root grant; it is bounded by the
    // calibrated `build_tool_caveats` fence (workspace + toolchain reads,
    // workspace-only writes, network denied), the same confinement an
    // allow-once already grants. Refusing the session scope bought no extra
    // safety, only a prompt on every build/test/check in a session (up to 7
    // times observed in one run — NOTES-2483 F30).
    // #2595: the harness's own dependency fetch (`lifecycle` + net) is a
    // one-shot `cargo fetch`. A recorded session/permanent grant would flow
    // into `recalled_caveats` and widen the shell worker's net to crates.io,
    // which the prompt does not say. Offer allow-once/deny only.
    // #3187: a data-loss confirmation (#1191) is asked every time, so it is one-shot
    // too: a session allow would silence the next delete.
    let one_shot = req.operation_egress() || req.confirms_data_loss() || req.asks_every_call();
    if !one_shot && session_allowable(req, danger, terminal) {
        actions.push(OfferedAction {
            action: PromptChoice::AllowSession,
            key: "s",
            label: "session allow",
        });
        // #2535/#2524 PR1: every durable-store kind offers permanent allow
        // now, not just net — `persist_approve` signs whichever of
        // exec/fs/net the answer names into `approve.toml`.
        // An opted-in interpreter is session-allowable but stays High, so it
        // is never offered a durable grant.
        if terminal
            && tier == danger::DangerTier::Low
            && matches!(
                req.kind,
                DenialKind::Exec | DenialKind::FsRead | DenialKind::FsWrite | DenialKind::Net
            )
        {
            actions.push(OfferedAction {
                action: PromptChoice::AllowPermanent,
                key: "A",
                label: "Allow permanently (signs a durable grant)",
            });
        }
    }
    actions.push(OfferedAction {
        action: PromptChoice::Deny,
        key: "d",
        label: "deny",
    });
    if terminal {
        actions.push(OfferedAction {
            action: PromptChoice::DenyAlways,
            key: "D",
            label: "Deny for this session",
        });
        actions.push(OfferedAction {
            action: PromptChoice::DenyPermanent,
            key: "P",
            label: "Permanently deny",
        });
    }

    // `Audience` is `#[non_exhaustive]`, so this crate cannot match it
    // exhaustively and the wildcard is forced by the language rather than
    // chosen. The tripwire that a third variant needs thinking about lives
    // where the enum is DEFINED —
    // `newt_interaction::binding::model_fidelity` (#1837).
    let note = match (tier, audience) {
        (danger::DangerTier::High, Audience::Terminal) if req.kind == DenialKind::Build => Some(
            format!("confined build authority: session allow covers build/test/check for this workspace this session\n{MODAL_CONTROL_HINT}"),
        ),
        (danger::DangerTier::High, Audience::Web) if req.kind == DenialKind::Build => Some(
            format!("Confined build authority: session authorization is available.\n{MODAL_CONTROL_HINT}"),
        ),
        (danger::DangerTier::High, Audience::Terminal)
            if danger.session_interpreter(req.kind, &req.target) =>
        {
            Some(format!(
                "high-danger interpreter: session allow is on because [tui.permissions] session_interpreters lists it; never permanent\n{MODAL_CONTROL_HINT}"
            ))
        }
        (danger::DangerTier::High, Audience::Terminal) => Some(format!(
            "This permission can be allowed for one invocation only.\n{MODAL_CONTROL_HINT}"
        )),
        (danger::DangerTier::High, Audience::Web) => Some(format!(
            "High danger: session authorization is unavailable.\n{MODAL_CONTROL_HINT}"
        )),
        _ => Some(MODAL_CONTROL_HINT.into()),
    };
    (actions, note)
}

/// **The MARSHALLING half** (B0a, #1841): the policy's decisions as ONE
/// [`InteractionDefinition`].
///
/// This is the single form both surfaces build. The prompt text itself is
/// audience-independent; only the action list and the note are not.
pub(crate) fn permission_definition(
    req: &newt_policy::PermissionRequest,
    danger: &danger::DangerTable,
    audience: Audience,
) -> InteractionDefinition {
    permission_definition_with_default(req, danger, audience, PromptChoice::Deny).0
}

pub(crate) fn permission_interaction(
    req: &newt_policy::PermissionRequest,
    danger: &danger::DangerTable,
    configured_default: PromptChoice,
) -> SurfaceInteraction {
    let configured_default = if req.tool == "mcp connect"
        && req.kind == newt_policy::DenialKind::Net
        || matches!(
            configured_default,
            PromptChoice::AllowOnce | PromptChoice::Deny
        ) {
        configured_default
    } else {
        PromptChoice::Deny
    };
    let (definition, default) = if configured_default == PromptChoice::Deny {
        (
            permission_definition(req, danger, Audience::Terminal),
            PromptChoice::Deny,
        )
    } else {
        permission_definition_with_default(req, danger, Audience::Terminal, configured_default)
    };
    SurfaceInteraction::blocking(definition)
        .with_default_option(OptionId::new(default.as_str()).expect(WIRE_NAMES_ARE_OPTION_IDS))
}

fn permission_definition_with_default(
    req: &newt_policy::PermissionRequest,
    danger: &danger::DangerTable,
    audience: Audience,
    default: PromptChoice,
) -> (InteractionDefinition, PromptChoice) {
    use newt_policy::DenialKind;
    let (verb, axis) = match req.kind {
        DenialKind::Exec => ("run", "outside the granted exec allowlist"),
        DenialKind::FsRead => ("read", "outside the granted fs_read scope"),
        DenialKind::FsWrite => ("write", "outside the granted fs_write scope"),
        DenialKind::Net if req.tool == "mcp connect" => {
            ("reach", "MCP connection requires a named host grant")
        }
        DenialKind::Net => ("reach", "outside the granted net allowlist"),
        DenialKind::RemoteTool => ("call", "requires operator permission"),
        DenialKind::Build => ("build/test", "requires confined build authority"),
        // #3147: a data-loss confirmation (#1191) is asked even with git-write
        // authority, so it is neither a commit nor "outside the grant".
        DenialKind::GitWrite => match newt_policy::permissions::git_data_loss_action(&req.target) {
            Some(action) => (action, "asked even with git-write authority"),
            None => (
                "commit/stage via git",
                "outside the granted git-write authority",
            ),
        },
    };

    let axis = if req.tool == "request_permissions" {
        "model requested permission"
    } else {
        axis
    };

    let blast = match danger.blast_radius(req.kind, &req.target) {
        Some(line) => format!("{line}\n"),
        None => String::new(),
    };
    let reason = if req.reason.is_empty() {
        String::new()
    } else if reason_is_model_authored(req) {
        format!(
            "  model says (model-authored, unverified): \"{}\"\n",
            display_field(&req.reason)
        )
    } else if req.kind == DenialKind::Build && req.tool == "lifecycle" {
        // lifecycle_build_request escapes each field before it assembles
        // this list. Leave the reviewer's root-by-root scrolling intact.
        format!(
            "  ({})\n",
            newt_core::notes_scan::neutralize_for_display(&req.reason)
        )
    } else {
        format!("  ({})\n", display_field(&req.reason))
    };

    let (offered, note) = permission_policy(req, danger, audience);
    // A configured default cannot introduce an action the policy withheld.
    let default = if offered.iter().any(|offer| offer.action == default) {
        default
    } else {
        PromptChoice::Deny
    };
    let options = offered
        .into_iter()
        .map(|offer| ChoiceOption {
            // The WIRE name is the option's identity; the key is a
            // presentation affordance. Both survive, which is what makes
            // the adapter round trip field-identical.
            id: OptionId::new(offer.action.as_str()).expect(WIRE_NAMES_ARE_OPTION_IDS),
            role: role_of(offer.action),
            label: if offer.action == default {
                format!("{} (default)", offer.label)
            } else {
                offer.label.to_string()
            },
            key: offer.key.to_string(),
            aliases: Vec::new(),
        })
        .collect();

    let controls = vec![Control {
        id: ControlId::new(DECISION_CONTROL).expect(WIRE_NAMES_ARE_OPTION_IDS),
        kind: ControlKind::Choice { options },
        label: String::new(),
        // A permission prompt requires an answer; input loss is never consent.
        requirement: Requirement::Required,
    }];
    // DERIVED, not hardcoded (#1912). The offered actions vary by denial kind,
    // tier and audience, so a permission question may carry two options or
    // five. Hardcoding `Choice` labelled every TWO-action permission as a pick
    // from a displayed set when it is a binary decision — and the kind is
    // bound into the definition's identity, so the label was wrong in the
    // content-addressed record too.
    let kind = if newt_interaction::controls_are_decision_shaped(&controls) {
        InteractionKind::Confirm
    } else {
        InteractionKind::Choice
    };
    let mut definition = InteractionDefinition::new(
        kind,
        format!(
            "\u{2298} {} wants to {verb} `{}` \u{2014} {axis}.\n{blast}{reason}",
            display_field(&req.tool),
            display_field(&req.target)
        )
        .trim_end(),
        controls,
    );
    definition.note = note;
    (definition, default)
}

/// Why the `expect`s above cannot fire.
///
/// Every `PermissionAction` wire name, and `DECISION_CONTROL`, is drawn
/// from `[A-Za-z0-9_-]`, and that set is frozen.
/// `b0a::every_offered_action_is_a_valid_option_id` walks every
/// `(DenialKind, tier, audience)` combination this policy can produce and
/// asserts the definition builds, so this branch is unreachable rather
/// than merely unlikely.
const WIRE_NAMES_ARE_OPTION_IDS: &str =
    "every PermissionAction wire name is a valid option id (frozen set; see \
     b0a::every_offered_action_is_a_valid_option_id)";

/// The legacy typed form for one request, **for tests only**.
///
/// B0b-2 (#1846) took this off the production path; C0a (#1856) took
/// RENDERING off it too. What remains is a convenience for the tests that
/// assert on the adapted form — the alias/ambiguity parse properties, and
/// the web card's model reconstruction. Production reaches
/// `permission_definition` directly and renders it with
/// [`plain::render`].
/// The actions a definition offers, in presentation order.
#[cfg(test)]
pub(crate) fn offered_actions(definition: &InteractionDefinition) -> Vec<PromptChoice> {
    definition
        .controls
        .iter()
        .find_map(|c| match &c.kind {
            ControlKind::Choice { options } => Some(options),
            _ => None,
        })
        .map(|options| {
            options
                .iter()
                .filter_map(|o| action_for_option(o.id.as_str()))
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a definition offers `action`, by wire id.
///
/// D0 (#1878): replaces the `question_for` test helper, which reconstructed a
/// legacy `Question` through the now-deleted reverse adapter purely so a test
/// could ask "is this action offered". The definition answers that directly.
#[cfg(test)]
pub(crate) fn offers(definition: &InteractionDefinition, action: PromptChoice) -> bool {
    definition.controls.iter().any(|c| match &c.kind {
        ControlKind::Choice { options } => options.iter().any(|o| o.id.as_str() == action.as_str()),
        _ => false,
    })
}

/// Facade P1b: the production [`danger::DangerTable`] — the built-in
/// interpreter set plus this environment's broad fs roots (`$HOME` and the
/// current workspace dir), which a plain `[s]ession allow` must never grant
/// wholesale (§7-F3/F4). The env read happens once, here, at gate construction;
/// unit tests build a table by hand (`DangerTable::builtin().with_fs_root(...)`)
/// and never touch the real env (the no-real-fs-in-unit-tests rule).
pub(crate) fn production_danger_table() -> danger::DangerTable {
    let mut table = danger::DangerTable::builtin();
    if let Some(home) = std::env::var_os("HOME") {
        table = table.with_fs_root(std::path::PathBuf::from(home));
    }
    if let Ok(cwd) = std::env::current_dir() {
        table = table.with_fs_root(cwd);
    }
    table
}

/// The #1207 blessing judgment, exported as the ONE narrow seam `newt doctor
/// --sign-ocap` (newt-cli) needs from this subsystem: is an ocap-store target
/// high-danger by the production danger table? Passed to
/// [`newt_core::ocap_store::sign_approves`] as its `validate_approve`
/// predicate, so the blessing ceremony can never launder an interpreter or a
/// broad fs root into `approve.toml`. Fs classifies as a WRITE — the
/// conservative reading of a durable fs grant, and the table's High tier is
/// about broad roots on either axis. So this write-time fence is a SUPERSET of
/// the recall-time check (`recalled_grants` classifies by the grant's own
/// kind): anything recall would refuse, the writer already refused.
pub fn ocap_high_danger_predicate() -> impl Fn(newt_core::ocap_store::CapabilityClass, &str) -> bool
{
    let table = production_danger_table();
    move |class, target| {
        let kind = match class {
            newt_core::ocap_store::CapabilityClass::Exec => newt_policy::DenialKind::Exec,
            newt_core::ocap_store::CapabilityClass::Fs => newt_policy::DenialKind::FsWrite,
            newt_core::ocap_store::CapabilityClass::Net => newt_policy::DenialKind::Net,
        };
        table.classify(kind, target) == danger::DangerTier::High
    }
}

/// Read a terminal form. Unknown input and I/O failure fail closed.
///
/// **C0a (#1856): renders through [`plain::render`], not through the
/// semantic type.** The definition itself is what reaches the operator, so
/// the bytes displayed and the authority the answer is checked against are
/// the same value — there is no longer an intermediate form that could
/// drift from it.
///
/// The input glyph gets its OWN final line. `tty::modal::render` repaints
/// only the text after the last `\n`, so this composition is load bearing:
/// it is what makes a keystroke redraw the answer row rather than the menu.
pub(crate) fn prompt_permission_choice(
    w: &PromptWindow,
    interaction: &SurfaceInteraction,
) -> PromptChoice {
    let definition = &interaction.definition;
    let prompt = format!("{}\n{MODAL_INPUT_GLYPH}", plain::render(definition));
    // A permission menu offers visible options; there is nothing to mask.
    match read_prompt_window_line(w, &prompt, Echo::Chars) {
        Ok(ModalLine::Line(answer)) => {
            decode_answer(definition, interaction.answer_or_default(&answer))
        }
        Ok(ModalLine::Back) => PromptChoice::Back,
        Ok(ModalLine::Exit) => PromptChoice::Exit,
        Ok(ModalLine::Eof) | Err(_) => PromptChoice::Deny,
    }
}

/// Decode one operator keystroke to a candidate action.
///
/// **Deliberately still the adapter.** C0a extracts RENDERING; decoding
/// stays exactly where B0b-1 put it — `Question::parse`, reached through
/// `newt_interaction::binding::resolve_typed` — the ONE implementation of the
/// canonical-first / alias / ambiguity-denial rules, and the half
/// `NewtPolicy.PromptForm`'s Lean theorems and TLA+ `AuthorizationDisplayed`
/// govern (BHV-PROMPT-001).
///
/// D0 (#1878) moved that resolution out of `Question::parse` and into the
/// binding module rather than writing a second decoder against
/// `InteractionDefinition` — which would have been the third answer-parser
/// this slice's deletion gate exists to prevent. The rules did not change;
/// only where they live did, and now one place holds them.
///
/// **Fails closed with a CONSTANT, not with a role.** An unresolvable answer
/// denies, and the deny is `PromptChoice::Deny` written here — never an option
/// picked out of the definition by looking for `role == Deny`. A definition can
/// come from untrusted markup and `role` is author-assigned, so deriving the
/// failure mode from it would hand the author the failure mode (A3).
///
/// It denies rather than panicking because this runs with the operator's
/// answer already in hand; a panic here would take the session down
/// mid-decision.
/// The typed line resolved against the definition's own option set, or
/// `None` when it names no offered option.
///
/// Split out of [`decode_answer`] rather than duplicated: the key policy
/// ("a" is allow-once, "A" is allow-permanently, case-exact) lives in
/// `resolve_typed` and must have exactly one reader. The two callers differ
/// only in what they do with an unrecognized line.
fn resolve_answer(definition: &InteractionDefinition, answer: &str) -> Option<PromptChoice> {
    let options = definition.controls.iter().find_map(|c| match &c.kind {
        newt_core::ControlKind::Choice { options } => Some(options),
        _ => None,
    })?;
    newt_interaction::binding::resolve_typed(options, answer)
        .and_then(|option| action_for_option(option.as_str()))
}

fn decode_answer(definition: &InteractionDefinition, answer: &str) -> PromptChoice {
    // The TERMINAL-ONLY path, where the operator is blocked on answering and
    // a bare Enter is the documented "deny (default)".
    resolve_answer(definition, answer).unwrap_or(PromptChoice::Deny)
}

/// Everything `run_web_wait` touches outside the store and the window.
///
/// Bundled rather than passed loose because there are now four of them and
/// they are one idea: the world the wait loop runs against. Each exists so a
/// test can drive the loop with no terminal, no wall clock and no real sleep
/// — and, since C4b, no real stdout either, so "the losing operator was
/// told" is provable in the mocked tier rather than only in a PTY.
struct WebWaitIo<'a, 'w> {
    /// Re-arm the control reader; a fresh one after a transient failure.
    reacquire: &'a mut dyn FnMut() -> io::Result<Box<dyn ControlReader + 'w>>,
    /// The clock. Injected so deadline tests need no wall clock (#1953).
    now: &'a dyn Fn() -> Instant,
    /// Pace the loop.
    sleep: &'a mut dyn FnMut(Duration),
    /// Speak to the operator.
    notify: &'a mut dyn FnMut(&str),
}

/// What a losing terminal operator is told.
///
/// Pure, so the wording is testable without a terminal; the EMISSION is
/// proven separately by injecting the sink, because a message nobody sends
/// is the same defect as no message at all.
fn lost_to_web_message(mine: PromptChoice, winner: PromptChoice) -> String {
    format!(
        "the web answered first — `{}` was applied, not your `{}`",
        winner.as_str(),
        mine.as_str()
    )
}

/// The durable `approve.toml` entry a `[A]llow permanently` answer for
/// `(kind, target)` would write, or the refusal reason for a shape the store
/// must never accept (#2535/#2524 PR1).
///
/// `None` for a kind the durable store has no vocabulary for (`RemoteTool`,
/// `GitWrite`, `Build`) — those keep the session-only fallback. `Some(Err)`
/// for an exec target that names a path (contains a separator) without being
/// absolute: `agent-bridle-core`'s `ExecEntry.target` matches verbatim, so a
/// relative path like `./build.sh` would silently mean "whatever `./` is at
/// match time", never what the operator approved.
fn approve_entry_for(
    kind: newt_policy::DenialKind,
    target: &str,
) -> Option<Result<newt_core::ocap_store::ApproveEntry, String>> {
    use newt_core::ocap_store::ApproveEntry;
    match kind {
        newt_policy::DenialKind::Exec => {
            let is_path = target.contains('/') || target.contains('\\');
            if is_path && !std::path::Path::new(target).is_absolute() {
                return Some(Err(format!(
                    "permanent allow refused: `{target}` is a relative path — grant a \
                     bare command name or an absolute path instead"
                )));
            }
            Some(Ok(ApproveEntry::Exec {
                target: target.to_string(),
            }))
        }
        newt_policy::DenialKind::FsRead => Some(Ok(ApproveEntry::Fs {
            path: target.to_string(),
            write: false,
        })),
        newt_policy::DenialKind::FsWrite => Some(Ok(ApproveEntry::Fs {
            path: target.to_string(),
            write: true,
        })),
        newt_policy::DenialKind::Net => Some(Ok(ApproveEntry::Net {
            host: target.to_string(),
        })),
        newt_policy::DenialKind::RemoteTool
        | newt_policy::DenialKind::GitWrite
        | newt_policy::DenialKind::Build => None,
    }
}

/// The target `AllowPermanent`'s danger check and refusal notice should use:
/// for `FsRead`/`FsWrite`, the target [`newt_core::ocap_store::persist_approve`]
/// would actually normalize and write (#2524 follow-up item 2) — `/ws/..`
/// classified and named as `/`, never the raw string that hides how
/// dangerous the request is. Reuses `ocap_store`'s own normalizer (never a
/// second copy); falls back to the raw target when normalization itself
/// fails (a relative or climbing path) — that case is refused downstream by
/// `persist_approve`'s own check, with its own message. Exec/net targets are
/// not paths and pass through unchanged.
fn normalized_danger_target(kind: newt_policy::DenialKind, target: &str) -> String {
    match kind {
        newt_policy::DenialKind::FsRead | newt_policy::DenialKind::FsWrite => {
            newt_core::ocap_store::normalize_fs_path(target).unwrap_or_else(|_| target.to_string())
        }
        _ => target.to_string(),
    }
}

/// The notice for `AllowPermanent`'s "no root key resolves" fallback (#2524
/// follow-up item 1): names the ACTUAL configured path — or that none is
/// configured at all — rather than printing the literal word `key_path`,
/// which told the operator nothing about what to go check.
fn no_key_notice(key_path: Option<&std::path::Path>) -> String {
    let key_path_desc = key_path
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "no key_path configured".to_string());
    format!(
        "permanent allow unavailable (no root key at `{key_path_desc}` in this \
         session): granted for this session only — run `newt doctor` or restore \
         ~/.newt/identity.pem"
    )
}

/// Operator-facing axis name for the "permanently allowed" notice.
fn axis_label(kind: newt_policy::DenialKind) -> &'static str {
    match kind {
        newt_policy::DenialKind::Exec => "exec",
        newt_policy::DenialKind::FsRead => "fs (read)",
        newt_policy::DenialKind::FsWrite => "fs (write)",
        newt_policy::DenialKind::Net => "net",
        newt_policy::DenialKind::RemoteTool => "remote tool",
        newt_policy::DenialKind::GitWrite => "git write",
        newt_policy::DenialKind::Build => "build",
    }
}

fn decision_scope(choice: PromptChoice) -> &'static str {
    match choice {
        PromptChoice::AllowOnce => "once",
        PromptChoice::AllowSession => "session",
        PromptChoice::AllowPermanent => "permanent",
        PromptChoice::Deny => "once",
        PromptChoice::DenyAlways => "session",
        PromptChoice::DenyPermanent => "permanent",
        PromptChoice::Back | PromptChoice::Exit => "control",
    }
}

/// A small named-choice form for one question, as an interaction: the
/// decision shape a permission prompt has, offered to any asker with a few
/// named answers (a plan approval's yes / no / discuss). The first option is
/// the default a blank submission resolves to.
pub(crate) fn choice_form(
    question: &str,
    options: &[newt_policy::permissions::ChoiceSpec],
) -> SurfaceInteraction {
    terminal_choice_form(question, options, PromptChoice::AllowOnce)
}

fn terminal_choice_form(
    question: &str,
    options: &[newt_policy::permissions::ChoiceSpec],
    preference: PromptChoice,
) -> SurfaceInteraction {
    // A publication uses the ordinary terminal permission preference. Leave
    // the order and initial selection of unrelated questions alone.
    let publication = options == newt_policy::permissions::PUBLICATION_CHOICES;
    let default = if publication && preference != PromptChoice::AllowOnce {
        options
            .iter()
            .find(|option| option.id == PromptChoice::Deny.as_str())
    } else {
        options.first()
    };
    let choices: Vec<ChoiceOption> = options
        .iter()
        .map(|option| ChoiceOption {
            id: OptionId::new(option.id).expect(WIRE_NAMES_ARE_OPTION_IDS),
            role: option.role,
            label: if publication && Some(option) == default {
                format!("{} (default)", option.label)
            } else {
                option.label.to_string()
            },
            key: option.key.to_string(),
            aliases: Vec::new(),
        })
        .collect();
    let controls = vec![Control {
        id: ControlId::new(DECISION_CONTROL).expect(WIRE_NAMES_ARE_OPTION_IDS),
        kind: ControlKind::Choice { options: choices },
        label: String::new(),
        requirement: Requirement::Required,
    }];
    let kind = if newt_interaction::controls_are_decision_shaped(&controls) {
        InteractionKind::Confirm
    } else {
        InteractionKind::Choice
    };
    let definition = InteractionDefinition {
        note: Some(MODAL_CONTROL_HINT.into()),
        ..InteractionDefinition::new(kind, question.to_string(), controls)
    };
    let interaction = SurfaceInteraction::blocking(definition);
    match default {
        Some(option) => interaction
            .with_default_option(OptionId::new(option.id).expect(WIRE_NAMES_ARE_OPTION_IDS)),
        None => interaction,
    }
}

/// Keep cwd and shell source literal in both presentations. An indented code
/// block also protects filenames containing Markdown delimiters.
pub(crate) fn git_read_loop_form(command: &str, cwd: &str) -> SurfaceInteraction {
    use newt_core::notes_scan::neutralize_for_display;
    use newt_interaction::SemanticRole;
    use newt_policy::permissions::ChoiceSpec;
    let code = |text: &str| neutralize_for_display(text).replace('\n', "\n    ");
    let question = format!(
        "**Run this Git inventory loop once?**\n\nPaths resolve at run time. File writes and network access are blocked.\n\n**Working directory**\n\n    {}\n\n**Command**\n\n    {}",
        code(cwd), code(command)
    );
    let mut form = choice_form(
        &question,
        &[
            ChoiceSpec {
                id: "allow_once",
                label: "Allow once",
                key: "a",
                role: SemanticRole::Allow,
            },
            ChoiceSpec {
                id: "deny",
                label: "Deny",
                key: "d",
                role: SemanticRole::Deny,
            },
        ],
    );
    form.command_review = Some(CommandReview::GitReadLoop {
        command: command.to_owned(),
        cwd: cwd.to_owned(),
    });
    form
}

/// A question asked in free text ([`free_text_form`]) as transcript rows, for
/// after its dialog has closed. Only that form writes the prefix, so a text
/// field that a settings form presents (also a `Prompt`) leaves no
/// row: its label is the form's, not a question put to the operator.
///
/// Not the canonical text `present_in` returns: that carries the key hint,
/// which says nothing once the dialog is gone.
#[cfg(all(unix, feature = "rich-tui"))]
pub(crate) fn asked_rows(markdown: &str) -> Vec<Vec<u8>> {
    let Some(question) = markdown.strip_prefix(FREE_TEXT_PREFIX) else {
        return Vec::new();
    };
    question
        .lines()
        .enumerate()
        .map(|(n, line)| format!("{}{line}", if n == 0 { "?  " } else { "   " }).into_bytes())
        .collect()
}

/// What the plain projection puts before a free-text question. A boxed dialog
/// names itself in its border and drops this.
pub(crate) const FREE_TEXT_PREFIX: &str = "Prompt — ";

/// The free-text form for one question, as a definition.
///
/// Split out by C1 (#1862) so the SESSION can build the semantic form while
/// the TERMINAL renders it — the two now happen on different threads.
pub(crate) fn free_text_form(question: &str) -> InteractionDefinition {
    // C0a (#1856): the free-text form is an `InteractionDefinition` too, so
    // it renders through the ONE plain projection rather than through a
    // second type. A `Text` control contributes no choices line, so the
    // rendering is body + note. `Prompt —` names the transient input surface
    // in words: a bare leading `?` looked like stray punctuation, especially
    // when the actual question already ended in `?`.
    InteractionDefinition {
        note: Some(MODAL_CONTROL_HINT.into()),
        ..InteractionDefinition::new(
            InteractionKind::Prompt,
            format!("{FREE_TEXT_PREFIX}{question}"),
            vec![Control {
                id: ControlId::new(ANSWER_CONTROL).expect(
                    "`answer` is a valid control id (non-empty, drawn from \
                     [A-Za-z0-9_-]); it is a const, so this cannot vary at \
                     runtime",
                ),
                kind: ControlKind::Text,
                label: String::new(),
                requirement: Requirement::Required,
            }],
        )
    }
}

/// **The chat surface's terminal adapter**: `newt_core`'s one adapter, plus
/// the slash-command back-out.
///
/// F0a (#1922) moved the adapter itself down to
/// [`newt_core::interaction_terminal`], because it needed nothing from this
/// crate and `newt-cli`'s command flows had no route to the typed path while
/// it was `pub(crate)` here. What stayed is the only part that was ever
/// TUI-specific: a leading slash at a prompt is a COMMAND, not an answer, and
/// the operator is sent back to the chat prompt to use it. `newt dock
/// approve` has no chat prompt to be sent back to, which is exactly why this
/// half did not travel.
///
/// Back-out rather than refusal: `Cancelled` is what the core adapter already
/// reports for Esc, and a slash typed at a prompt means the same thing —
/// "not this, take me out".
pub(crate) fn present_on_terminal(
    w: &PromptWindow,
    interaction: &SurfaceInteraction,
) -> HumanQuestionOutcome {
    let outcome = newt_core::interaction_terminal::present_on_terminal(w, interaction);
    let (outcome, notice) = apply_chat_prompt_policy(interaction, outcome);
    if let Some(notice) = notice {
        w.notice(notice).ok();
    }
    outcome
}

/// Cockpit variant of [`present_on_terminal`]: the core terminal adapter
/// manually wraps only the immutable plain body to the available width. The
/// editable answer row stays unwrapped and anchored while this wrapper keeps
/// the chat-only slash-command policy in exactly one place.
///
/// `unix`, not just `rich-tui`: its sole caller is `cockpit::presenter`,
/// which is unix-only by construction (`openpty`/`dup2`/termios — see
/// `cockpit/mod.rs`). The gate follows the caller, not the platform, per
/// #1986's precedent for the same Windows-clippy shape
/// (`InlineTerminal::new`/`with_lease`) — an `#[allow(dead_code)]` here
/// would say "trust me" where the cfg says which caller, and goes stale the
/// moment a Windows cockpit lands.
#[cfg(all(unix, feature = "rich-tui"))]
pub(crate) fn present_on_terminal_with_width(
    w: &PromptWindow,
    interaction: &SurfaceInteraction,
    width: usize,
) -> (HumanQuestionOutcome, Option<&'static str>) {
    let outcome =
        newt_core::interaction_terminal::present_on_terminal_with_width(w, interaction, width);
    // The cockpit repaints the mounted chat region as soon as this blocking
    // window closes. Return the policy notice to that owner so it can commit
    // the row into durable transcript space after teardown; writing it through
    // `w` here would place it under the viewport and immediately erase it.
    apply_chat_prompt_policy(interaction, outcome)
}

pub(crate) const SLASH_COMMAND_PROMPT_NOTICE: &str =
    "(slash commands aren't answers; press Esc, then use the command at the chat prompt)";

/// The plan approval's discussion field. It is the one prompt where a slash
/// command is an answer: `/flock shepherd` there runs as at the chat prompt, and
/// the approval of the same plan is asked again (#3370).
pub(crate) const PLAN_DISCUSS_QUESTION: &str = "What should change? ";

pub(crate) fn apply_chat_prompt_policy(
    interaction: &SurfaceInteraction,
    outcome: HumanQuestionOutcome,
) -> (HumanQuestionOutcome, Option<&'static str>) {
    // The answer is inspected VERBATIM — leading/trailing whitespace can be
    // meaningful (an indented code line, a spacing-sensitive value, an
    // intentionally blank-but-submitted answer). Detection reads a trim_start
    // VIEW without mutating the answer.
    if let HumanQuestionOutcome::Answer(line) = &outcome {
        let discussing = interaction
            .definition
            .markdown
            .strip_prefix(FREE_TEXT_PREFIX)
            == Some(PLAN_DISCUSS_QUESTION);
        if is_slash_command_at_prompt(line)
            && !(discussing && crate::commands::settings::parse_shepherding(line).is_some())
        {
            return (
                HumanQuestionOutcome::Cancelled,
                Some(SLASH_COMMAND_PROMPT_NOTICE),
            );
        }
    }
    (outcome, None)
}

/// A leading-slash answer at a `request_user_input` prompt is a TUI command
/// intent, not an answer to hand to the model. Pure, so it's unit-testable.
fn is_slash_command_at_prompt(answer: &str) -> bool {
    answer.trim_start().starts_with('/')
}

#[cfg(test)]
#[path = "permissions_tests/slash_prompt_tests.rs"]
mod slash_prompt_tests;

#[cfg(test)]
#[path = "permissions_tests/build_grant_tests.rs"]
mod build_grant_tests;

#[cfg(test)]
#[path = "permissions_tests/session_interpreters.rs"]
mod session_interpreters_tests;

#[cfg(test)]
#[path = "permissions_tests/workspace_protection.rs"]
mod workspace_protection_tests;

#[cfg(test)]
#[path = "permissions_tests/operator_venv.rs"]
mod operator_venv_tests;

/// The existing protection checks, injectable without filesystem access.
pub(crate) trait PermissionProtection: Send + Sync {
    fn validate_caveats(&self, caveats: &newt_core::Caveats) -> anyhow::Result<()>;
    fn validate_request(&self, kind: newt_policy::DenialKind, target: &str) -> anyhow::Result<()>;
}

impl PermissionProtection for newt_core::workspace_protection::WorkspaceProtection {
    fn validate_caveats(&self, caveats: &newt_core::Caveats) -> anyhow::Result<()> {
        self.validate_caveats(caveats)
    }

    fn validate_request(&self, kind: newt_policy::DenialKind, target: &str) -> anyhow::Result<()> {
        self.validate_request(kind, target)
    }
}

/// Session decisions remain separate from the never-widened operating key.
#[derive(Default)]
pub(crate) struct PermissionPromptState {
    /// The whole chat owns one window, independent of the number of turns.
    pub(crate) generation: newt_policy::generation::SessionGeneration,
    /// Immutable operator resources excluded from all permission expansions.
    pub(crate) protection: Option<std::sync::Arc<dyn PermissionProtection>>,
    #[cfg(test)]
    decision_time: Option<&'static str>,
    #[cfg(test)]
    notices: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>,
    pub(crate) prompt_default: Option<PromptChoice>,
    /// Interpreters eligible for an explicit session grant in this chat.
    pub(crate) session_interpreters: Vec<String>,
    /// Trusted configured terminal MCP default; None uses the shipped choice.
    pub(crate) mcp_net_prompt_default: Option<PromptChoice>,
    /// Opt-in attach-surface decision channel; `None` uses the terminal.
    pub(crate) web_store: Option<newt_core::ConversationStore>,
    /// The workspace fence this session is confined to (B0b-1, #1842).
    ///
    /// Supplied by the CALLER and compared against the fence the offer
    /// carries, so `Refusal::WorkspaceMismatch` is a check that can fail
    /// rather than a tautology. Empty in tests that do not exercise the
    /// fence, which is why `authorize` compares two independently
    /// supplied values instead of one value with itself.
    pub(crate) workspace_key: String,
    session_grants: std::collections::BTreeSet<(newt_policy::DenialKind, String)>,
    /// `/venv use`: the exec grants of the venv the operator selected. They
    /// skip the danger filter, which guards against a model's prompt talking
    /// the operator into an interpreter; nobody prompted for these. A deny
    /// still beats them, and they never become durable.
    operator_venv_grants: std::collections::BTreeSet<(newt_policy::DenialKind, String)>,
    pub(crate) durable_grants: newt_core::durable_grants::GrantSet,
    /// Offer each kind of review once. Dismissing a command denial must
    /// not hide a later, actionable report about a missing write root.
    #[cfg(feature = "rich-tui")]
    pub(crate) denial_review_offered: bool,
    #[cfg(feature = "rich-tui")]
    pub(crate) missing_review_offered: bool,
    /// Invalid recalled approvals stay quarantined until the next session.
    rejected_durable_grants: std::cell::RefCell<newt_core::durable_grants::GrantSet>,
    session_denials: std::collections::BTreeSet<(newt_policy::DenialKind, String)>,
    /// Durable deny-only entries loaded at session start.
    persistent_denials: std::collections::BTreeSet<(newt_policy::DenialKind, String)>,
    /// One-shot grants carried from `request_permissions` to its retry.
    pending_once_grants: std::collections::BTreeSet<(newt_policy::DenialKind, String)>,
    pub(crate) decisions: Vec<newt_policy::PermissionRecord>,
    refusal_cause: Option<&'static str>,
    /// Durable approve/deny policy, read-only during the session.
    pub(crate) ocap_policy: newt_core::ocap_store::PolicySet,
    /// The config path `ocap_policy` was last loaded from: `/ocap audit` reads
    /// and rewrites the `approve.toml` beside it, the file actually in force.
    pub(crate) ocap_policy_config: Option<std::path::PathBuf>,
    /// Entries the last reload carried in from the session's own policy because
    /// the last reload did not verify them (`/ocap audit` marks their rows).
    pub(crate) carried_approvals: Vec<revoke::LiveApproval>,
    /// The grants `/permissions save` stored (`session-grants.age`) that this
    /// session recalled. They share `durable_grants` with `approve.toml` ones.
    pub(crate) saved_grants: newt_core::durable_grants::GrantSet,
}

/// Normalize legacy denials only; executable approvals stay exact.
pub(crate) fn exec_grant_basename(cmd: &str) -> &str {
    cmd.rsplit(['/', '\\'])
        .find(|p| !p.is_empty())
        .unwrap_or(cmd)
}

/// Whether an inherited ceiling can be shown to permit one request.
///
/// Only the four caveat axes can express authority, so only they can express a
/// *bound* on it. `RemoteTool` and `GitWrite` deliberately widen no axis
/// (`widen_caveats` skips both): a remote-tool allow means "proceed with this
/// call" and a git-write allow re-dispatches under a projected surface. That
/// makes them inexpressible in a signed ceiling — there is no axis in which to
/// read whether the parent granted them — so a delegated session **fails
/// closed** on both rather than treating "no axis to check" as "nothing to
/// check". `GitWrite` gets the sharper answer it can support: the ceiling's own
/// projected `GitCaveats`, the same predicate the preset floor already uses a
/// few lines below.
///
/// This is the fail-closed law applied to a gap in the vocabulary, not a
/// judgement that these two are dangerous. If a later axis makes either
/// expressible, this is the one place that changes.
fn ceiling_permits(
    ceiling: &newt_core::Caveats,
    kind: newt_policy::DenialKind,
    target: &str,
) -> bool {
    use newt_policy::caveats::CaveatsExt as _;
    match kind {
        newt_policy::DenialKind::Exec => ceiling.permits_exec(target),
        newt_policy::DenialKind::FsRead => ceiling.permits_fs_read(target),
        newt_policy::DenialKind::FsWrite => ceiling.permits_fs_write(target),
        newt_policy::DenialKind::Net => ceiling.permits_net(target),
        newt_policy::DenialKind::GitWrite => {
            newt_core::git_caveats::GitCaveats::from_session(ceiling).permits_commit()
        }
        newt_policy::DenialKind::RemoteTool => false,
        newt_policy::DenialKind::Build => {
            newt_core::confined_exec::build_tool_caveats(std::path::Path::new(target)).leq(ceiling)
        }
    }
}

/// Match the exact approved target, without treating a basename as a path grant.
///
/// One exception (dec1-build-grant, F30): a session `Build` grant — the
/// fully-fenced confined-build authority, `build_tool_caveats` — also covers a
/// later `Exec` request for a build-tool binary (`cargo`/`just`/`make`, see
/// [`newt_core::confined_exec::is_build_tool_exec`]). This is one-directional
/// on purpose: `lifecycle_build_request`'s doc comment is explicit that no
/// `Exec` grant (including `exec:cargo`) may silently acquire `Build`
/// authority. The reverse is safe — `Build` is the STRONGER, calibrated fence,
/// so a prior `Build` session grant already covers running that same tool
/// through the `run_command` / routed-`build_exec` lane. One session grant,
/// not three.
pub(crate) fn session_grant_covers(
    grants: &std::collections::BTreeSet<(newt_policy::DenialKind, String)>,
    req: &newt_policy::PermissionRequest,
) -> bool {
    grants.contains(&(req.kind, req.target.clone()))
        || (req.kind == newt_policy::DenialKind::Exec
            && newt_core::confined_exec::is_build_tool_exec(&req.target)
            && grants
                .iter()
                .any(|(kind, _)| *kind == newt_policy::DenialKind::Build))
}

/// dec1-build-grant round 2 (Reviewer, item 3): which session `Build` grant
/// covers a request running under `baseline` — the grant whose workspace
/// CONTAINS the call's cwd, not just the first `Build` grant found. A
/// multi-root session can hold more than one; clamping to the wrong
/// workspace's fence would deny (or, worse, over-grant) an otherwise-lawful
/// call. `baseline.fs_write` is the caller's own write scope for THIS call —
/// it is anchored to the effective cwd (`workspace_confined_caveats`,
/// `build_tool_caveats`), so a `Build` grant is a match when its workspace is
/// an ancestor of (or equal to) one of those write roots. Falls back to the
/// first `Build` grant found when nothing matches (the prior behavior) —
/// better an approximate clamp than none.
fn covering_build_grant_workspace<'a>(
    grants: &'a std::collections::BTreeSet<(newt_policy::DenialKind, String)>,
    baseline: &newt_core::Caveats,
) -> Option<&'a str> {
    let cwd_roots: Vec<&str> = match &baseline.fs_write {
        newt_core::Scope::Only(set) => set.iter().map(String::as_str).collect(),
        newt_core::Scope::All => Vec::new(),
    };
    let build_workspaces = || {
        grants
            .iter()
            .filter(|(kind, _)| *kind == newt_policy::DenialKind::Build)
            .map(|(_, ws)| ws.as_str())
    };
    build_workspaces()
        .find(|ws| {
            cwd_roots
                .iter()
                .any(|root| std::path::Path::new(root).starts_with(ws))
        })
        .or_else(|| build_workspaces().next())
}

/// Consume only the exact pending target; other requests leave it available.
pub(crate) fn take_pending_once(
    pending: &mut std::collections::BTreeSet<(newt_policy::DenialKind, String)>,
    req: &newt_policy::PermissionRequest,
) -> Option<(newt_policy::DenialKind, String)> {
    pending.take(&(req.kind, req.target.clone()))
}

impl PermissionPromptState {
    /// Keep a session's opt-in local to the gates and recalls it owns.
    pub(crate) fn danger_table(&self) -> danger::DangerTable {
        production_danger_table()
            .with_session_interpreters(self.session_interpreters.iter().cloned())
    }

    fn denied(&self, kind: newt_policy::DenialKind, target: &str) -> bool {
        let denied = |target: &str| {
            let key = (kind, target.to_string());
            self.rejected_durable_grants.borrow().contains(&key)
                || self.session_denials.contains(&key)
                || self.persistent_denials.contains(&key)
                || newt_core::ocap_store::evaluate_request(&self.ocap_policy, kind, target)
                    == Some(newt_core::ocap_store::Verdict::Deny)
        };
        // Older exec prompts stored basenames. Preserve those refusals when a
        // new prompt names an exact path, without widening any approval.
        denied(target)
            || (kind == newt_policy::DenialKind::Exec && denied(exec_grant_basename(target)))
    }

    /// Scope has no exclusions. Do not recall a broad grant that would let a
    /// denied target bypass the gate; leave independently configured authority
    /// unchanged. The same check rejects an unreplayable promotion snapshot.
    fn recall_conflicts_with_denial(&self, kind: newt_policy::DenialKind, target: &str) -> bool {
        use newt_core::ocap_store::Verdict;
        use newt_policy::DenialKind;
        let overlaps = |denied: &str| match kind {
            DenialKind::FsRead | DenialKind::FsWrite => newt_policy::caveats::permits_path(
                &newt_policy::caveats::Scope::only([target.to_string()]),
                denied,
            ),
            DenialKind::Exec => {
                target == exec_grant_basename(denied) || denied == exec_grant_basename(target)
            }
            _ => target == denied,
        };
        self.denied(kind, target)
            || self
                .session_denials
                .iter()
                .chain(&self.persistent_denials)
                .any(|(denied_kind, denied)| *denied_kind == kind && overlaps(denied))
            || self
                .ocap_policy
                .files
                .get(&Verdict::Deny)
                .is_some_and(|policy| match kind {
                    DenialKind::FsRead | DenialKind::FsWrite => {
                        policy.fs.iter().any(|entry| overlaps(&entry.path))
                    }
                    DenialKind::Exec => policy.exec.iter().any(|entry| overlaps(&entry.target)),
                    _ => false,
                })
    }

    fn recalled_grants<'a>(
        &'a self,
        danger: &'a danger::DangerTable,
    ) -> impl Iterator<Item = &'a (newt_policy::DenialKind, String)> {
        self.recalled_grants_with(danger, true)
    }

    /// `quarantine = false` filters exactly as the committing form does but
    /// leaves `rejected_durable_grants` (and stderr) untouched (#2959).
    fn recalled_grants_with<'a>(
        &'a self,
        danger: &'a danger::DangerTable,
        quarantine: bool,
    ) -> impl Iterator<Item = &'a (newt_policy::DenialKind, String)> {
        let session = self.session_grants.iter().filter(move |(kind, target)| {
            danger.classify(*kind, target) != danger::DangerTier::High
                || danger.session_interpreter(*kind, target)
        });
        let durable = self.durable_grants.iter().filter(move |(kind, target)| {
            danger.classify(*kind, target) != danger::DangerTier::High
        });
        // The operator's selection still obeys denials and workspace protection.
        session
            .chain(durable)
            .chain(&self.operator_venv_grants)
            .filter(move |(kind, target)| {
                !self.recall_conflicts_with_denial(*kind, target)
                    && self.protection.as_ref().is_none_or(|guard| {
                        match guard.validate_request(*kind, target) {
                            Ok(()) => true,
                            Err(error) => {
                                if quarantine {
                                    self.reject_durable_grant(*kind, target, &error);
                                }
                                false
                            }
                        }
                    })
            })
    }

    /// Replace the operator's `/venv use` exec grants: the venv's executables,
    /// or nothing for `/venv off`.
    pub(crate) fn set_operator_venv_grants(&mut self, targets: impl IntoIterator<Item = String>) {
        self.operator_venv_grants = targets
            .into_iter()
            .map(|target| (newt_policy::DenialKind::Exec, target))
            .collect();
    }

    /// Fold this session's VERIFIED OCAP approve-store entries (#2524 item 1:
    /// `~/.newt/ocap/approve.toml`, signed by the operator's root key) into
    /// the recalled durable grants — the same `durable_grants` set the v1
    /// `/permissions` promotion writes, so a signed store entry reaches
    /// [`Self::recalled_caveats`] (and hence a spawned MCP child's caveats,
    /// `chat.rs`'s `startup_caveats`) exactly like a promoted durable grant.
    ///
    /// `self.ocap_policy` must already be the output of
    /// [`newt_core::ocap_store::load_store`], which drops any unsigned or
    /// bad-signature `approve.toml` entry loudly at load (fail-closed); this
    /// only re-shapes whatever survived that check
    /// ([`newt_core::ocap_store::approved_grants`] is a pure re-listing), so
    /// it can never itself widen past what the signature covers. Called at
    /// session start, and again after every mid-session `AllowPermanent`
    /// reload ([`newt_core::ocap_store::persist_approve`]'s caller).
    /// Returns the number of grants folded in, for the session-start
    /// permission-log line (#2532 review, item 3).
    ///
    /// **Deliberately monotonic** (#2524 follow-up item 4): this only ever
    /// `extend`s `durable_grants`, never rebuilds it from the current fold.
    /// If a later reload drops an entry that an earlier one admitted (the
    /// operator hand-edited or truncated `approve.toml` mid-session, or a
    /// previously-valid signature somehow stopped verifying), that entry's
    /// grant is kept for the rest of THIS session rather than revoked live.
    /// This is the same posture as a promoted durable grant or a session
    /// grant: authority admitted once under verification is not silently
    /// clawed back mid-turn. It is also the only option available here
    /// without a wider change — `durable_grants` is a flat
    /// `(DenialKind, String)` set shared with the legacy `/permissions`
    /// promotion path (`recalled_grants`), so nothing at this call site can
    /// tell an ocap-sourced entry apart from one promoted another way in
    /// order to rebuild just its own contribution; a full rebuild here would
    /// risk dropping grants this function never added. Revocation of a
    /// dropped `approve.toml` entry takes effect on the NEXT session start,
    /// where `ocap_policy`/`durable_grants` are rebuilt fresh from `load_store`.
    pub(crate) fn fold_ocap_approvals(&mut self) -> usize {
        let grants = newt_core::ocap_store::approved_grants(&self.ocap_policy);
        let count = grants.len();
        self.durable_grants.extend(grants);
        count
    }

    pub(crate) fn recalled_caveats(
        &self,
        base: &newt_core::Caveats,
        ceiling: Option<&newt_core::Caveats>,
    ) -> anyhow::Result<newt_core::Caveats> {
        self.recall(base, ceiling, true)
    }

    /// The caveats `recalled_caveats` would return, without committing any
    /// quarantine: a grant that fails validation is skipped for this call only
    /// and stays eligible for the next one (#2959 preview).
    pub(crate) fn peek_recalled_caveats(
        &self,
        base: &newt_core::Caveats,
        ceiling: Option<&newt_core::Caveats>,
    ) -> anyhow::Result<newt_core::Caveats> {
        self.recall(base, ceiling, false)
    }

    fn recall(
        &self,
        base: &newt_core::Caveats,
        ceiling: Option<&newt_core::Caveats>,
        quarantine: bool,
    ) -> anyhow::Result<newt_core::Caveats> {
        // Invalid configured authority is still fatal. Only recalled durable
        // approvals can be discarded, and only before committing their widening.
        let clamp = |policy: newt_core::Caveats| {
            ceiling.map_or_else(|| policy.clone(), |ceiling| policy.meet(ceiling))
        };
        let mut policy = clamp(base.clone());
        self.validate_caveats(&policy)?;
        for (kind, target) in self.recalled_grants_with(&self.danger_table(), quarantine) {
            let candidate = clamp(newt_policy::widen_caveats(
                &policy,
                &[(*kind, target.clone())],
            ));
            match self.validate_caveats(&candidate) {
                Ok(()) => policy = candidate,
                Err(_) if !quarantine && self.durable_grants.contains(&(*kind, target.clone())) => {
                }
                Err(error) if quarantine && self.reject_durable_grant(*kind, target, &error) => {}
                Err(error) => return Err(error),
            }
        }
        self.bound_session(policy)
    }

    fn reject_durable_grant(
        &self,
        kind: newt_policy::DenialKind,
        target: &str,
        error: &anyhow::Error,
    ) -> bool {
        let grant = (kind, target.to_owned());
        if !self.durable_grants.contains(&grant) {
            return false;
        }
        let mut rejected = self.rejected_durable_grants.borrow_mut();
        let reported = rejected.iter().any(|(_, path)| path == target);
        rejected.insert(grant);
        if !reported {
            let reason = error.to_string();
            let suffix = format!("; {}", newt_core::ocap_store::REPAIR_HINT);
            let reason = reason.strip_suffix(&suffix).unwrap_or(&reason);
            eprintln!("warning: dropped durable grant {target:?} for this session: {reason:?}; inspect ~/.newt/ocap/approve.toml; {}", newt_core::ocap_store::REPAIR_HINT);
        }
        true
    }

    fn bound_session(&self, policy: newt_core::Caveats) -> anyhow::Result<newt_core::Caveats> {
        use newt_policy::CaveatsExt as _;
        let generation = self.generation.current();
        anyhow::ensure!(
            policy.permits_generation(generation),
            "permission belongs to a different session generation"
        );
        if self.session_grants.is_empty() {
            return Ok(policy);
        }
        Ok(policy.for_generation(generation))
    }

    fn widen_caveats(
        &self,
        base: &newt_core::Caveats,
        grants: &[(newt_policy::DenialKind, String)],
    ) -> newt_core::Caveats {
        newt_policy::widen_caveats(base, grants)
    }

    fn validate_caveats(&self, caveats: &newt_core::Caveats) -> anyhow::Result<()> {
        if let Some(protection) = &self.protection {
            protection.validate_caveats(caveats)?;
        }
        Ok(())
    }

    pub(crate) fn retained_net_hosts(&self) -> Vec<String> {
        self.recalled_grants(&self.danger_table())
            .filter(|(kind, _)| *kind == newt_policy::DenialKind::Net)
            .map(|(_, target)| target.clone())
            .collect()
    }

    pub(crate) fn session_allow_count(&self) -> usize {
        self.session_grants.len()
    }

    /// Record a launch `Build` grant for `workspace` (issue #3612): canonicalize
    /// the workspace and insert the `(Build, canonical)` pair into
    /// `session_grants`, the same standing authority a "session allow" answer to
    /// the first build prompt records. Returns the canonical path, so the caller
    /// can log a matching `allow-build` record.
    pub(crate) fn grant_launch_build(
        &mut self,
        workspace: &std::path::Path,
    ) -> std::io::Result<String> {
        let canonical = std::fs::canonicalize(workspace)?;
        let target = canonical.to_string_lossy().into_owned();
        self.session_grants
            .insert((newt_policy::DenialKind::Build, target.clone()));
        Ok(target)
    }

    pub(crate) fn terminal_default(&self) -> PromptChoice {
        self.prompt_default.unwrap_or(PromptChoice::AllowOnce)
    }

    /// Load the persistent denylist from `path` into a fresh state (#904). A
    /// missing file yields an empty denylist. Called once at session start.
    pub(crate) fn with_persistent_denials(path: Option<&std::path::Path>) -> Self {
        let persistent_denials = path
            .map(|p| newt_policy::load_denials(p).into_iter().collect())
            .unwrap_or_default();
        Self {
            persistent_denials,
            ..Self::default()
        }
    }
}

/// Prompts, records, and re-mints from the user root without widening the live key.
pub(crate) struct PromptPermissionGate<
    'a,
    F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice,
> {
    /// Owned by this turn gate; dropping it expires every unused approval.
    /// Exact command/cwd content identities, never basename aliases or standing grants.
    pub(crate) pending_command_retries: std::collections::BTreeMap<
        (newt_identity::RawContentId, newt_identity::RawContentId),
        Vec<(newt_policy::DenialKind, String)>,
    >,
    pub(crate) state: &'a mut PermissionPromptState,
    /// Enforced caveats at turn start.
    pub(crate) base: newt_core::Caveats,
    pub(crate) key_path: Option<std::path::PathBuf>,
    pub(crate) conversation_id: String,
    pub(crate) log_path: Option<std::path::PathBuf>,
    pub(crate) denials_path: Option<std::path::PathBuf>,
    /// The trusted config this session writes to, `None` when an ambient
    /// `newt.toml` shadows it. It decides whether "Allow permanently" is
    /// offered a store. Which store is `ocap_policy_config`'s (#3699).
    pub(crate) config_path: Option<std::path::PathBuf>,
    /// Re-applied after widening so grants cannot pierce a named preset.
    pub(crate) preset_clamp: Option<newt_core::Caveats>,
    /// Immutable inherited ceiling, independent of the current posture.
    pub(crate) delegation: Option<&'a newt_identity::VerifiedDelegation>,
    pub(crate) danger: danger::DangerTable,
    pub(crate) color: bool,
    pub(crate) verbose: bool,
    /// Whether interactive AUTHORIZATION prompting is enabled this session. This
    /// is ORTHOGONAL to whether a human is present: the gate is built whenever
    /// the session has a usable TTY, so `ask_question` (the human-question seam)
    /// stays available even when this is false. When false, [`Self::ask`] denies
    /// every request immediately WITHOUT opening a prompt — disabling permission
    /// prompts must never erase the operator from `request_user_input`.
    pub(crate) authorization_prompts_enabled: bool,
    pub(crate) web_decision_timeout: Duration,
    /// Nested-form controls feed the same turn cancellation path as the watcher.
    pub(crate) cancel: Option<&'a AtomicBool>,
    pub(crate) exit: Option<&'a AtomicBool>,
    pub(crate) ask_human: F,
    /// **C1 (#1862): how this gate reaches the surface that owns the terminal.**
    ///
    /// `Some` under the two-thread split (`run_chat`): the session asks the UI
    /// thread, which acquires the `PromptWindow`. `None` where the gate IS on
    /// the terminal-owning thread — the single-threaded CLI entry points —
    /// and may take it directly. Those are two situations, not two
    /// implementations of one situation: the rendering and the read happen in
    /// `present_on_terminal` either way.
    ///
    /// `&dyn Fn` rather than a second generic parameter, so adding the seam
    /// does not propagate a type parameter through every construction site.
    pub(crate) ask_surface: Option<&'a dyn Fn(&SurfaceInteraction) -> HumanQuestionOutcome>,
    /// A web-shared decision keeps its CAS wait on the session while its
    /// terminal owner lends the modal rows and parks until this loan closes.
    #[cfg(feature = "rich-tui")]
    pub(crate) open_panel: Option<&'a dyn Fn(u16) -> Option<crate::session_worker::PanelWindow>>,
}

/// Only the direct, terminal-owning route uses stdout. A mounted cockpit
/// instead lends its rows before `PanelWindow::prompt_window` acquires input.
fn direct_authorization_window() -> PromptWindow {
    Terminal::suspend_for_prompt(newt_core::tty::TerminalTaker::PermissionAuthorization)
}

impl<F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice> PromptPermissionGate<'_, F> {
    pub(crate) fn retained_net_hosts(&self) -> Vec<String> {
        self.state.retained_net_hosts()
    }

    /// Reuse the permission gate for MCP startup, preserving the lifetime of
    /// the operator's grant without changing the session capability.
    pub(crate) fn ask_mcp_net_grant(
        &mut self,
        request: &newt_policy::PermissionRequest,
    ) -> Option<(newt_core::Caveats, Vec<String>, bool)> {
        if request.kind != newt_policy::DenialKind::Net {
            return None;
        }
        match newt_policy::PermissionGate::ask(self, std::slice::from_ref(request)) {
            newt_policy::PermissionDecision::Allow(caveats) => {
                use newt_policy::CaveatsExt as _;
                if !caveats.permits_net(&request.target) {
                    return None;
                }
                let mut hosts: Vec<_> = self
                    .state
                    .recalled_grants(&self.danger)
                    .filter(|(kind, _)| *kind == newt_policy::DenialKind::Net)
                    .filter(|(_, host)| caveats.permits_net(host))
                    .map(|(_, host)| host.clone())
                    .collect();
                if !hosts.contains(&request.target) {
                    hosts.push(request.target.clone());
                }
                Some((
                    caveats,
                    hosts,
                    session_grant_covers(&self.state.session_grants, request)
                        || self
                            .state
                            .durable_grants
                            .contains(&(request.kind, request.target.clone())),
                ))
            }
            newt_policy::PermissionDecision::Deny => None,
        }
    }

    /// Record one decision: into the session list (for `/permissions`) and
    /// appended to the durable log. A log-write failure is reported but
    /// never blocks the decision — the record is a review artifact, not a
    /// gate.
    fn record(
        &mut self,
        req: Option<&newt_policy::PermissionRequest>,
        decision: &str,
        scope: &str,
        reason: Option<&str>,
    ) {
        #[cfg(test)]
        let ts_claim = self
            .state
            .decision_time
            .map(str::to_owned)
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
        #[cfg(not(test))]
        let ts_claim = chrono::Utc::now().to_rfc3339();
        let rec = newt_policy::PermissionRecord {
            ts_claim,
            conversation_id: self.conversation_id.clone(),
            tool: req.map_or("permission_gate", |r| r.tool.as_str()).into(),
            kind: req.map_or("", |r| r.kind.as_str()).into(),
            target: req.map_or("", |r| r.target.as_str()).into(),
            decision: decision.into(),
            scope: scope.into(),
            reason: reason.map(str::to_owned),
        };
        if let Some(path) = self.log_path.as_deref() {
            if let Err(e) = newt_core::permission_journal::append_record(path, rec.clone()) {
                print_newt(
                    &format!("warning: permission log write failed: {e}"),
                    self.color,
                    self.verbose,
                );
            }
        }
        self.state.decisions.push(rec);
    }

    /// Derive the final policy without reading keys or recording a decision.
    fn policy_with_grants(
        &self,
        base: &newt_core::Caveats,
        once_grants: &[(newt_policy::DenialKind, String)],
    ) -> anyhow::Result<newt_core::Caveats> {
        let mut grants: Vec<(newt_policy::DenialKind, String)> =
            self.state.recalled_grants(&self.danger).cloned().collect();
        grants.extend(once_grants.iter().cloned());
        let mut policy = self.state.widen_caveats(base, &grants);
        // Re-clamping is load-bearing: widening may repopulate an emptied scope.
        if let Some(clamp) = &self.preset_clamp {
            policy = policy.meet(clamp);
        }
        // The inherited ceiling clamps AFTER the preset and independently of
        // it. A preset is a posture the operator can name off; a delegation is
        // authority this session was never granted in the first place, so an
        // operator sitting at this prompt cannot approve past it — approving
        // what you do not hold is amplification, not consent. This is the same
        // widening path `preset_clamp` guards, which is why the clamp belongs
        // here rather than only at `establish`: `mint` re-derives caveats from
        // `base` plus grants, so a ceiling applied only at session start would
        // be re-widened away on the first granted prompt.
        if let Some(d) = self.delegation {
            policy = policy.meet(d.caveats());
        }
        self.state.validate_caveats(&policy)?;
        self.state.bound_session(policy)
    }

    /// Re-mint baseline plus grants from the root; never widen the live key.
    fn mint(
        &self,
        base: &newt_core::Caveats,
        once_grants: &[(newt_policy::DenialKind, String)],
    ) -> anyhow::Result<newt_core::Caveats> {
        let policy = self.policy_with_grants(base, once_grants)?;
        // A delegated session never re-roots a grant through the operator key.
        if self.delegation.is_some() {
            return Ok(policy);
        }
        let policy = match self
            .key_path
            .as_deref()
            .and_then(|p| mint_operating_key(p, &policy).ok())
        {
            Some(key) => newt_identity::enforced_caveats_at(&key, self.state.generation.current())?,
            None => policy,
        };
        // Key creation can resolve a previously absent name. Check the actual
        // returned authority again, rather than relying on the pre-mint shape.
        self.state.validate_caveats(&policy)?;
        Ok(policy)
    }

    /// Live policy, through the same grant and delegation clamps as tool calls.
    pub(crate) fn current_caveats(&self) -> anyhow::Result<newt_core::Caveats> {
        self.mint(&self.base, &[])
    }

    /// Publish the same typed form the web renders and poll for its answer.
    fn await_web_decision(
        &self,
        store: &newt_core::ConversationStore,
        req: &newt_policy::PermissionRequest,
        _review: Option<newt_policy::permissions::ShellReview<'_>>,
    ) -> (PromptChoice, &'static str) {
        // B0b-2 (#1846): publish the OFFER — the definition AND the instance
        // that binds it — so the answer is validated against the offer that
        // was actually published, not one minted at answer time.
        // C4b (#1944): the offer is open to BOTH surfaces, and its option set
        // is scoped to the NARROWER of them.
        //
        // #1894 framed this as publishing the terminal SUPERSET and having
        // each view filter what it renders. The inverse is smaller and
        // safer. One instance means one definition, because the definition
        // digest is inside the instance's `ContentId` — so the choice is
        // which audience's option set both surfaces share. Scoping to the
        // INTERSECTION makes every rendered option answerable by whoever is
        // looking at it, which turns `binding.rs:462`'s `ActionNotEligible`
        // from a backstop that fires in normal use into a refusal that is
        // unreachable by construction. The superset would instead put
        // `Allow permanently` on the web card and refuse it on submit — a
        // button that always fails, which is #1536's defect, not a cosmetic
        // one.
        //
        // Nothing regresses. Until now the terminal operator could not
        // answer AT ALL while the web was attached — only Back/Exit — so
        // gaining allow-once / session / deny is a strict improvement over
        // zero. The durable actions (`A`, `D`, `P`) remain available on the
        // web-detached path, where they always were. Widening the offer to
        // carry them for BOTH surfaces means a per-view render filter and
        // moving the web card's goldens; that is a separate slice with its
        // own visible change, not a rider on this one.
        let definition = permission_definition(req, &self.danger, Audience::Web);
        // D0 (#1878): the renderability precondition that stood here is GONE,
        // on the authority of its own comment — "this is a renderability
        // PRECONDITION, and it retires with C3's removal of the
        // reconstruction". C3c (#1870) removed that reconstruction: the web
        // builds its card from the `InteractionDefinition` directly, so there
        // is no longer a legacy form it could fail to reconstruct. The check
        // was guarding a rendering path that no longer exists.
        let tier = if self.danger.classify(req.kind, &req.target) == danger::DangerTier::High {
            newt_core::interaction_offer::OfferDanger::High
        } else {
            newt_core::interaction_offer::OfferDanger::Low
        };
        let request_id = match store.publish_interaction_offer(
            &self.conversation_id,
            &definition,
            tier,
            &[Audience::Terminal, Audience::Web],
        ) {
            Ok(id) => id,
            Err(_) => return (PromptChoice::Deny, "web-unavailable"),
        };
        #[cfg(feature = "rich-tui")]
        let interaction = {
            let mut displayed = definition.clone();
            let context = "You or the web may answer; whoever answers first decides.";
            displayed.note = Some(match displayed.note.take() {
                Some(note) => format!("{context}\n{note}"),
                None => context.into(),
            });
            let mut interaction = SurfaceInteraction::blocking(displayed);
            interaction.attach_shell_review(_review);
            interaction
        };
        #[cfg(feature = "rich-tui")]
        let panel = self.open_panel.and_then(|open| {
            let size = crossterm::terminal::size().unwrap_or((80, 24));
            open(crate::interaction_view::requested_rows(&interaction, size))
        });
        #[cfg(feature = "rich-tui")]
        if self.open_panel.is_some() && panel.is_none() {
            // A cockpit that could not lend its rows still owns stdin. Close
            // our offer through the same CAS, preserving any web winner.
            return self
                .web_abort_choice(
                    store,
                    &self.conversation_id,
                    &request_id,
                    PromptChoice::Deny,
                )
                .unwrap_or((PromptChoice::Deny, "web-unavailable"));
        }
        // Acquire stdin only after the terminal owner has parked and lent its
        // rows. The window drops before the panel loan releases that owner.
        #[cfg(feature = "rich-tui")]
        let window = match panel.as_ref() {
            Some(panel) => match panel.prompt_window() {
                Ok(window) => window,
                Err(_) => {
                    return self
                        .web_abort_choice(
                            store,
                            &self.conversation_id,
                            &request_id,
                            PromptChoice::Deny,
                        )
                        .unwrap_or((PromptChoice::Deny, "web-unavailable"));
                }
            },
            None => direct_authorization_window(),
        };
        #[cfg(not(feature = "rich-tui"))]
        let window = direct_authorization_window();
        let w = &window;
        #[cfg(feature = "rich-tui")]
        if panel.is_some() || (io::stdin().is_terminal() && io::stdout().is_terminal()) {
            let mut layouts = crate::interaction_view::Layouts::new(&interaction);
            let windows = layouts.open();
            #[cfg(unix)]
            let _mouse = match &panel {
                Some(p) => p.output().ok().map(crate::mouse::MouseSink::Tty),
                None => Some(crate::mouse::MouseSink::Stdout),
            }
            .and_then(|sink| {
                crate::mouse::MouseCaptureGuard::enable_drag(
                    sink,
                    panel.as_ref().is_none_or(|p| p.mouse_enabled()),
                )
            });
            let mut notices = Vec::new();
            let result = self.run_web_wait(
                store,
                &request_id,
                &definition,
                w,
                &mut WebWaitIo {
                    reacquire: &mut || {
                        crate::interaction_view::reader_for_shared_decision(
                            panel.as_ref(),
                            &interaction,
                            &windows,
                        )
                        .map(|reader| Box::new(reader) as Box<dyn ControlReader + '_>)
                    },
                    now: &Instant::now,
                    sleep: &mut std::thread::sleep,
                    notify: &mut |message| notices.push(message.to_string()),
                },
            );
            // The reader has now erased its standalone viewport. A loaned
            // viewport is still mounted, so its owner captures these rows and
            // commits them after removing the modal and restoring the composer.
            for message in notices {
                self.notice(panel.is_none().then_some(w), &message);
            }
            return result;
        }
        let note = definition
            .note
            .as_deref()
            .map_or(MODAL_CONTROL_HINT.to_string(), |note| {
                if note.contains(MODAL_CONTROL_HINT) {
                    note.to_string()
                } else {
                    format!("{note}\n{MODAL_CONTROL_HINT}")
                }
            });
        // C4b (#1944): RENDER the offer, not just an "awaiting…" line.
        //
        // The operator can now answer this, and a capability nobody can see
        // is the failure this epic keeps paying for. Until now the terminal
        // showed only that it was waiting, because waiting was all it could
        // do. It shows the options because it can now act on them, through
        // the same canonical projection the terminal-only path renders (C0a)
        // — one definition, one rendering, whichever surface is looking.
        w.notice(&newt_line(
            &format!(
                "{}\n`{}` — you or the web; whoever answers first decides.\n{note}",
                plain::render(&definition),
                display_field(&req.target)
            ),
            self.color,
            self.verbose,
        ))
        .ok();
        // Delegate the wait loop to the injectable core so reader-recovery is
        // unit-testable with a scripted reader, a fake clock, and a no-op sleep.
        self.run_web_wait(
            store,
            &request_id,
            &definition,
            w,
            &mut WebWaitIo {
                reacquire: &mut move || {
                    modal_prompt_controls(w).map(|r| Box::new(r) as Box<dyn ControlReader + '_>)
                },
                now: &Instant::now,
                sleep: &mut std::thread::sleep,
                notify: &mut |message| {
                    w.notice(&newt_line(message, self.color, self.verbose)).ok();
                },
            },
        )
    }

    /// The web-decision wait loop with an INJECTABLE control-reader lifecycle.
    ///
    /// A transient terminal read error must never permanently disable local
    /// controls (the defect this replaces set `controls = None` forever after a
    /// single error). Here the reader runs a small state machine:
    /// `Live` → poll it; an [`io::ErrorKind::Interrupted`] error is transient and
    /// retries the SAME reader; any other error drops it and moves to `Retrying`
    /// (emitting at most one concise warning), which re-arms via `reacquire` at a
    /// bounded `reacquire_backoff` cadence — never busy-spinning. The gate is
    /// only built for an interactive session, so ANY acquisition failure —
    /// including `Unsupported` (a terminal-loss race between session setup and
    /// the first prompt) — also enters paced `Retrying`, never a permanent dead
    /// end; there is no "genuinely headless" path here to latch off.
    ///
    /// Through every reader state the web store poll and the fail-closed
    /// `deadline` keep running, and a recovered `Back`/`Exit` still resolves
    /// through [`Self::web_abort_choice`]'s exactly-once CAS — so a local abort
    /// and a web verdict can never both win. `reacquire`/`now`/`sleep` are
    /// injected so tests drive the loop deterministically without a real
    /// terminal or wall clock.
    fn run_web_wait<'w>(
        &self,
        store: &newt_core::ConversationStore,
        request_id: &str,
        definition: &InteractionDefinition,
        w: &'w newt_core::tty::PromptWindow,
        io_: &mut WebWaitIo<'_, 'w>,
    ) -> (PromptChoice, &'static str) {
        let WebWaitIo {
            reacquire,
            now,
            sleep,
            notify,
        } = io_;
        enum ReaderState<'a> {
            Live(Box<dyn ControlReader + 'a>),
            Retrying { next_attempt: Instant },
        }

        let control_poll_timeout = Duration::from_millis(200);
        let reacquire_backoff = Duration::from_millis(200);
        let deadline = now() + self.web_decision_timeout;

        let mut warned = false;
        let mut state: ReaderState<'w> = match reacquire() {
            Ok(reader) => ReaderState::Live(reader),
            // ANY acquisition failure — including `Unsupported`, which here is a
            // terminal-loss race between the interactive session's setup and the
            // first prompt, NOT a genuinely headless session — enters paced retry
            // rather than permanently disabling the local controls. Warn once.
            Err(_) => {
                warned = true;
                self.notice_control_warning(w);
                ReaderState::Retrying {
                    next_attempt: now() + reacquire_backoff,
                }
            }
        };

        loop {
            // Advance the reader. `blocked` = we spent ~one poll timeout blocking,
            // so we should NOT also sleep this tick.
            let poll_result = match &mut state {
                ReaderState::Live(reader) => Some(reader.poll(control_poll_timeout)),
                _ => None,
            };
            let mut blocked = false;
            match poll_result {
                Some(Ok(Some(ModalLine::Back))) => {
                    return self
                        .web_abort_choice(
                            store,
                            &self.conversation_id,
                            request_id,
                            PromptChoice::Back,
                        )
                        .unwrap_or((PromptChoice::Back, "web-aborted"));
                }
                Some(Ok(Some(ModalLine::Exit))) => {
                    return self
                        .web_abort_choice(
                            store,
                            &self.conversation_id,
                            request_id,
                            PromptChoice::Exit,
                        )
                        .unwrap_or((PromptChoice::Exit, "web-aborted"));
                }
                // C4b (#1944): a typed line that names an offered option is
                // the operator DECIDING, and it contends for the same CAS the
                // web does.
                //
                // Only a RESOLVABLE line decides. An empty line or an
                // unrecognized key stays ignored, as it is today — this path
                // deliberately does NOT reuse `decode_answer`'s fail-closed
                // default. At a terminal-only prompt the operator is blocked
                // on answering and a bare Enter meaning "deny (default)" is
                // the documented contract; here there is a second responder
                // and a deadline, so a bumped Enter silently denying a
                // request would be a new way to lose work.
                Some(Ok(Some(ModalLine::Line(answer)))) => {
                    if let Some(action) = resolve_answer(definition, &answer) {
                        return self.terminal_answer_choice(store, notify, request_id, action);
                    }
                    blocked = true;
                }
                // EOF, or a control we do not act on here; we polled.
                Some(Ok(_)) => blocked = true,
                Some(Err(e)) => {
                    if e.kind() == io::ErrorKind::Interrupted {
                        // Transient (EINTR): keep the SAME reader and retry. This
                        // error returns IMMEDIATELY (it does not consume the poll
                        // timeout), so leave `blocked` false and let the paced
                        // sleep below run — otherwise repeated EINTR busy-spins.
                    } else {
                        // Broken reader: drop it, re-arm at a bounded cadence.
                        if !warned {
                            warned = true;
                            self.notice_control_warning(w);
                        }
                        state = ReaderState::Retrying {
                            next_attempt: now() + reacquire_backoff,
                        };
                    }
                }
                None => {
                    // Not live: try to re-arm when the backoff elapses. This gate
                    // was built for an interactive session, so a reader that once
                    // worked may return again (detach/reattach, PTY swap) — an
                    // `Unsupported` reacquire here is NOT terminal; keep retrying
                    // (bounded) until the deadline. There is no permanent
                    // "no terminal" state to latch: one reader-state transition
                    // must never permanently remove the escape hatch.
                    if let ReaderState::Retrying { next_attempt } = &mut state {
                        if now() >= *next_attempt {
                            match reacquire() {
                                Ok(reader) => state = ReaderState::Live(reader),
                                Err(_) => *next_attempt = now() + reacquire_backoff,
                            }
                        }
                    }
                }
            }

            match store.take_interaction_decision(&self.conversation_id, request_id) {
                Ok(Some(action)) => return (action, decision_scope(action)),
                Ok(None) if now() >= deadline => {
                    // Claim through the SAME CAS a web answer contends for.
                    // If a web answer won the race, take that answer;
                    // otherwise the timeout is a fail-closed denial. Expiry
                    // itself synthesizes nothing — the Deny below is the
                    // gate's fixed default, not a decision read out of the
                    // offer.
                    return match store.cancel_interaction_offer(&self.conversation_id, request_id) {
                        Ok(true) => (PromptChoice::Deny, "web-timeout"),
                        Ok(false) => match store
                            .take_interaction_decision(&self.conversation_id, request_id)
                        {
                            Ok(Some(action)) => (action, decision_scope(action)),
                            Ok(None) | Err(_) => (PromptChoice::Deny, "web-timeout"),
                        },
                        Err(_) => (PromptChoice::Deny, "web-timeout"),
                    };
                }
                Ok(None) => {}
                Err(_) => return (PromptChoice::Deny, "web-store-error"),
            }

            if !blocked {
                let remaining = deadline.saturating_duration_since(now());
                sleep(remaining.min(Duration::from_millis(200)));
            }
        }
    }

    /// Emit the single, concise "controls interrupted, retrying" warning used by
    /// [`Self::run_web_wait`] when a live control reader breaks mid-wait.
    fn notice_control_warning(&self, w: &newt_core::tty::PromptWindow) {
        w.notice(&newt_line(
            "terminal controls temporarily unavailable — retrying; the web decision and timeout still apply",
            self.color,
            self.verbose,
        ))
        .ok();
    }

    /// **The accept/deny decision** (B0b-1, #1842).
    ///
    /// `Question::parse` has already DECODED the operator's keystroke into
    /// a candidate action — aliases, ambiguity denial, case-distinct keys.
    /// It no longer authorizes. This does, through
    /// `newt_interaction::validate_response`, against the definition the
    /// form was rendered from and a registry of executable actions the
    /// definition cannot influence.
    ///
    /// Fails CLOSED: any refusal, and any failure to mint the offer, is a
    /// deny. There is no second opinion to consult.
    fn authorize(
        &self,
        definition: &InteractionDefinition,
        audience: Audience,
        decoded: PromptChoice,
    ) -> Result<PromptChoice, newt_interaction::Refusal> {
        // Back and Exit are local CONTROLS, not decisions: they are not
        // options of the form, they authorize nothing, and routing them
        // through the authorizer would refuse them as unknown options and
        // silently turn a cancellation into a denial.
        if matches!(decoded, PromptChoice::Back | PromptChoice::Exit) {
            return Ok(decoded);
        }
        let Ok((instance, lifecycle)) = newt_core::interaction_gate::mint_offer(
            definition,
            &self.state.workspace_key,
            &self.conversation_id,
            std::slice::from_ref(&audience),
            newt_core::interaction_gate::now_tick(),
        ) else {
            return Err(newt_interaction::Refusal::MissingRequiredControl {
                control: "decision".to_string(),
            });
        };
        newt_core::interaction_gate::authorize_action(
            definition,
            &instance,
            &lifecycle,
            &self.state.workspace_key,
            &newt_core::interaction_gate::permission_registry(audience.clone()),
            decoded,
            audience,
        )
    }

    /// Describe an authorizer refusal, keeping the operator-facing message
    /// the fixed-enum code produced for the cases that have one.
    ///
    /// The DECISION is now `validate_response`'s — a high-danger session
    /// allow is refused because the form does not offer that option, not
    /// because a downstream `match` arm re-checked the tier. But the
    /// operator still gets the same sentence, and the audit record still
    /// carries the same specific reason, because a refusal that reads as
    /// a generic deny is a worse refusal.
    fn authorization_refusal<'r>(
        &self,
        req: &'r newt_policy::PermissionRequest,
        decoded: PromptChoice,
        refusal: &newt_interaction::Refusal,
    ) -> PermissionRefusal<'r> {
        let high = self.danger.classify(req.kind, &req.target) == danger::DangerTier::High;
        let (scope, message) = match decoded {
            PromptChoice::AllowSession if high => (
                "session-allow-refused-high-danger",
                Some(format!(
                    "session allow refused for high-danger `{}` — \
                     allow once per op or deny (step-up is the future path)",
                    display_field(&req.target)
                )),
            ),
            PromptChoice::AllowPermanent if high => (
                "permanent-allow-refused-high-danger",
                Some(format!(
                    "permanent allow refused for high-danger `{}`",
                    display_field(&req.target)
                )),
            ),
            _ => ("unauthorized", None),
        };
        PermissionRefusal::new(
            Some(req),
            scope,
            message.unwrap_or_else(|| format!("{refusal:?}")),
        )
    }

    /// Direct prompts keep the arbiter until their notices are written. A
    /// surface-owned prompt has already closed; stdout is captured by that
    /// owner and committed to the transcript after its modal is removed.
    fn notice(&self, window: Option<&PromptWindow>, message: &str) {
        #[cfg(test)]
        if let Some(notices) = &self.state.notices {
            notices.lock().unwrap().push(message.to_string());
            return;
        }
        match window {
            Some(window) => {
                window
                    .notice(&newt_line(message, self.color, self.verbose))
                    .ok();
            }
            None => print_newt(message, self.color, self.verbose),
        }
    }

    fn web_abort_choice(
        &self,
        store: &newt_core::ConversationStore,
        conversation_id: &str,
        request_id: &str,
        fallback: PromptChoice,
    ) -> Option<(PromptChoice, &'static str)> {
        // The SAME single CAS the web answer contends for: whoever flips
        // `outcome` from NULL wins, and the loser reads the winner's answer.
        if store
            .cancel_interaction_offer(conversation_id, request_id)
            .ok()?
        {
            return Some((fallback, decision_scope(fallback)));
        }
        store
            .take_interaction_decision(conversation_id, request_id)
            .ok()
            .and_then(|action| action.map(|a| (a, decision_scope(a))))
    }

    /// Answer the offer AS THE TERMINAL, through the one CAS the web
    /// contends for.
    ///
    /// The mirror of [`Self::web_abort_choice`], and deliberately built the
    /// same way: try the transition, and if it was already resolved read the
    /// winner rather than inventing an outcome. What differs is the second
    /// half — a losing ABORT can hand back the winner's action silently,
    /// because the operator asked to leave rather than to decide. A losing
    /// ANSWER cannot: the operator made a decision, and letting the winner's
    /// verdict pass as theirs is C3b's defect (#1536) with the surfaces
    /// swapped. So the loser is told, on the terminal, before the value is
    /// returned.
    fn terminal_answer_choice(
        &self,
        store: &newt_core::ConversationStore,
        notify: &mut dyn FnMut(&str),
        request_id: &str,
        action: PromptChoice,
    ) -> (PromptChoice, &'static str) {
        let outcome = store.answer_interaction_offer(
            &self.conversation_id,
            request_id,
            action,
            Audience::Terminal,
        );
        match outcome {
            Ok(newt_core::store::AnswerOutcome::Answered) => (action, decision_scope(action)),
            Ok(_) => {
                // Lost the race, or the offer expired underneath us. Read the
                // winner in the same way the abort path does.
                match store.take_interaction_decision(&self.conversation_id, request_id) {
                    Ok(Some(winner)) => {
                        notify(&lost_to_web_message(action, winner));
                        (winner, decision_scope(winner))
                    }
                    // Resolved with no readable answer (a cancel, or an
                    // expiry): fail closed rather than guess.
                    _ => (PromptChoice::Deny, "web-raced"),
                }
            }
            Err(_) => (PromptChoice::Deny, "web-store-error"),
        }
    }

    fn apply_control(&self, action: PromptChoice) {
        if let Some(cancel) = self.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if action == PromptChoice::Exit {
            if let Some(exit) = self.exit {
                exit.store(true, Ordering::Relaxed);
            }
        }
    }
}

impl<F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice> newt_policy::PermissionGate
    for PromptPermissionGate<'_, F>
{
    fn session_clock(&self) -> Option<newt_policy::generation::SessionClock> {
        Some(self.state.generation.clock())
    }

    fn take_refusal_cause(&mut self) -> Option<&'static str> {
        self.state.refusal_cause.take()
    }
    fn refresh_caveats(
        &mut self,
        baseline: &newt_core::Caveats,
    ) -> newt_policy::PermissionDecision {
        let result = self
            .mint(baseline, &[])
            .map(ControlFlow::Continue)
            .map_err(|e| PermissionRefusal::new(None, "authority-mint", format!("{e:#}")));
        self.record_decision(result)
    }

    fn ask(
        &mut self,
        requests: &[newt_policy::PermissionRequest],
    ) -> newt_policy::PermissionDecision {
        self.ask_with_caveats(&self.base.clone(), requests)
    }

    fn ask_full_access(
        &mut self,
        requests: &[newt_policy::PermissionRequest],
    ) -> newt_policy::PermissionDecision {
        self.ask_recorded(&self.base.clone(), requests, false, true)
    }

    fn consume_pending_once(&mut self, kind: newt_policy::DenialKind, target: &str) {
        self.state
            .pending_once_grants
            .remove(&(kind, target.to_string()));
    }

    fn queue_pending_once(&mut self, kind: newt_policy::DenialKind, target: &str) {
        self.state
            .pending_once_grants
            .insert((kind, target.to_string()));
    }

    fn queue_command_retry(
        &mut self,
        command: &str,
        cwd: &str,
        requests: &[newt_policy::PermissionRequest],
    ) {
        let key = (
            newt_identity::RawContentId::from_content(command.as_bytes()),
            newt_identity::RawContentId::from_content(cwd.as_bytes()),
        );
        self.pending_command_retries.insert(
            key,
            requests
                .iter()
                .map(|request| (request.kind, request.target.clone()))
                .collect(),
        );
    }

    fn apply_command_retry(
        &mut self,
        command: &str,
        cwd: &str,
        base: &newt_core::Caveats,
    ) -> newt_core::Caveats {
        let key = (
            newt_identity::RawContentId::from_content(command.as_bytes()),
            newt_identity::RawContentId::from_content(cwd.as_bytes()),
        );
        let Some(grants) = self.pending_command_retries.get(&key) else {
            return base.clone();
        };
        if grants
            .iter()
            .any(|(kind, target)| self.state.denied(*kind, target))
        {
            self.pending_command_retries.remove(&key);
            return base.clone();
        }
        let Ok(policy) = self.mint(base, grants) else {
            return base.clone();
        };
        use newt_policy::CaveatsExt as _;
        if !grants.iter().all(|(kind, target)| {
            *kind == newt_policy::DenialKind::Exec && policy.permits_exec(target)
        }) {
            return base.clone();
        }
        self.pending_command_retries.remove(&key);
        policy
    }

    fn apply_pending_once(
        &mut self,
        kind: newt_policy::DenialKind,
        target: &str,
        baseline: &newt_core::Caveats,
    ) -> newt_core::Caveats {
        let key = (kind, target.to_string());
        if !self.state.pending_once_grants.contains(&key) {
            return baseline.clone();
        }
        match self.mint(baseline, std::slice::from_ref(&key)) {
            Ok(policy) => {
                self.state.pending_once_grants.remove(&key);
                policy
            }
            // Mint can fail for reasons unrelated to this grant (e.g. key
            // minting); never drop a queued grant the operator already
            // approved just because this particular refresh could not apply
            // it — leave it queued for the next attempt.
            Err(_) => baseline.clone(),
        }
    }

    fn ask_with_caveats(
        &mut self,
        baseline: &newt_core::Caveats,
        requests: &[newt_policy::PermissionRequest],
    ) -> newt_policy::PermissionDecision {
        self.ask_recorded(baseline, requests, false, false)
    }

    fn ask_with_command_review(
        &mut self,
        baseline: &newt_core::Caveats,
        requests: &[newt_policy::PermissionRequest],
        review: Option<newt_policy::permissions::ShellReview<'_>>,
    ) -> newt_policy::PermissionDecision {
        let result = self.ask_scoped(baseline, requests, false, false, review);
        self.record_decision(result)
    }

    fn requires_publication_review(&self) -> bool {
        true
    }

    fn confirm_git_read_loop(&mut self, command: &str, cwd: &str) -> bool {
        if !self.authorization_prompts_enabled {
            return false;
        }
        let mut form = git_read_loop_form(command, cwd);
        if self.state.terminal_default() == PromptChoice::Deny {
            form =
                form.with_default_option(OptionId::new("deny").expect(WIRE_NAMES_ARE_OPTION_IDS));
        }
        match present(self.ask_surface, &form) {
            HumanQuestionOutcome::Answer(answer) => {
                return newt_core::interaction_form::resolve(
                    &form.definition,
                    form.answer_or_default(&answer),
                )
                .is_some_and(|id| id.as_str() == "allow_once");
            }
            HumanQuestionOutcome::Cancelled => self.apply_control(PromptChoice::Back),
            HumanQuestionOutcome::ExitRequested => self.apply_control(PromptChoice::Exit),
            _ => {}
        }
        false
    }

    fn ask_dependency_fetch(
        &mut self,
        prepared: &newt_core::Caveats,
        request: &newt_policy::PermissionRequest,
    ) -> newt_policy::PermissionDecision {
        self.ask_recorded(prepared, std::slice::from_ref(request), true, false)
    }

    fn ask_question(&mut self, question: &str) -> HumanQuestionOutcome {
        // C1 (#1862): the SESSION builds the semantic form; whichever surface
        // owns the terminal renders and reads it. Previously this thread called
        // `Terminal::suspend_for_prompt` itself — taking stdin and writing
        // prompt bytes from the session thread, which is what
        // `session_worker`'s law 1 ("a worker never writes terminal bytes")
        // forbids and what the cockpit made observable.
        //
        // Blocking on the operator still surfaces to the cockpit through the
        // tty arbiter's Blocked/Unblocked, because `suspend_for_prompt` still
        // happens — just on the other side of the seam.
        let outcome = ask_free_text(self.ask_surface, question);
        // The CONTROL side effects are the session's, not the terminal's: only
        // this side owns the turn's cancel/exit flags. `present_on_terminal`
        // reports what happened and applies nothing.
        match outcome {
            // Esc / slash-command back-out: cancel the turn, report Cancelled
            // (never "headless"). The adapter rewrites a typed `/cmd` into a
            // back-out, so that lands here too.
            HumanQuestionOutcome::Cancelled => {
                self.apply_control(PromptChoice::Back);
                HumanQuestionOutcome::Cancelled
            }
            // Ctrl-C / Ctrl-D: cancel the turn AND request exit.
            HumanQuestionOutcome::ExitRequested => {
                self.apply_control(PromptChoice::Exit);
                HumanQuestionOutcome::ExitRequested
            }
            other => other,
        }
    }

    fn ask_choice(
        &mut self,
        question: &str,
        options: &[newt_policy::permissions::ChoiceSpec],
    ) -> HumanQuestionOutcome {
        // Same seam as `ask_question`: the session builds the form, whichever
        // surface owns the terminal renders and reads it, and the control
        // side effects stay here.
        let form = terminal_choice_form(question, options, self.state.terminal_default());
        match ask_from_choices(self.ask_surface, &form) {
            HumanQuestionOutcome::Cancelled => {
                self.apply_control(PromptChoice::Back);
                HumanQuestionOutcome::Cancelled
            }
            HumanQuestionOutcome::ExitRequested => {
                self.apply_control(PromptChoice::Exit);
                HumanQuestionOutcome::ExitRequested
            }
            other => other,
        }
    }
}

type AskSurface<'a> = Option<&'a dyn Fn(&SurfaceInteraction) -> HumanQuestionOutcome>;

/// Ask a free-text question through the surface that owns the terminal.
fn ask_free_text(ask_surface: AskSurface<'_>, question: &str) -> HumanQuestionOutcome {
    present(
        ask_surface,
        &SurfaceInteraction::blocking(free_text_form(question)),
    )
}

/// Resolve an explicit blank submission to the displayed default.
fn ask_from_choices(
    ask_surface: AskSurface<'_>,
    interaction: &SurfaceInteraction,
) -> HumanQuestionOutcome {
    match present(ask_surface, interaction) {
        HumanQuestionOutcome::Answer(answer) => {
            // Rich menus submit an option id. Plain terminals submit the
            // typed key. Preserve unrecognized text for callers that take
            // feedback, but return the same id for a choice on either surface.
            let answer = interaction.answer_or_default(&answer);
            let choice = newt_core::interaction_form::resolve(&interaction.definition, answer);
            HumanQuestionOutcome::Answer(
                choice.as_ref().map_or(answer, |id| id.as_str()).to_owned(),
            )
        }
        other => other,
    }
}

fn present(ask_surface: AskSurface<'_>, interaction: &SurfaceInteraction) -> HumanQuestionOutcome {
    match ask_surface {
        Some(ask) => ask(interaction),
        None => {
            let w = Terminal::suspend_for_prompt(newt_core::tty::TerminalTaker::PermissionQuestion);
            present_on_terminal(&w, interaction)
        }
    }
}

/// #3370: asks the plan approval's questions between turns, where no turn's
/// permission gate exists. It grants nothing, and with no turn running there
/// is no turn for Esc or Ctrl-C to cancel.
pub(crate) struct QuestionGate<'a>(
    pub(crate) &'a dyn Fn(&SurfaceInteraction) -> HumanQuestionOutcome,
);

impl newt_policy::PermissionGate for QuestionGate<'_> {
    fn ask_dependency_fetch(
        &mut self,
        _: &newt_core::Caveats,
        _: &newt_policy::PermissionRequest,
    ) -> newt_policy::PermissionDecision {
        newt_policy::PermissionDecision::Deny
    }
    fn ask(&mut self, _: &[newt_policy::PermissionRequest]) -> newt_policy::PermissionDecision {
        newt_policy::PermissionDecision::Deny
    }
    fn ask_question(&mut self, question: &str) -> HumanQuestionOutcome {
        ask_free_text(Some(self.0), question)
    }
    fn ask_choice(
        &mut self,
        question: &str,
        options: &[newt_policy::permissions::ChoiceSpec],
    ) -> HumanQuestionOutcome {
        ask_from_choices(Some(self.0), &choice_form(question, options))
    }
}

/// A permission refusal always identifies its cause and operator-only detail.
/// The public gate decision is formed only after this evidence is recorded.
struct PermissionRefusal<'r> {
    request: Option<&'r newt_policy::PermissionRequest>,
    cause: &'static str,
    reason: String,
}

impl<'r> PermissionRefusal<'r> {
    fn new(
        request: Option<&'r newt_policy::PermissionRequest>,
        cause: &'static str,
        reason: impl ToString,
    ) -> Self {
        Self {
            request,
            cause,
            reason: reason.to_string(),
        }
    }
}

impl<F: FnMut(&PromptWindow, &SurfaceInteraction) -> PromptChoice> PromptPermissionGate<'_, F> {
    fn ask_recorded(
        &mut self,
        baseline: &newt_core::Caveats,
        requests: &[newt_policy::PermissionRequest],
        operation_only: bool,
        preapproved: bool,
    ) -> newt_policy::PermissionDecision {
        let result = self.ask_scoped(baseline, requests, operation_only, preapproved, None);
        self.record_decision(result)
    }

    fn record_decision(
        &mut self,
        result: Result<ControlFlow<(), newt_core::Caveats>, PermissionRefusal<'_>>,
    ) -> newt_policy::PermissionDecision {
        self.state.refusal_cause = None;
        match result {
            Ok(ControlFlow::Continue(allowed)) => newt_policy::PermissionDecision::Allow(allowed),
            // Back/Exit cancel the interaction without making a permission decision.
            Ok(ControlFlow::Break(())) => newt_policy::PermissionDecision::Deny,
            Err(refusal) => {
                self.record(
                    refusal.request,
                    "deny",
                    refusal.cause,
                    Some(&refusal.reason),
                );
                self.notice(
                    None,
                    &format!("permission refused ({}): {}", refusal.cause, refusal.reason),
                );
                self.state.refusal_cause = Some(refusal.cause);
                newt_policy::PermissionDecision::Deny
            }
        }
    }

    /// `preapproved` (#2995, `--full-access`) skips only the prompt: every
    /// veto above it still runs, and the allow is recorded after they pass.
    fn ask_scoped<'r>(
        &mut self,
        baseline: &newt_core::Caveats,
        requests: &'r [newt_policy::PermissionRequest],
        operation_only: bool,
        preapproved: bool,
        review: Option<newt_policy::permissions::ShellReview<'_>>,
    ) -> Result<ControlFlow<(), newt_core::Caveats>, PermissionRefusal<'r>> {
        let first = requests.first();
        // An "Ask first" runbook tool (#3547) is asked every call, so full
        // access does not pre-approve it.
        let preapproved = preapproved && !requests.iter().any(|r| r.asks_every_call());
        if operation_only
            && (requests.len() != 1
                || !requests[0].operation_egress()
                || baseline.net != newt_core::Scope::All)
        {
            return Err(PermissionRefusal::new(first, "invalid-operation-request", "dependency fetch requires one operation egress request and unrestricted prepared egress"));
        }
        if requests.is_empty() {
            return Err(PermissionRefusal::new(
                first,
                "empty-request",
                "no permission request was supplied",
            ));
        }
        if let Some(protection) = &self.state.protection {
            // Preflight the whole batch before consuming pending grants,
            // showing a prompt, or writing a permanent approval. Checking only
            // each path misses an allowed read alias plus its writable parent.
            let proposed = requests
                .iter()
                .map(|request| (request.kind, request.target.clone()))
                .collect::<Vec<_>>();
            protection.validate_caveats(baseline).map_err(|e| {
                PermissionRefusal::new(first, "workspace-protection", format!("{e:#}"))
            })?;
            for request in requests {
                protection
                    .validate_request(request.kind, &request.target)
                    .map_err(|e| {
                        PermissionRefusal::new(
                            Some(request),
                            "workspace-protection",
                            format!("{e:#}"),
                        )
                    })?;
            }
            self.policy_with_grants(baseline, &proposed).map_err(|e| {
                PermissionRefusal::new(first, "workspace-protection", format!("{e:#}"))
            })?;
        }
        // A prepared build request carries its exact projected fence. Check
        // that fence before prompting as well as the named Build capability;
        // returned authority is clamped again by mint().
        if (operation_only
            || requests
                .iter()
                .any(|request| request.kind == newt_policy::DenialKind::Build))
            && (self
                .preset_clamp
                .as_ref()
                .is_some_and(|ceiling| !baseline.leq(ceiling))
                || self
                    .delegation
                    .is_some_and(|delegation| !baseline.leq(delegation.caveats())))
        {
            let cause = if self
                .preset_clamp
                .as_ref()
                .is_some_and(|ceiling| !baseline.leq(ceiling))
            {
                "preset-ceiling"
            } else {
                "delegated-ceiling"
            };
            return Err(PermissionRefusal::new(
                first,
                cause,
                "prepared operation exceeds the authority ceiling",
            ));
        }
        // A filesystem manifest must not consume lawful pending siblings
        // before discovering that another target cannot survive the preset.
        let filesystem_batch = requests.iter().any(|request| {
            matches!(
                request.kind,
                newt_policy::DenialKind::FsRead | newt_policy::DenialKind::FsWrite
            )
        });
        if let Some(clamp) = &self.preset_clamp {
            if let Some(request) = requests.iter().find(|request| {
                filesystem_batch
                    && matches!(
                        request.kind,
                        newt_policy::DenialKind::FsRead
                            | newt_policy::DenialKind::FsWrite
                            | newt_policy::DenialKind::Exec
                            | newt_policy::DenialKind::Net
                    )
                    && !ceiling_permits(clamp, request.kind, &request.target)
            }) {
                return Err(PermissionRefusal::new(
                    Some(request),
                    "preset-ceiling",
                    "filesystem request exceeds the permission preset",
                ));
            }
        }
        // A delegated session's inherited ceiling is preflighted over the WHOLE
        // batch, before any prompt is opened, any cache is consulted, and any
        // durable approval is honoured. Clamping the result afterwards would be
        // too late: prompting, granting and persisting are side effects, and a
        // child asking its operator to approve authority the child never held
        // is the amplification this exists to prevent. One forbidden request
        // denies the batch — a lawful sibling must not buy a side effect for a
        // request that cannot be granted.
        if let Some(d) = self.delegation {
            let ceiling = d.caveats();
            if let Some(request) = requests
                .iter()
                .find(|r| !ceiling_permits(ceiling, r.kind, &r.target))
            {
                return Err(PermissionRefusal::new(
                    Some(request),
                    "delegated-ceiling",
                    "request exceeds inherited delegated authority",
                ));
            }
        }
        // Previously recorded session, permanent, and OCAP denials short-circuit.
        if let Some(request) = requests
            .iter()
            .find(|r| self.state.denied(r.kind, &r.target))
        {
            return Err(PermissionRefusal::new(
                Some(request),
                "prior-denial",
                "a session, permanent, or OCAP denial already refuses this request",
            ));
        }
        if preapproved {
            let minted = self
                .mint(baseline, &[])
                .map_err(|e| PermissionRefusal::new(first, "authority-mint", format!("{e:#}")))?;
            for req in requests {
                self.record(Some(req), "allow", "session-full-access", None);
                self.state
                    .session_grants
                    .insert((req.kind, req.target.clone()));
            }
            let bounded = self
                .state
                .bound_session(minted)
                .map_err(|e| PermissionRefusal::new(first, "authority-mint", format!("{e:#}")))?;
            return Ok(ControlFlow::Continue(bounded));
        }
        let mut once_grants: Vec<(newt_policy::DenialKind, String)> = Vec::new();
        // dec1-build-grant round 2: a request covered by the Build-grant
        // fallback in `session_grant_covers` (an Exec of a build tool, e.g.
        // `cargo`, covered by a session Build grant rather than an exact
        // stored Exec grant) must retain the calibrated build filesystem
        // fence and the invocation's existing network scope. Build approval
        // adds no networking, and replayed session grants cannot restore a
        // host the invocation attenuated away. Clamp after minting because
        // `widen_caveats` only adds grants; it cannot enforce these ceilings.
        let mut build_covered_clamp: Option<newt_core::Caveats> = None;
        let web = self.state.web_store.clone();
        for req in requests {
            // Build grants are non-axis but still bounded by an explicit
            // posture ceiling; a prompt cannot expand that ceiling.
            if req.kind == newt_policy::DenialKind::Build
                && self
                    .preset_clamp
                    .as_ref()
                    .is_some_and(|floor| !ceiling_permits(floor, req.kind, &req.target))
            {
                return Err(PermissionRefusal::new(
                    Some(req),
                    "preset-floor-build",
                    "the permission preset does not allow builds",
                ));
            }
            // GitWrite is non-axis, so enforce the readonly preset before minting.
            if req.kind == newt_policy::DenialKind::GitWrite {
                if let Some(clamp) = &self.preset_clamp {
                    if !newt_core::git_caveats::GitCaveats::from_session(clamp).permits_commit() {
                        return Err(PermissionRefusal::new(
                            Some(req),
                            "preset-floor-git-readonly",
                            "the permission preset only allows Git reads",
                        ));
                    }
                }
            }
            // #2720: asking for authority already held is not a denial.
            // Explicit denies and delegation checks above still win. Only
            // proactive requests qualify: actual writes and bound replays
            // retain their independent consent prompts.
            if req.tool == "request_permissions"
                && !req.harness_bound
                && matches!(
                    req.kind,
                    newt_policy::DenialKind::Exec
                        | newt_policy::DenialKind::Net
                        | newt_policy::DenialKind::FsRead
                        | newt_policy::DenialKind::FsWrite
                )
                && self
                    .policy_with_grants(baseline, &[])
                    .is_ok_and(|policy| ceiling_permits(&policy, req.kind, &req.target))
            {
                continue;
            }
            // A data-loss confirmation is never skipped by a recorded grant (#3187),
            // whatever an earlier session saved.
            if !operation_only
                && !req.confirms_data_loss()
                && !req.asks_every_call()
                && session_grant_covers(&self.state.session_grants, req)
            {
                // An exact match needs no further widening — it is already
                // reachable through `recalled_grants` in `mint`. The
                // build-tool fallback in `session_grant_covers` is NOT itself
                // a stored grant, so fold it into this call's `once_grants`
                // or the returned caveats would never widen `exec`/`fs_read`
                // for it (dec1-build-grant, F30/F35).
                if !self
                    .state
                    .session_grants
                    .contains(&(req.kind, req.target.clone()))
                {
                    once_grants.push((req.kind, req.target.clone()));
                    // This IS the build-tool fallback (an exact match took
                    // the branch above), so pin the clamp to the covering
                    // Build grant's workspace fence — the grant whose
                    // workspace contains this call's cwd, when more than one
                    // is held.
                    if let Some(workspace) =
                        covering_build_grant_workspace(&self.state.session_grants, baseline)
                    {
                        let mut fence = newt_core::confined_exec::build_tool_caveats(
                            std::path::Path::new(workspace),
                        );
                        fence.net = baseline.net.clone();
                        self.state.validate_caveats(&fence).map_err(|e| {
                            PermissionRefusal::new(
                                Some(req),
                                "workspace-protection",
                                format!("{e:#}"),
                            )
                        })?;
                        build_covered_clamp = Some(match build_covered_clamp.take() {
                            Some(existing) => existing.meet(&fence),
                            None => fence,
                        });
                    }
                }
                continue;
            }
            if !operation_only
                && self.state.durable_grants.iter().any(|(kind, target)| {
                    *kind == req.kind && same_target(req.kind, target, &req.target)
                })
                && self.danger.classify(req.kind, &req.target) != danger::DangerTier::High
            {
                self.record(Some(req), "allow", "encrypted-permanent", None);
                continue;
            }
            // Durable approval pre-answers only a low-danger request.
            if !operation_only
                && newt_core::ocap_store::evaluate_request(
                    &self.state.ocap_policy,
                    req.kind,
                    &revoke::canonical_target(req.kind, &req.target),
                ) == Some(newt_core::ocap_store::Verdict::Approve)
                && self.danger.classify(req.kind, &req.target) != danger::DangerTier::High
            {
                self.record(Some(req), "allow", "ocap-approve", None);
                once_grants.push((req.kind, req.target.clone()));
                continue;
            }
            // #2716: one worker invocation can report the same resolved exec
            // denial many times (e.g. a loop). Reuse this batch's exact-path
            // approval; nothing survives this call or changes replay policy.
            if req.tool == "run_command"
                && req.kind == newt_policy::DenialKind::Exec
                && std::path::Path::new(&req.target).is_absolute()
                && once_grants
                    .iter()
                    .any(|(kind, target)| *kind == req.kind && target == &req.target)
            {
                self.record(Some(req), "allow", "once", None);
                continue;
            }
            // Only the eventual operation consumes a request_permissions grant.
            if !operation_only && req.tool != "request_permissions" {
                if let Some(key) = take_pending_once(&mut self.state.pending_once_grants, req) {
                    self.record(Some(req), "allow", "once", None);
                    once_grants.push(key);
                    continue;
                }
            }
            // Disabling prompts forbids new interactive grants, while verified
            // standing authority still works after the preflights above. Keep
            // this gate for `ask_question`, which is not an authorization.
            if !self.authorization_prompts_enabled {
                return Err(PermissionRefusal::new(
                    Some(req),
                    "authorization-prompts-disabled",
                    "authorization prompts are disabled for this session",
                ));
            }
            // The session hands semantic authorization to its terminal owner,
            // just as `ask_question` does. Taking stdin on this worker would
            // race the cockpit and leave its composer over the permission menu.
            let mut window = None;
            let (choice, scope) = match &web {
                Some(store) => self.await_web_decision(store, req, review),
                None => {
                    // ONE definition: rendered to the operator, and the
                    // authority the answer is checked against. No store is
                    // touched — see `b0b::the_default_terminal_path_
                    // performs_no_store_write`.
                    //
                    // C0a (#1856): the definition goes to the reader whole.
                    // It used to be flattened to a `Question` here first,
                    // which meant the value displayed and the value
                    // authorized against were two objects that happened to
                    // agree; now they are one.
                    let mut interaction = permission_interaction(
                        req,
                        &self.danger,
                        self.state.prompt_default.unwrap_or_else(|| {
                            if req.tool == "mcp connect" && req.kind == newt_policy::DenialKind::Net
                            {
                                self.state.mcp_net_prompt_default.unwrap_or(
                                    newt_core::ToolPermissions::default().mcp_net_prompt_default,
                                )
                            } else {
                                PromptChoice::AllowOnce
                            }
                        }),
                    );
                    interaction.attach_shell_review(review);
                    let decoded = match self.ask_surface {
                        Some(ask) => match ask(&interaction) {
                            HumanQuestionOutcome::Answer(answer) => decode_answer(
                                &interaction.definition,
                                interaction.answer_or_default(&answer),
                            ),
                            HumanQuestionOutcome::Cancelled => PromptChoice::Back,
                            HumanQuestionOutcome::ExitRequested => PromptChoice::Exit,
                            HumanQuestionOutcome::InputClosed
                            | HumanQuestionOutcome::InputFailed
                            | HumanQuestionOutcome::Unavailable => PromptChoice::Deny,
                        },
                        None => (self.ask_human)(
                            window.insert(direct_authorization_window()),
                            &interaction,
                        ),
                    };
                    match self.authorize(&interaction.definition, Audience::Terminal, decoded) {
                        Ok(choice) => (choice, decision_scope(choice)),
                        Err(refusal) => {
                            return Err(self.authorization_refusal(req, decoded, &refusal));
                        }
                    }
                }
            };
            match choice {
                PromptChoice::AllowOnce => {
                    self.record(Some(req), "allow", scope, None);
                    once_grants.push((req.kind, req.target.clone()));
                    // Carry proactive allow-once to the model's separate retry.
                    if req.tool == "request_permissions" {
                        self.state
                            .pending_once_grants
                            .insert((req.kind, req.target.clone()));
                    }
                }
                PromptChoice::AllowSession => {
                    // Enforce the form's own rule. An offer the web can
                    // answer is web-scoped, whoever answered it.
                    if !session_allowable(req, &self.danger, web.is_none()) {
                        return Err(PermissionRefusal::new(
                            Some(req),
                            "session-allow-refused-high-danger",
                            format!(
                                "session allow refused for high-danger `{}` — \
                                 allow once per op or deny (step-up is the future path)",
                                display_field(&req.target)
                            ),
                        ));
                    }
                    self.record(Some(req), "allow", scope, None);
                    self.state
                        .session_grants
                        .insert((req.kind, req.target.clone()));
                }
                PromptChoice::AllowPermanent => {
                    // The danger refusal must run BEFORE any write attempt for
                    // ALL FOUR durable-store kinds — a real bug fix (#2535):
                    // this used to run only for net.
                    //
                    // #2524 follow-up item 2: classify (and name, below) the
                    // NORMALIZED target, not the raw one — `/ws/..` must be
                    // judged and reported as `/`, the path the writer would
                    // actually persist, not a raw string that hides it.
                    let danger_target = normalized_danger_target(req.kind, &req.target);
                    if self.danger.classify(req.kind, &danger_target) == danger::DangerTier::High {
                        return Err(PermissionRefusal::new(
                            Some(req),
                            "permanent-allow-refused-high-danger",
                            format!("permanent allow refused for high-danger `{danger_target}`"),
                        ));
                    }
                    let entry = match approve_entry_for(req.kind, &req.target) {
                        None => {
                            // Kinds outside the durable store's vocabulary
                            // (RemoteTool/GitWrite/Build) keep the prior
                            // session-only behavior.
                            self.record(Some(req), "allow", scope, None);
                            self.state
                                .session_grants
                                .insert((req.kind, req.target.clone()));
                            continue;
                        }
                        Some(Err(reason)) => {
                            return Err(PermissionRefusal::new(
                                Some(req),
                                "permanent-allow-refused-relative-exec-path",
                                reason,
                            ));
                        }
                        Some(Ok(entry)) => entry,
                    };
                    // #2524 round 2 item 3: three distinct causes collapsed into
                    // one message used to leave the operator guessing which one
                    // applied and what to do about it. Checked in this order so
                    // each gets its own notice.
                    // #3699: the store start-up loaded, not one beside a pinned
                    // `--config`. The reload below replaces the whole policy,
                    // so another store would also drop the deny rules.
                    let store = self
                        .config_path
                        .as_ref()
                        .and(self.state.ocap_policy_config.clone());
                    let persistent_scope = if self.delegation.is_some() {
                        // #2535 item 6: a delegated session never establishes
                        // its own root — reading `key_path` under one anyway
                        // would be the dangerous shape this repo's OCAP
                        // doctrine calls out (a key visible on disk,
                        // deliberately not rooted in).
                        self.notice(
                            window.as_ref(),
                            "permanent allow unavailable (a delegated session never \
                             establishes its own root key): granted for this session only",
                        );
                        "session"
                    } else if store.is_none() {
                        self.notice(
                            window.as_ref(),
                            "permanent allow unavailable (no trusted config path for this \
                             session): granted for this session only",
                        );
                        "session-no-config"
                    } else {
                        let root = self
                            .key_path
                            .as_deref()
                            .and_then(|p| newt_identity::load_user_key(p).ok());
                        match (root, store.as_deref()) {
                            (Some(root), Some(config_path)) => {
                                match newt_core::ocap_store::persist_approve(
                                    config_path,
                                    entry,
                                    ocap_high_danger_predicate(),
                                    |payload| root.sign(payload).to_bytes(),
                                ) {
                                    Ok(had_comments) => {
                                        // BLOCKER (#2524 round 2 item 1): the
                                        // write just appended ONE freshly-signed
                                        // entry beside whatever else already sat
                                        // in `approve.toml` — including, in the
                                        // adversary's case, a pre-existing
                                        // unsigned or tampered entry nothing on
                                        // this path has verified. Folding the
                                        // written `PolicyFile` straight in would
                                        // launder that entry into live authority
                                        // the moment ANY grant is persisted.
                                        // Reload through the SAME verifying path
                                        // startup uses instead — an unsigned/
                                        // bad-signature entry drops loudly here,
                                        // never reaching `fold_ocap_approvals`.
                                        let root_vk = Some(root.public().as_bytes());
                                        let (policy, warnings) =
                                            newt_core::ocap_store::load_store(config_path, root_vk);
                                        self.state.adopt_reloaded_policy(policy, config_path);
                                        for w in &warnings {
                                            self.notice(
                                                window.as_ref(),
                                                &format!("warning: OCAP policy: {w}"),
                                            );
                                        }
                                        self.state.fold_ocap_approvals();
                                        let approve_path = config_path.with_file_name("ocap").join(
                                            newt_core::ocap_store::Verdict::Approve.filename(),
                                        );
                                        self.notice(
                                            window.as_ref(),
                                            &format!(
                                                "permanently allowed: {} `{}` (signed → {})",
                                                axis_label(req.kind),
                                                display_field(&req.target),
                                                approve_path.display()
                                            ),
                                        );
                                        // #2524 follow-up item 3: `to_toml`
                                        // re-serialises the whole file, which
                                        // drops any hand-written TOML comment
                                        // — `newt doctor --sign-ocap` already
                                        // says so; this path did not.
                                        if had_comments {
                                            self.notice(
                                                window.as_ref(),
                                                "note: re-saving approve.toml dropped any \
                                                 hand-written comments it had (TOML \
                                                 comments are not preserved across a write)",
                                            );
                                        }
                                        "permanent"
                                    }
                                    Err(e) => {
                                        self.notice(
                                            window.as_ref(),
                                            &format!(
                                                "warning: could not persist permanent grant: {e} \
                                             (granted for this session only)"
                                            ),
                                        );
                                        "permanent-persist-failed"
                                    }
                                }
                            }
                            _ => {
                                self.notice(
                                    window.as_ref(),
                                    &no_key_notice(self.key_path.as_deref()),
                                );
                                "session-no-key"
                            }
                        }
                    };
                    self.record(Some(req), "allow", persistent_scope, None);
                    if persistent_scope == "permanent" {
                        // The signed entry now in `ocap_policy` and
                        // `durable_grants` is the grant: a second copy in
                        // `session_grants` would outlive its removal from
                        // `/ocap audit` and be re-saved by `/permissions save`.
                        once_grants.push((req.kind, req.target.clone()));
                    } else {
                        self.state
                            .session_grants
                            .insert((req.kind, req.target.clone()));
                    }
                }
                PromptChoice::Deny => {
                    return Err(PermissionRefusal::new(
                        Some(req),
                        scope,
                        "permission was not approved",
                    ));
                }
                PromptChoice::DenyAlways => {
                    self.state
                        .session_denials
                        .insert((req.kind, req.target.clone()));
                    return Err(PermissionRefusal::new(
                        Some(req),
                        "session",
                        "the operator denied this request for the session",
                    ));
                }
                PromptChoice::DenyPermanent => {
                    if let Some(path) = self.denials_path.as_deref() {
                        if let Err(e) = newt_policy::append_denial(path, req.kind, &req.target) {
                            print_newt(
                                &format!("warning: permission denylist write failed: {e}"),
                                self.color,
                                self.verbose,
                            );
                        }
                    }
                    self.state
                        .persistent_denials
                        .insert((req.kind, req.target.clone()));
                    return Err(PermissionRefusal::new(
                        Some(req),
                        "permanent",
                        "the operator permanently denied this request",
                    ));
                }
                control @ (PromptChoice::Back | PromptChoice::Exit) => {
                    self.apply_control(control);
                    return Ok(ControlFlow::Break(()));
                }
            }
        }
        let minted = self
            .mint(baseline, &once_grants)
            .map_err(|e| PermissionRefusal::new(first, "authority-mint", format!("{e:#}")))?;
        let allowed = match build_covered_clamp {
            Some(fence) => minted.meet(&fence),
            None => minted,
        };
        self.state
            .validate_caveats(&allowed)
            .map_err(|e| PermissionRefusal::new(first, "workspace-protection", format!("{e:#}")))?;
        if operation_only {
            // Recalled grants cannot add unrelated authority to the prepared
            // operation, and a clamp may not silently remove its needed fence.
            use newt_policy::CaveatsExt as _;
            if !baseline.leq_at(&allowed, self.state.generation.current()) {
                return Err(PermissionRefusal::new(
                    first,
                    "operation-ceiling",
                    "minted authority cannot cover the prepared operation",
                ));
            }
            Ok(ControlFlow::Continue(allowed.meet(baseline)))
        } else {
            Ok(ControlFlow::Continue(allowed))
        }
    }
}

#[cfg(test)]
#[path = "permissions_tests/permission_prompt_tests.rs"]
mod permission_prompt_tests;

#[cfg(test)]
#[path = "permissions_tests/refusal.rs"]
mod refusal_tests;

#[cfg(test)]
#[path = "permissions_tests/session_promotion.rs"]
mod session_promotion;

#[cfg(test)]
#[path = "permissions_tests/ocap_grant_fold.rs"]
mod ocap_grant_fold;

#[cfg(test)]
#[path = "permissions_tests/ocap_audit.rs"]
mod ocap_audit_tests;

#[cfg(test)]
#[path = "permissions_tests/ocap_audit_gate.rs"]
mod ocap_audit_gate;

#[cfg(test)]
#[path = "permissions_tests/ocap_audit_live.rs"]
mod ocap_audit_live;

#[cfg(test)]
#[path = "permissions_tests/ocap_audit_identity.rs"]
mod ocap_audit_identity;

#[cfg(test)]
#[path = "permissions_tests/ocap_audit_carry.rs"]
mod ocap_audit_carry;

#[cfg(test)]
#[path = "permissions_tests/permanent_grant_writer.rs"]
mod permanent_grant_writer;

/// **A0 byte goldens (#1823, epic #1803): the plain permission-prompt
/// rendering, frozen verbatim.** These strings ARE the current contract —
/// including the deliberately DIFFERENT terminal/web action matrices (web
/// omits every durable grant; net+low+terminal is the only permanent-allow) —
/// and epic law 1 says a later slice must keep the plain fallback. C0a
/// (#1856) extracted the rendering out of the semantic type and these
/// strings did not move, which is what "extracted" is allowed to mean —
/// they are now produced by `markup::plain::render`. An intentional
/// rendering change updates these strings in the same PR, listed as an
/// intentional diff (unlisted golden drift is a bug, per the epic's F0 rule).
#[cfg(test)]
#[path = "permissions_tests/a0_freeze_goldens.rs"]
mod a0_freeze_goldens;

/// **C0a (#1856, epic #1803): the plain renderer reproduces the frozen
/// bytes, and the operator-visible prompt is pinned for the first time.**
///
/// A0 froze `terminal_text()`'s output; C0a moves that rendering to
/// `newt_core::markup::plain::render` and deletes the method. The whole
/// proof of correctness is byte-identity, so the goldens are restated here
/// a third time, deliberately, under A0's own duplication discipline: each
/// copy independently catches an accidental edit to another.
///
/// What this copy adds that the other two do not: it pins the **composed**
/// string `prompt_permission_choice` actually hands the terminal — the
/// rendering plus `MODAL_INPUT_GLYPH` on its own final line. The A0 sweep
/// recorded that nothing per-PR covered that composition (the only test
/// that saw it end to end is the real-PTY one, `#[ignore]`d to the weekly
/// tier), and it is exactly the shape `tty::modal::render` depends on when
/// it repaints only the text after the last `\n`.
#[cfg(test)]
#[path = "permissions_tests/c0a.rs"]
mod c0a;

/// **B0a (#1841): one definition builder for both surfaces.**
///
/// A0 froze the rendered strings; these tests prove the DEFINITION path
/// reproduces them and that the per-surface action matrices live in the
/// definition rather than in a renderer. The golden strings are repeated
/// here deliberately: A0's copy freezes the contract, this copy proves the
/// new construction path reaches it, and an accidental edit to one copy is
/// caught by the other.
///
/// **`Question::parse` remains the authoritative accept/deny path.**
/// Nothing here uses `binding::validate_response` — that move, with the
/// behavior-map and formal-model updates it requires, is #1842.
#[cfg(test)]
#[path = "permissions_tests/b0a.rs"]
mod b0a;

/// **B0b-1 (#1842): the accept/deny decision, on the A3 controller.**
///
/// `Question::parse` is KEPT and demoted to input decoding — aliases,
/// ambiguity denial, case-distinct keys. `validate_response` authorizes.
/// These tests pin the four facts that move, and the two that must not.
#[cfg(test)]
#[path = "permissions_tests/b0b.rs"]
mod b0b;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 20:08 EST | Date: 2026-12-26
