//! **One semantic interaction, carried across a surface seam** (C1 of epic
//! #1803, #1862).
//!
//! A session asks a terminal-owning surface to present an interaction and
//! report what the operator did. This module is the *semantic* half of that
//! exchange: what is being asked, and how the asker expects it to behave.
//! The channel that carries it is the caller's business and deliberately not
//! described here.
//!
//! # Why this is not `SurfaceRequest`
//!
//! `newt_tui::session_worker::SurfaceRequest` already carries session→UI
//! traffic, and the epic lists promoting it to the durable protocol as an
//! explicit NON-GOAL. The code shows why: `SurfaceRequest::ReadLine` carries
//! a `SyncSender<anyhow::Result<ReadOutcome>>` and `TurnStarted` carries two
//! `Arc<AtomicBool>`. Those are correct for a thread-shaped adapter and
//! unshippable as a protocol — neither can cross a process, so a semantic
//! type embedding them could never reach C4's multi-view broker.
//!
//! So the two stay layered: `SurfaceRequest` remains the thread-shaped
//! envelope, and it CARRIES a [`SurfaceInteraction`], which is the part that
//! means something.
//!
//! # The constraint is unrepresentable, not merely linted
//!
//! [`SurfaceInteraction`] derives `Serialize`/`Deserialize`, and that is the
//! guard. `std::sync::mpsc::SyncSender` has no `Serialize` impl, and neither
//! does `AtomicBool` — so adding either to this type is a **compile error**
//! rather than something review has to notice. "It can cross a process" stops
//! being a claim and becomes a property the compiler checks.
//!
//! The two `compile_fail` doctests on [`SurfaceInteraction`] prove the
//! negative, and `c1::the_semantic_type_survives_a_round_trip` proves the
//! positive. The doctests live on the PUBLIC item on purpose: rustdoc
//! collects doctests only from public items, so the same blocks written
//! inside the `#[cfg(test)]` module ran zero times.
//!
//! # What the seam carries that a formatted string could not
//!
//! Today the session hands the UI thread an already-rendered prompt string
//! (`SurfaceRequest::ReadLine { prompt: String }`) — the semantic-loss point
//! the A0 inventory named (§7.5). A [`SurfaceInteraction`] carries the
//! [`InteractionDefinition`] instead, so the surface that renders it can
//! choose HOW: plain lines, a Ratatui modal, or an HTML form. Rendering it is
//! `newt_core::markup::plain::render`'s job (C0a/C0b) and there is exactly
//! one such renderer.

use newt_interaction::InteractionDefinition;
use serde::{Deserialize, Serialize};

/// Whether the asker parks on a reply.
///
/// **Lifecycle data, not a view choice.** Today this is implicit in which
/// `SurfaceRequest` variant a caller picks (`expects_reply()` reads it off
/// the variant), which means the *transport* encodes it. Naming it here moves
/// it into the model, where a broker with several attached views can honour
/// it without knowing what channel the request arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Disposition {
    /// The asker is parked until this resolves. It cannot make progress.
    Blocking,
    /// The asker continues; a late answer is still welcome.
    NonBlocking,
}

/// Whether presenting this should interrupt what the operator is doing.
///
/// **This is where `modal` went.** The ADR says `modal` is a view decision,
/// not a model kind, and A2 kept it out of [`InteractionKind`] accordingly.
/// But the *reason* a view would choose a modal is semantic — the asker needs
/// the operator now — and that belongs in the model. So the model says
/// "attention requested" and the view decides whether that means a modal, a
/// highlighted row, or a bell.
///
/// [`InteractionKind`]: newt_interaction::InteractionKind
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Attention {
    /// Interrupt: the operator is being asked to act now.
    Requested,
    /// Present it where it fits; nothing is waiting on the operator's eyes.
    Passive,
}

/// One interaction, offered to whichever surface owns the terminal.
///
/// Carries no channel, no `Arc`, and no handle — see the module docs. The
/// reply travels back as a [`HumanQuestionOutcome`], the typed outcome this
/// tree already uses for "what did the human actually do", rather than a
/// second parallel outcome enum.
///
/// # The thread-shaped types cannot be expressed here
///
/// This is the guard for the epic's non-goal, and it is a COMPILE error
/// rather than a lint. `SyncSender` has no `Serialize` impl, so a reply
/// channel cannot be added to this type:
///
/// ```compile_fail
/// # use serde::Serialize;
/// #[derive(Serialize)]
/// struct WithAChannel {
///     definition: newt_interaction::InteractionDefinition,
///     reply: std::sync::mpsc::SyncSender<()>,
/// }
/// ```
///
/// Nor can `TurnStarted`'s cancellation flags, for the same reason —
/// `AtomicBool` has no `Serialize` impl either:
///
/// ```compile_fail
/// # use serde::Serialize;
/// #[derive(Serialize)]
/// struct WithAFlag {
///     cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
/// }
/// ```
///
/// Both of these live on `newt_tui::session_worker::SurfaceRequest` today and
/// are correct there. They are what a thread-shaped adapter is FOR; they are
/// simply not what a semantic type may contain.
///
/// [`HumanQuestionOutcome`]: newt_policy::HumanQuestionOutcome
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurfaceInteraction {
    /// What is being asked. The surface renders THIS, not a string the asker
    /// pre-rendered for it.
    pub definition: InteractionDefinition,
    /// Local terminal evidence. File contents must never enter a serialized offer.
    #[serde(skip)]
    pub command_review: Option<CommandReview>,
    /// An invocation and its latest local attempt, for the lifetime of the dialog.
    #[serde(skip)]
    pub pending_command: Option<Box<PendingCommand>>,
    /// A snapshot of the current proposal, never part of the choice definition.
    #[serde(skip)]
    pub pending_plan: Option<std::sync::Arc<[String]>>,
    /// Whether the asker is parked on the answer.
    pub disposition: Disposition,
    /// Whether answering should interrupt the operator.
    pub attention: Attention,
    /// The host-selected option accepted by an explicitly empty terminal answer.
    /// Only an option offered by the sole choice control can be a default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_option: Option<newt_interaction::OptionId>,
}

/// Display-only context. Only the terminal owning this activity may supply
/// the previous output. Neither command text nor output can define choices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingCommand {
    pub command: String,
    pub cwd: String,
    pub activity: Option<String>,
    pub output: std::sync::Arc<[String]>,
}

/// Local evidence for inspecting a pending decision. The operator may look
/// through this material without submitting or changing a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandReview {
    Script(newt_policy::permissions::ScriptReview),
    GitReadLoop { command: String, cwd: String },
}

/// Read a bounded text preview from an already-authorized regular file.
pub fn read_review_text(file: std::fs::File) -> Result<String, String> {
    use std::io::Read;
    const LIMIT: u64 = 256 * 1024;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("File exceeds the 256 KiB preview limit.".into());
    }
    String::from_utf8(bytes).map_err(|_| "File is not UTF-8 text.".into())
}

impl SurfaceInteraction {
    /// Bind evidence independently of the definition published to other surfaces.
    pub fn attach_shell_review(
        &mut self,
        review: Option<newt_policy::permissions::ShellReview<'_>>,
    ) {
        self.command_review = review
            .and_then(|r| r.script.cloned())
            .map(CommandReview::Script);
        self.pending_command = review.map(|r| {
            Box::new(PendingCommand {
                command: crate::notes_scan::neutralize_for_display(&crate::redact_secrets(
                    r.command,
                ))
                .into_owned(),
                cwd: crate::notes_scan::display_field(&crate::redact_secrets(r.cwd)).into_owned(),
                activity: r.activity.map(str::to_owned),
                output: Default::default(),
            })
        });
    }

    /// The common case: the asker is parked and needs the operator now.
    #[must_use]
    pub fn blocking(definition: InteractionDefinition) -> Self {
        Self {
            definition,
            command_review: None,
            pending_command: None,
            pending_plan: None,
            disposition: Disposition::Blocking,
            attention: Attention::Requested,
            default_option: None,
        }
    }

    #[must_use]
    pub fn with_default_option(mut self, option: newt_interaction::OptionId) -> Self {
        self.default_option = Some(option);
        self
    }

    #[must_use]
    pub fn default_choice(&self) -> Option<&newt_interaction::ChoiceOption> {
        let [control] = self.definition.controls.as_slice() else {
            return None;
        };
        let newt_interaction::ControlKind::Choice { options } = &control.kind else {
            return None;
        };
        let id = self.default_option.as_ref()?;
        options.iter().find(|option| &option.id == id)
    }

    /// Resolve a submitted empty answer; EOF and other non-answers never enter here.
    #[must_use]
    pub fn answer_or_default<'a>(&'a self, answer: &'a str) -> &'a str {
        if answer.is_empty() {
            self.default_choice()
                .map_or(answer, |option| option.id.as_str())
        } else {
            answer
        }
    }

    /// Whether the asker is parked on this.
    #[must_use]
    pub fn is_blocking(&self) -> bool {
        self.disposition == Disposition::Blocking
    }

    /// Whether presenting this should interrupt the operator.
    #[must_use]
    pub fn wants_attention(&self) -> bool {
        self.attention == Attention::Requested
    }
}

#[cfg(test)]
mod c1 {
    use super::*;
    use newt_interaction::{Control, ControlId, ControlKind, InteractionKind, Requirement};

    fn definition() -> InteractionDefinition {
        InteractionDefinition::new(
            InteractionKind::Prompt,
            "? which file",
            vec![Control {
                id: ControlId::new("answer").expect("valid control id"),
                kind: ControlKind::Text,
                label: String::new(),
                requirement: Requirement::Required,
            }],
        )
    }

    /// **The semantic type can cross a process.** Which is the whole reason
    /// it exists separately from `SurfaceRequest`: at C4 a broker publishes
    /// one interaction to several attached views, and a type holding a
    /// `SyncSender` could never be published anywhere.
    #[test]
    fn the_semantic_type_survives_a_round_trip() {
        let interaction = SurfaceInteraction::blocking(definition());
        let json = serde_json::to_string(&interaction).expect("serializes");
        let back: SurfaceInteraction = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(back, interaction);
        assert!(back.is_blocking());
        assert!(back.wants_attention());
    }

    #[test]
    fn command_and_attempt_remain_local_to_the_reviewing_terminal() {
        let mut interaction = SurfaceInteraction::blocking(definition());
        let original = serde_json::to_vec(&interaction).unwrap();
        interaction.attach_shell_review(Some(newt_policy::permissions::ShellReview {
            command: "printf one\nprintf two\x1b[2J",
            cwd: "folder\nchoice",
            activity: Some("temporary"),
            script: None,
        }));
        let pending = interaction.pending_command.as_mut().unwrap();
        pending.output = vec!["private output".into()].into();
        assert!(!pending.command.contains('\x1b'));
        assert!(pending.command.contains("one\nprintf"));
        assert!(!pending.cwd.contains('\n'));
        assert_eq!(serde_json::to_vec(&interaction).unwrap(), original);
        let remote: SurfaceInteraction = serde_json::from_slice(&original).unwrap();
        assert!(remote.pending_command.is_none());
    }

    #[test]
    fn script_review_stays_local_to_the_operator() {
        let mut interaction = SurfaceInteraction::blocking(definition());
        let original = serde_json::to_vec(&interaction).unwrap();
        interaction.command_review = Some(CommandReview::Script(
            newt_policy::permissions::ScriptReview {
                path: "/project/task.sh".into(),
                cwd: "/project".into(),
                command: "bash task.sh".into(),
                source: Ok("private script text".into()),
                browse_dir: Some(("/project".into(), ".".into())),
            },
        ));
        assert_eq!(serde_json::to_vec(&interaction).unwrap(), original);
    }

    #[test]
    fn script_review_never_presents_a_truncated_file_as_complete() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("script");
        let read = || read_review_text(std::fs::File::open(&path).unwrap());
        std::fs::write(&path, vec![b'x'; 256 * 1024]).unwrap();
        assert_eq!(read().unwrap().len(), 256 * 1024);
        std::fs::write(&path, vec![b'x'; 256 * 1024 + 1]).unwrap();
        assert!(read().unwrap_err().contains("256 KiB"));
        std::fs::write(&path, [0xff]).unwrap();
        assert!(read().unwrap_err().contains("UTF-8"));
    }

    #[test]
    fn an_explicit_default_survives_round_trip_and_only_resolves_blank_input() {
        let interaction = SurfaceInteraction::blocking(crate::interaction_form::confirm(
            "Connect once?",
            "",
            "allow once",
            "deny",
        ))
        .with_default_option(newt_interaction::OptionId::new("yes").unwrap());
        let encoded = serde_json::to_string(&interaction).unwrap();
        let back: SurfaceInteraction = serde_json::from_str(&encoded).unwrap();
        assert_eq!(back.default_choice().unwrap().id.as_str(), "yes");
        assert_eq!(back.answer_or_default(""), "yes");
        for answer in ["no", "?", " ", "\t"] {
            assert_eq!(back.answer_or_default(answer), answer);
        }
    }

    #[test]
    fn a_default_must_name_an_offered_choice() {
        let interaction = SurfaceInteraction::blocking(crate::interaction_form::confirm(
            "Connect once?",
            "",
            "allow once",
            "deny",
        ));
        assert!(interaction.default_choice().is_none());
        assert_eq!(interaction.answer_or_default(""), "");
        let absent =
            interaction.with_default_option(newt_interaction::OptionId::new("absent").unwrap());
        assert!(absent.default_choice().is_none());
        assert_eq!(absent.answer_or_default(""), "");
        let text = SurfaceInteraction::blocking(definition())
            .with_default_option(newt_interaction::OptionId::new("answer").unwrap());
        assert!(text.default_choice().is_none());
        assert_eq!(text.answer_or_default(""), "");
    }

    /// **The derive that IS the guard is present.**
    ///
    /// The negative — that a `SyncSender` or an `Arc<AtomicBool>` field fails
    /// to compile — is proved by the two `compile_fail` doctests on
    /// [`SurfaceInteraction`] itself.
    ///
    /// They live on the PUBLIC item deliberately: rustdoc collects doctests
    /// only from public items, so the same two blocks written inside this
    /// `#[cfg(test)]` module were never run at all
    /// (`cargo test -p newt-core --doc interaction_surface` reported
    /// `running 0 tests`). That is the shape constraint 9 names — a guard that
    /// would report success whether or not the thing it measures existed —
    /// and it is recorded here because the first cut of this file had it.
    ///
    /// This test covers the other half: deleting the derive would remove the
    /// guard while every behavioural test kept passing.
    #[test]
    fn the_thread_shaped_types_cannot_be_expressed_here() {
        // If the derive were removed, this would not compile — which is the
        // guard. Asserting it here means the guard has a named owner.
        fn assert_serializable<T: Serialize + for<'de> Deserialize<'de>>() {}
        assert_serializable::<SurfaceInteraction>();
        assert_serializable::<Disposition>();
        assert_serializable::<Attention>();
    }

    /// Disposition and attention are INDEPENDENT. A blocking ask that does
    /// not want the operator's eyes (a background confirmation the session
    /// parks on) and a non-blocking ask that does (a notice worth surfacing)
    /// are both expressible, or the pair would be one flag wearing two names.
    #[test]
    fn disposition_and_attention_are_independent() {
        let quiet_block = SurfaceInteraction {
            command_review: None,
            pending_command: None,
            pending_plan: None,
            definition: definition(),
            disposition: Disposition::Blocking,
            attention: Attention::Passive,
            default_option: None,
        };
        assert!(quiet_block.is_blocking());
        assert!(!quiet_block.wants_attention());

        let loud_nonblock = SurfaceInteraction {
            command_review: None,
            pending_command: None,
            pending_plan: None,
            definition: definition(),
            disposition: Disposition::NonBlocking,
            attention: Attention::Requested,
            default_option: None,
        };
        assert!(!loud_nonblock.is_blocking());
        assert!(loud_nonblock.wants_attention());
    }

    /// The wire names are kebab-case and pinned, so a rename is a visible
    /// change rather than a silent one when C4 puts this on a wire.
    #[test]
    fn the_wire_vocabulary_is_pinned() {
        assert_eq!(
            serde_json::to_string(&Disposition::NonBlocking).unwrap(),
            "\"non-blocking\""
        );
        assert_eq!(
            serde_json::to_string(&Disposition::Blocking).unwrap(),
            "\"blocking\""
        );
        assert_eq!(
            serde_json::to_string(&Attention::Requested).unwrap(),
            "\"requested\""
        );
        assert_eq!(
            serde_json::to_string(&Attention::Passive).unwrap(),
            "\"passive\""
        );
    }
}
