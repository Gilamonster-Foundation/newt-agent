//! Present the answer and any plan draft before evaluating approval.
use super::*;

pub(super) struct Reply<'a> {
    pub(super) text: &'a str,
    pub(super) was_streamed: bool,
    pub(super) turn_end_reason: Option<newt_core::TurnEndReason>,
    pub(super) turn_round_cap_hit: bool,
}

pub(super) struct ReplyDisplay {
    pub(super) paused: bool,
    pub(super) presented_draft: bool,
}

impl Surface<'_> {
    pub(super) fn show_reply(
        &self,
        cfg: &newt_core::Config,
        stores: &Stores<'_>,
        states: &ConversationModeStates,
        active_prompt_context: Option<&newt_core::TurnPromptContext>,
        reply: Reply<'_>,
    ) -> ReplyDisplay {
        let Reply {
            text,
            was_streamed,
            turn_end_reason,
            turn_round_cap_hit,
        } = reply;
        #[cfg(not(feature = "live-spill"))]
        let _ = stores;
        let paused = paused_at_round_cap(turn_end_reason, turn_round_cap_hit);
        let display_reply = decorate_round_cap_reply(text, turn_end_reason, turn_round_cap_hit);
        // Same knob as tool output: `/spill summary`
        // folds the report, `/spill excerpt` shows it.
        #[cfg(feature = "live-spill")]
        let display_reply =
            observed_report_folds(self.surface_is_rich, stores.spill_summary_override)
                .then(|| {
                    fold_observed_report(&display_reply, |report| {
                        use newt_core::agentic::CompletedSpillRenderer;
                        stores
                            .completed_spills
                            .retain(report)
                            .map(|id| stores.completed_spills.recovery_hint(&id))
                    })
                })
                .flatten()
                .unwrap_or(display_reply);
        // The owning presenter can reflow a complete
        // reply. An existing stream keeps its one writer.
        #[cfg(all(unix, feature = "rich-tui", feature = "live-spill"))]
        let queued = stores.completed_spills.reply(
            &display_reply,
            self.terminal_owns_turn && !was_streamed && markdown_enabled(cfg, self.color),
        );
        #[cfg(not(all(unix, feature = "rich-tui", feature = "live-spill")))]
        let queued = false;
        if was_streamed && paused {
            // The model text was emitted incrementally;
            // only the deterministic footer remains to be
            // rendered. Non-streamed replies render the
            // already-decorated value below.
            print_newt(round_cap_pause_footer(), self.color, self.verbose);
        } else if !was_streamed && !queued {
            // Step 25.4 (#568): the non-stream fallback also
            // renders Markdown when it is active.
            if markdown_enabled(cfg, self.color) {
                let cols = crossterm::terminal::size()
                    .map(|(c, _)| c as usize)
                    .unwrap_or(80)
                    .max(20);
                print!("{}", newt_core::agentic::REPLY_MARKER);
                print!(
                    "{}",
                    newt_core::agentic::render_markdown(
                        &display_reply,
                        newt_core::agentic::RenderOpts {
                            color: true,
                            cols: newt_core::agentic::reply_cols(cols),
                        },
                    )
                );
                println!();
            } else {
                print_newt(&display_reply, self.color, self.verbose);
            }
        }
        // #2424: present the Plan-phase draft exactly
        // once, whether the model called
        // `exit_plan_mode` or the turn simply ended.
        // One code path covers both.
        // #2424: present the Plan-phase draft exactly
        // once, whether the model called
        // `exit_plan_mode` or the turn simply ended.
        // Only a draft bound to THIS objective is shown.
        let presented_draft = match plan_objective(active_prompt_context)
            .and_then(|objective| states.plan_draft.take_for_presentation(objective))
        {
            Some(plan) => {
                let cols = crossterm::terminal::size()
                    .map(|(c, _)| c as usize)
                    .unwrap_or(80)
                    .max(20);
                print!("{}", newt_core::agentic::REPLY_MARKER);
                print!(
                    "{}",
                    newt_core::agentic::render_markdown(
                        &plan.draft.markdown,
                        newt_core::agentic::RenderOpts {
                            color: self.color,
                            cols: newt_core::agentic::reply_cols(cols),
                        },
                    )
                );
                println!();
                if self.verbose {
                    print_newt(
                        &format!("plan draft revision {} ({})", plan.draft.revision, plan.id),
                        self.color,
                        self.verbose,
                    );
                }
                true
            }
            None => false,
        };
        ReplyDisplay {
            paused,
            presented_draft,
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:06 EST | Date: 2026-12-27
