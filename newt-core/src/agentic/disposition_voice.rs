//! The one owner of the model-facing disposition vocabulary (#2051).
//!
//! # Ownership boundary
//!
//! This module owns the three channels through which the harness speaks to the
//! model *about* the turn's disposition, and nothing else:
//!
//! 1. the `[NEWT PROMPT COMPREHENSION]` card block ([`super::PromptIntake::model_card`]),
//! 2. the dispatcher's refusal when a call falls outside the disposition
//!    (`tools/catalog.rs`),
//! 3. the next-turn scope sentence in the `select_operating_mode` tool
//!    description (`operating_mode.rs`).
//!
//! It does **not** own the base identity (`memory::DEFAULT_SOUL`), which names
//! every disposition and advertises tools by name on every turn. That is
//! identity text with its own owner and its own issue; the ratchet at the
//! bottom of this file checks every owned output against the sites
//! above, no more and no less.
//!
//! Before this module the same vocabulary was hand-written at those four
//! sites, which is how the dispatcher came to greet a model with "This is an
//! Explain turn" while the card said something else — and how a 9b model came
//! to read one of those sentences back to the operator verbatim.
//!
//! # Three rules, each with a test
//!
//! - **Provenance is truthful.** The card says where the disposition came
//!   from, and there are two honest answers: the intake lexicon read it off
//!   the prompt, or a session setting the operator chose earlier narrowed it
//!   (`/mode plan`, `/mode diagnose`). Saying "the operator did not choose it"
//!   in the second case is false, and a small model repeats what it is told.
//! - **The mechanism is never named in a refusal.** No "disposition", "mode",
//!   or "turn" reaches the model from a denial, because the word is what it
//!   echoes. The card is structured plumbing and keeps its keys; the privacy
//!   clause tells the model not to read them aloud.
//! - **A refusal bounds what may be *quoted*, never what must be *said*.** The
//!   model may not recite this notice or an internal policy, and it must still
//!   say plainly what remains undone. The first version of this text said only
//!   "do not report this refusal", and a 9b model, denied its write and told
//!   to stay quiet about it, reported the write as done instead.

use super::prompt_intake::{DispositionSource, PromptDisposition};

/// The model-facing lines for one disposition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DispositionVoice {
    /// Which disposition this entry speaks for.
    pub(crate) disposition: PromptDisposition,
    /// The `harness_action:` line in the active-prompt comprehension card.
    pub(crate) card_action: String,
    /// What is available instead, when a call is refused under this
    /// disposition. Empty for [`PromptDisposition::Act`], which refuses nothing.
    pub(crate) denied_guidance: String,
}

/// The complete disposition vocabulary: one [`DispositionVoice`] per
/// disposition plus the clauses shared by all of them.
///
/// Crate-private on purpose: no production caller threads a configured
/// instance through the consumers yet, and a public override surface with no
/// consumer is a half-live knob. When an `[intake]` override lands, it lands
/// here as a value, the way [`super::DispositionLexicon`] already does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DispositionVoices {
    voices: Vec<DispositionVoice>,
    /// Card provenance when the lexicon classified the prompt.
    pub(crate) provenance_inferred: String,
    /// Card provenance when a session setting narrowed the classification.
    pub(crate) provenance_policy: String,
    /// Card provenance when an unapproved plan clamp from an earlier turn
    /// narrowed the classification (#2881).
    pub(crate) provenance_pending_plan: String,
    /// Marks the card as plumbing and bounds what may be said about it.
    pub(crate) privacy: String,
    /// Appended to every refusal: what may not be quoted, and what must
    /// still be said.
    pub(crate) denied_privacy: String,
    /// The `select_operating_mode` description's sentence about what a
    /// selection does to the turn in flight.
    pub(crate) next_turn_scope: String,
    /// Added to a Plan card when sub-agents will carry the plan out (#3384):
    /// what the planner does, and what starts the work.
    pub(crate) plan_handoff: String,
}

impl Default for DispositionVoices {
    fn default() -> Self {
        Self {
            voices: vec![
                DispositionVoice {
                    disposition: PromptDisposition::Ask,
                    card_action: "harness_action: await the bounded operator clarification; do not call tools".to_string(),
                    denied_guidance: "The harness is awaiting the operator's clarification; no tool can run until they reply.".to_string(),
                },
                DispositionVoice {
                    disposition: PromptDisposition::Act,
                    card_action: "harness_action: decisions are locked; ordinary execution authority is available".to_string(),
                    denied_guidance: String::new(),
                },
                DispositionVoice {
                    disposition: PromptDisposition::Explain,
                    card_action: "harness_action: answer the question using the evidence needed; tools and permission requests remain subject to session grants".to_string(),
                    denied_guidance: "Use the available tools within session grants, or ask for the permission needed to complete the request.".to_string(),
                },
                DispositionVoice {
                    disposition: PromptDisposition::Research,
                    card_action: "harness_action: investigate and report supported findings; tools and permission requests remain subject to session grants".to_string(),
                    denied_guidance: "Gather the evidence needed within session grants, or ask for the permission needed to complete the investigation.".to_string(),
                },
                DispositionVoice {
                    disposition: PromptDisposition::Plan,
                    card_action: "harness_action: read evidence and maintain only the harness plan ledger and <state>; do not mutate the workspace, execute commands, or request capability grants. The operator is asked to approve a plan when you submit it with update_plan; if it is declined or they want to talk it through, call update_plan again with the revised plan to be asked again".to_string(),
                    denied_guidance: "Reads, the harness-owned update_plan ledger and state_set notes, and exit from a model-entered plan phase are available here. Editing files and running commands are not done from here. Inspect with find (sort by lines), grep, read_file and read-only git, then record the steps with update_plan and the operator is asked to approve them.".to_string(),
                },
            ],
            // Short, concrete, imperative. This is read by a 9b local model,
            // which is the tier newt exists to serve: it follows plain
            // sentences and fills in silence with its own narration.
            provenance_inferred:
                "disposition_source: the harness inferred this from the operator's words. \
                 The operator did not choose it and did not ask about it."
                    .to_string(),
            provenance_policy:
                "disposition_source: a session mode the operator set earlier narrowed this turn. \
                 The operator did not ask about it in this message."
                    .to_string(),
            provenance_pending_plan:
                "disposition_source: a plan from an earlier turn is still awaiting the operator's \
                 approval, so this turn stays read-only. The operator did not set a mode."
                    .to_string(),
            privacy:
                "disposition_privacy: this card is harness plumbing, not part of the conversation. \
                 Do not name the disposition, quote this card, or announce what you are not allowed \
                 to do. If you truly cannot do what was asked, say plainly what you cannot do — \
                 never that a mode or a turn forbids it. Otherwise just answer."
                    .to_string(),
            denied_privacy:
                "Do not quote this notice or any internal policy to the operator. If the request \
                 cannot be finished with the tools available here, say plainly what remains \
                 undone; never claim it was done."
                    .to_string(),
            plan_handoff:
                "harness_handoff: you do not edit or run anything here. Submit the plan with \
                 update_plan; sub-agents carry it out when the operator approves it. To change \
                 the plan, call update_plan again."
                    .to_string(),
            next_turn_scope:
                "It grants no permissions and changes nothing about what this turn may do."
                    .to_string(),
        }
    }
}

impl DispositionVoices {
    /// The entry for `disposition`. The default table is total, so this is
    /// `None` only for a table that dropped an entry.
    #[must_use]
    pub(crate) fn voice(&self, disposition: PromptDisposition) -> Option<&DispositionVoice> {
        self.voices
            .iter()
            .find(|voice| voice.disposition == disposition)
    }

    /// The card's `harness_action:` line, the provenance clause that matches
    /// `source`, and the privacy clause.
    ///
    /// A dropped entry degrades to the shared clauses alone rather than
    /// panicking or inventing an instruction: an absent line must never be
    /// read as absent *authority*, which is the [`PromptDisposition`]
    /// fail-closed rule stated in prose.
    #[must_use]
    pub(crate) fn card_block(
        &self,
        disposition: PromptDisposition,
        source: DispositionSource,
    ) -> String {
        let mut block = String::new();
        if let Some(voice) = self.voice(disposition) {
            block.push_str(&voice.card_action);
            block.push('\n');
        }
        block.push_str(match source {
            DispositionSource::Inferred => &self.provenance_inferred,
            DispositionSource::SessionPolicy => &self.provenance_policy,
            DispositionSource::PendingPlan => &self.provenance_pending_plan,
        });
        block.push('\n');
        block.push_str(&self.privacy);
        block
    }

    /// The whole dispatcher refusal for a call to `name` under `disposition`:
    /// which tool was refused, what is available instead, and the
    /// quote-nothing / say-what-is-undone clause.
    #[must_use]
    pub(crate) fn denied_block(&self, disposition: PromptDisposition, name: &str) -> String {
        let mut block = format!("Tool `{name}` is not available for this request.");
        if let Some(voice) = self.voice(disposition) {
            if !voice.denied_guidance.is_empty() {
                block.push(' ');
                block.push_str(&voice.denied_guidance);
            }
        }
        block.push(' ');
        block.push_str(&self.denied_privacy);
        block
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #3384: the shell is shown to a planner and refused when called. The
    /// refusal is the steer, so it names what does work there: the read tools
    /// and `update_plan`.
    #[test]
    fn the_plan_refusal_of_the_shell_names_the_read_tools_and_update_plan() {
        let block =
            DispositionVoices::default().denied_block(PromptDisposition::Plan, "run_command");
        for word in [
            "`run_command`",
            "find",
            "grep",
            "read_file",
            "git",
            "update_plan",
        ] {
            assert!(block.contains(word), "missing {word}: {block}");
        }
    }

    const EVERY_DISPOSITION: [PromptDisposition; 5] = [
        PromptDisposition::Ask,
        PromptDisposition::Act,
        PromptDisposition::Explain,
        PromptDisposition::Research,
        PromptDisposition::Plan,
    ];

    const EVERY_SOURCE: [DispositionSource; 3] = [
        DispositionSource::Inferred,
        DispositionSource::SessionPolicy,
        DispositionSource::PendingPlan,
    ];

    #[test]
    fn evidence_style_guidance_defers_authority_to_session_grants() {
        let voices = DispositionVoices::default();
        for disposition in [PromptDisposition::Explain, PromptDisposition::Research] {
            let voice = voices.voice(disposition).expect("configured voice");
            for text in [&voice.card_action, &voice.denied_guidance] {
                assert!(text.contains("session grants"), "{text}");
                assert!(text.contains("permission"), "{text}");
                for stale in [
                    "bounded read/recovery tools only",
                    "Only the bounded read-only",
                    "do not mutate or request capability grants",
                    "need an explicit action request",
                ] {
                    assert!(!text.contains(stale), "{text}");
                }
            }
        }
    }

    /// Whole-word membership, so `model-entered` does not count as `mode`.
    fn names_any(text: &str, words: &[&str]) -> Option<String> {
        text.split(|c: char| !c.is_ascii_alphanumeric())
            .map(str::to_ascii_lowercase)
            .find(|word| words.contains(&word.as_str()))
    }

    #[test]
    fn the_default_table_speaks_for_every_disposition() {
        let voices = DispositionVoices::default();
        for disposition in EVERY_DISPOSITION {
            assert!(
                voices.voice(disposition).is_some(),
                "no voice for {disposition:?}: a new disposition must be given one here, \
                 not left to a silent default at a call site"
            );
        }
    }

    /// #2051: the observed defect. The card said what the model must do and
    /// nothing about where the instruction came from, so a 9b model reported
    /// its compliance to the operator.
    #[test]
    fn every_card_block_states_provenance_and_privacy() {
        let voices = DispositionVoices::default();
        for disposition in EVERY_DISPOSITION {
            for source in EVERY_SOURCE {
                let block = voices.card_block(disposition, source);
                assert!(
                    block.contains("disposition_source:"),
                    "{disposition:?}/{source:?} card must say where this came from: {block}"
                );
                assert!(
                    block.contains("disposition_privacy:"),
                    "{disposition:?}/{source:?} card must say it is not for the operator: {block}"
                );
            }
        }
    }

    /// Review of #2057: `/mode plan` and `/mode diagnose` narrow the turn on
    /// the operator's own standing instruction, so "the operator did not
    /// choose it" is false there. Each source gets the sentence that is true
    /// for it, and the false one never appears under the other.
    #[test]
    fn provenance_matches_the_source_it_claims() {
        let voices = DispositionVoices::default();
        let inferred = voices.card_block(PromptDisposition::Explain, DispositionSource::Inferred);
        assert!(
            inferred.contains("inferred this from the operator's words"),
            "{inferred}"
        );
        assert!(inferred.contains("did not choose it"), "{inferred}");

        let policy =
            voices.card_block(PromptDisposition::Explain, DispositionSource::SessionPolicy);
        assert!(
            policy.contains("a session mode the operator set"),
            "{policy}"
        );
        assert!(
            !policy.contains("did not choose it"),
            "a policy-narrowed card must not deny the operator's own choice: {policy}"
        );
        assert!(
            !policy.contains("inferred this"),
            "a policy-narrowed card must not claim the words decided it: {policy}"
        );

        // #2881: a carried, unapproved plan clamp is neither the operator's
        // mode nor the prompt's words.
        let pending = voices.card_block(PromptDisposition::Plan, DispositionSource::PendingPlan);
        assert!(
            pending.contains("still awaiting the operator's approval"),
            "{pending}"
        );
        assert!(
            pending.contains("The operator did not set a mode."),
            "{pending}"
        );
        assert!(
            !pending.contains("a session mode the operator set"),
            "{pending}"
        );
        assert!(!pending.contains("inferred this"), "{pending}");
    }

    /// The privacy clause suppresses the *mechanism*, never the substance. A
    /// model that cannot do the work still owes the operator a plain answer,
    /// so the clause must keep saying so.
    #[test]
    fn the_privacy_clause_still_permits_saying_what_cannot_be_done() {
        let voices = DispositionVoices::default();
        assert!(
            voices.privacy.contains("say plainly what you cannot do"),
            "privacy must not become a gag on honest limits: {}",
            voices.privacy
        );
    }

    /// A refusal names the tool it refused, forbids quoting the notice, and
    /// separately requires saying what remains undone. The first version said
    /// only "do not report this refusal", and the observed 9b model, denied
    /// its write and told to stay quiet, reported the write as done.
    #[test]
    fn every_refusal_separates_quoting_from_saying() {
        let voices = DispositionVoices::default();
        for disposition in EVERY_DISPOSITION {
            let denied = voices.denied_block(disposition, "write_file");
            assert!(
                denied.starts_with("Tool `write_file` is not available"),
                "{denied}"
            );
            assert!(
                denied.contains("Do not quote this notice"),
                "{disposition:?} refusal must bound quoting: {denied}"
            );
            assert!(
                denied.contains("say plainly what remains undone"),
                "{disposition:?} refusal must still require the honest answer: {denied}"
            );
            assert!(
                denied.contains("never claim it was done"),
                "{disposition:?} refusal must forbid the false-success answer: {denied}"
            );
        }
    }

    /// The word the model echoes is the word it was handed. No refusal names
    /// the mechanism — not by its name, not as a mode, not as a turn — and
    /// none opens with the "This is an X turn" framing the evidenced model
    /// read aloud.
    #[test]
    fn no_refusal_names_the_mechanism() {
        let voices = DispositionVoices::default();
        for disposition in EVERY_DISPOSITION {
            let denied = voices.denied_block(disposition, "run_command");
            assert_eq!(
                names_any(&denied, &["disposition", "mode", "turn"]),
                None,
                "{disposition:?} refusal names the mechanism: {denied}"
            );
            assert!(
                !denied.contains("This is an") && !denied.contains("This is a "),
                "{disposition:?} refusal reintroduces the \"This is an X turn\" phrasing: {denied}"
            );
        }
        assert_eq!(
            names_any(&voices.next_turn_scope, &["disposition", "mode"]),
            None,
            "the operating-mode scope sentence names the mechanism: {}",
            voices.next_turn_scope
        );
    }

    /// A dropped entry must fail toward *less* instruction, never toward an
    /// invented one, and must still carry the shared clauses.
    #[test]
    fn a_dropped_entry_degrades_to_the_shared_clauses() {
        let mut voices = DispositionVoices::default();
        voices
            .voices
            .retain(|voice| voice.disposition != PromptDisposition::Explain);
        let block = voices.card_block(PromptDisposition::Explain, DispositionSource::Inferred);
        assert!(!block.contains("harness_action:"), "{block}");
        assert!(block.contains("disposition_source:"), "{block}");
        assert_eq!(
            voices.denied_block(PromptDisposition::Explain, "edit_file"),
            format!(
                "Tool `edit_file` is not available for this request. {}",
                voices.denied_privacy
            )
        );
    }

    /// Every site [`no_other_module_hand_writes_the_disposition_vocabulary`]
    /// scans, **validated on the way out** (#2191).
    ///
    /// That guard is a NEGATIVE assertion — `!source.contains(sentence)` — and
    /// a negative assertion fails OPEN against haystack loss: a source that
    /// contributes nothing satisfies it trivially. The owned sentences were
    /// already floored (`assert!(!text.is_empty())`); the haystacks were not.
    /// Measured rather than theorised — the control is in the #2191 thread.
    ///
    /// Modelled on `newt-tui`'s `production_source`: the check lives at the one
    /// place every consumer goes through, so a future consumer cannot forget to
    /// write it. It deliberately does NOT borrow that helper's literal-marker
    /// cut — that is the ceiling #2202 is about, and this guard scans whole
    /// files rather than production halves, so it has no reason to inherit it.
    fn scanned_sites() -> [(&'static str, &'static str); 12] {
        // `prompt_intake.rs` was split into `prompt_intake_tests/` (#2189 lane).
        // EVERY child is listed: this is a NEGATIVE assertion over the included
        // text, so a file that stops being scanned stops being checked without
        // ever going red — the vacuous-negative shape of #2150.
        const SITES: [(&str, &str); 12] = [
            ("prompt_intake.rs", include_str!("prompt_intake.rs")),
            (
                "prompt_intake_tests/atomic_ask.rs",
                include_str!("prompt_intake_tests/atomic_ask.rs"),
            ),
            (
                "prompt_intake_tests/card_and_artifact.rs",
                include_str!("prompt_intake_tests/card_and_artifact.rs"),
            ),
            (
                "prompt_intake_tests/clarification_gate.rs",
                include_str!("prompt_intake_tests/clarification_gate.rs"),
            ),
            (
                "prompt_intake_tests/disposition_inference.rs",
                include_str!("prompt_intake_tests/disposition_inference.rs"),
            ),
            (
                "prompt_intake_tests/imperative_recognition.rs",
                include_str!("prompt_intake_tests/imperative_recognition.rs"),
            ),
            (
                "prompt_intake_tests/informational_authority.rs",
                include_str!("prompt_intake_tests/informational_authority.rs"),
            ),
            (
                "prompt_intake_tests/mod.rs",
                include_str!("prompt_intake_tests/mod.rs"),
            ),
            (
                "prompt_intake_tests/negation.rs",
                include_str!("prompt_intake_tests/negation.rs"),
            ),
            ("tool_search.rs", include_str!("tool_search.rs")),
            ("tools/catalog.rs", include_str!("tools/catalog.rs")),
            ("operating_mode.rs", include_str!("operating_mode.rs")),
        ];

        // FLOOR 1 — PER ENTRY, never aggregate. An aggregate byte count would
        // let a 73 kB `tools/catalog.rs` mask an emptied 2 kB family file. The
        // per-file rows in `content_addressable_ratchet.rs` exist for exactly
        // this reason: "the aggregate alone would net to zero and report
        // success while the rule was being broken".
        //
        // The floor is "any text at all", NOT a byte count, and that is a
        // deliberate departure from `progress_sink.rs`'s `> 1_000`. Its three
        // subjects are whole driver modules; these twelve are not comparable.
        // The smallest legitimate member here is 2,294 bytes today, but a
        // one-test family file is half that and the decomposition lane keeps
        // producing smaller ones — a floor that tracks how big these files
        // happen to be must be revised every time one is split, and a floor
        // revised under time pressure is the one that gets lowered. This floor
        // is chosen for what makes `!contains` vacuous instead.
        for (name, source) in SITES {
            assert!(
                !source.trim().is_empty(),
                "{name} scanned as empty — a negative assertion over it would \
                 pass having read nothing"
            );
        }

        // FLOOR 2 — on the SET, which is the failure this guard actually had.
        //
        // #2190: `prompt_intake.rs` became eight children while this list still
        // named four sites, and the privacy clause pasted VERBATIM into a
        // relocated child passed. No per-entry check can see a site that is not
        // in the list, so completeness is DERIVED rather than pinned by hand:
        // every `#[path = "…"]` module a scanned source declares must itself be
        // scanned. Split a file into more children and forget this list, and
        // the guard fails instead of quietly narrowing.
        //
        // Applied to EVERY scanned source, not only module roots. A source
        // declaring no out-of-line module contributes nothing here, which is
        // correct — `tool_search.rs`, `tools/catalog.rs` and `operating_mode.rs`
        // declare none today. Restricting the check to `*/mod.rs` would have
        // missed `prompt_intake.rs`'s own declaration of the module root, and
        // that row going missing is the same defect one level up.
        let mut declarations = 0usize;
        for (name, source) in SITES {
            // `#[path]` on an out-of-line module resolves against the directory
            // holding the declaring file, which is what these names are
            // relative to.
            let dir = name.rsplit_once('/').map_or("", |(parent, _)| parent);
            for rest in source.split("#[path = \"").skip(1) {
                let declared = rest
                    .split('"')
                    .next()
                    .expect("a `#[path = \"…\"]` attribute closes its quote");
                declarations += 1;
                let expected = if dir.is_empty() {
                    declared.to_string()
                } else {
                    format!("{dir}/{declared}")
                };
                assert!(
                    SITES.iter().any(|(listed, _)| *listed == expected),
                    "{name} declares module `{declared}`, but {expected} is not \
                     scanned. A site that is not listed is a site this guard \
                     does not check — ADD the row; never drop one to make this \
                     pass."
                );
            }
        }

        // The parse is itself a predicate over a set, so it gets the same
        // treatment this whole guard is about. If rustfmt ever respelled the
        // attribute (`#[path="x.rs"]`, no spaces), every split above would
        // yield nothing and the loop would pass having found nothing — this
        // issue's own defect, reappearing inside the fix for it. Eight
        // declarations are parsed today; the floor is that SOMETHING is.
        assert!(
            declarations > 0,
            "no `#[path = \"…\"]` declaration parsed out of any scanned source, \
             so the completeness check above read nothing. The attribute's \
             exact spelling is load-bearing here."
        );

        // What this does NOT cover, stated so it is not read as more than it
        // is: dropping a row for a file that is not a module root — say
        // `tool_search.rs` — is still caught only in review. Nothing available
        // at compile time enumerates "every file that could hand-write this
        // vocabulary". Floor 2 covers the SPLIT case, which is the one that
        // actually failed.
        SITES
    }

    /// The single-owner ratchet, over every owned output and every consuming
    /// site. `include_str!` is compile-time, so this stays inside the
    /// fully-mocked unit tier — no filesystem at run time.
    ///
    /// Four sites once carried their own copy of this vocabulary. The count
    /// may only go DOWN, and a site that reconstructs any owned sentence by
    /// hand — a card line, a refusal, the scope note, the next-turn sentence,
    /// or a shared clause — fails here.
    #[test]
    fn no_other_module_hand_writes_the_disposition_vocabulary() {
        let voices = DispositionVoices::default();
        let mut owned: Vec<(String, String)> = Vec::new();
        for disposition in EVERY_DISPOSITION {
            let Some(voice) = voices.voice(disposition) else {
                continue;
            };
            // Compare against the text after the `harness_action: ` key so a
            // site that reconstructs only the payload is caught too.
            let payload = voice
                .card_action
                .strip_prefix("harness_action: ")
                .unwrap_or(&voice.card_action);
            owned.push((format!("{disposition:?} card line"), payload.to_string()));
            if !voice.denied_guidance.is_empty() {
                owned.push((
                    format!("{disposition:?} refusal guidance"),
                    voice.denied_guidance.clone(),
                ));
            }
        }
        owned.push((
            "inferred provenance".into(),
            voices.provenance_inferred.clone(),
        ));
        owned.push(("policy provenance".into(), voices.provenance_policy.clone()));
        owned.push((
            "pending-plan provenance".into(),
            voices.provenance_pending_plan.clone(),
        ));
        owned.push(("privacy clause".into(), voices.privacy.clone()));
        owned.push(("refusal clause".into(), voices.denied_privacy.clone()));
        owned.push(("next-turn scope".into(), voices.next_turn_scope.clone()));
        for (name, source) in scanned_sites() {
            for (what, text) in &owned {
                assert!(!text.is_empty(), "{what} is empty");
                assert!(
                    !source.contains(text.as_str()),
                    "{name} hand-writes the {what}. This vocabulary has exactly one owner \
                     (disposition_voice.rs); read it from there."
                );
            }
        }
    }
}
