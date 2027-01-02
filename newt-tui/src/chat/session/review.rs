/// #3370: ask whether to approve the plan in the step ledger, and act on
/// the answer. One body for the question at a plan turn's end and for the
/// same question asked again after `/flock shepherd on|off`.
macro_rules! ask_plan_approval {
    ($session:ident, $gate:expr, $entry:expr, $ledger_now:expr, $ledger_plan:expr, $show_checks:expr, $member_caveats:expr $(,)?) => {{
        let entry: newt_core::agentic::PlanEntry = $entry;
        let ledger_now: &newt_core::PlanSnapshot = $ledger_now;
        let ledger_plan: Option<&str> = $ledger_plan;
        let member_caveats = $member_caveats;
        #[cfg(all(unix, feature = "rich-tui"))]
        let mount = {
            let mount = $session.stores.step_ledger.display_plan().0;
            ($session.ui.signal)(crate::cockpit::session::Signal::ProposedPlan(mount));
            mount
        };
        // Members landed part of this plan on a
        // branch: what is left goes to members
        // too, however little it is.
        let landed_part = $session
            .preferences
            .conversation_mode_states
            .stopped_run()
            .is_some_and(|stopped| stopped.tip.is_some());
        let setting = newt_core::config::shepherd_setting(&$session.env.cfg);
        let shepherd_at = ShepherdAt::for_plan(
            setting,
            ledger_now,
            landed_part,
            $session.members.shepherd_host.is_some(),
        );
        // Members are offered only when both
        // seats can start on their routes. The
        // operator is told why they are not, before the
        // question, and the plain approval
        // stays available.
        let member_roles = (shepherd_at.at != newt_core::config::AtApproval::Implement
            && !ledger_now.lift_target_paths)
            .then(|| crate::shepherd_run::seated_on(&$session.env.cfg, &$session.backend.choice));
        // Members can't be handed a plan whose limit is in question: the
        // operator settles that first.
        let lift_proposed = ledger_now.lift_target_paths && ledger_now.target_paths.is_some();
        let route = match member_roles {
            _ if lift_proposed => PlanApprovalRoute::ThisSession,
            Some(Ok(roles)) => PlanApprovalRoute::Flock(Box::new(roles)),
            #[cfg(feature = "rich-tui")]
            Some(Err(_))
                if $session.ui.interactive
                    && $session.preferences.active_operating_mode != OperatingMode::FullAuto =>
            {
                crate::seat_picker::repair_before_approval(
                    &$session.env.cfg,
                    &$session.backend.choice,
                    $session.ui.ask_surface,
                    &mut |rows| $session.ui.surface.open_panel(PanelMode::Inline(rows)),
                )
                .into()
            }
            Some(Err(problem)) => {
                let problem = newt_core::agentic::shepherd::redact_seat_diagnostic(&problem);
                print_newt(
                    &format!("{problem} — members are not offered for this plan."),
                    $session.ui.color,
                    $session.ui.verbose,
                );
                PlanApprovalRoute::ThisSession
            }
            None => PlanApprovalRoute::ThisSession,
        };
        // A plan approved for this session loses its file list with the
        // approval, so the turn that implements it is not told of one.
        let unlimited = matches!(route, PlanApprovalRoute::ThisSession)
            .then(|| without_file_limit(ledger_now))
            .flatten();
        // Resolve the selected checkout first. The approval window and the
        // transcript must show the same commands, including its defaults.
        let checkout = if let PlanApprovalRoute::Flock(seated) = &route {
            let (roles, _, routes) = seated.as_ref();
            let bound = (|| {
                let (host, parent) = $session
                    .members
                    .shepherd_host
                    .as_ref()
                    .zip($session.history.active_prompt_context.as_ref())
                    .ok_or("The flock checkout requires an active plan.")?;
                let cwd = $session
                    .env
                    .worktree_session
                    .task_root(std::path::Path::new($session.env.workspace))?;
                crate::shepherd_run::checkout_for_approval(
                    host.clone(),
                    cwd.as_deref().unwrap_or(&$session.env.session_cwd),
                    ledger_now,
                    parent,
                    &member_caveats(),
                    $session
                        .preferences
                        .conversation_mode_states
                        .stopped_run()
                        .as_ref(),
                    &roles.coder,
                )
            })();
            if let Ok(checkout) = &bound {
                print_newt(
                    &format!(
                        "Member checkout: {} @ {}",
                        checkout.host.root(),
                        checkout.start,
                    ),
                    $session.ui.color,
                    $session.ui.verbose,
                );
                for line in crate::shepherd_run::unused_seat_models(
                    &$session.env.cfg,
                    &$session.backend.choice,
                ) {
                    print_newt(&line, $session.ui.color, $session.ui.verbose);
                }
                for (seat, route) in [("coder", &routes.coder), ("reviewer", &routes.reviewer)] {
                    let backend = route.name.as_deref().unwrap_or("cli");
                    let model = route.model.as_deref().unwrap_or("backend default model");
                    let line = newt_core::agentic::shepherd::redact_seat_diagnostic(&format!(
                        "Flock {seat} · {backend} · {model}"
                    ));
                    print_newt(&line, $session.ui.color, $session.ui.verbose);
                }
                for line in plan_check_notices(
                    ledger_now,
                    checkout.default_check.as_deref(),
                    Some(&roles.coder),
                    $session.preferences.active_operating_mode != OperatingMode::FullAuto,
                    // The checklist above names each
                    // command, exactly, under its step.
                    $show_checks,
                )
                .0
                .into_iter()
                .chain(tdd_notice(ledger_now, Some(&roles.coder)))
                {
                    print_newt(&line, $session.ui.color, $session.ui.verbose);
                }
            }
            Some(bound)
        } else {
            None
        };
        let (effects, start) = finish_plan_approval(
            $gate,
            PlanApprovalRequest {
                states: &$session.preferences.conversation_mode_states,
                entry,
                parent: $session.history.active_prompt_context.as_ref(),
                // The turn binding still holds the initiative
                // captured for this turn.
                seed: PlanApprovalSeed {
                    exit_guidance: &newt_core::agentic::exit_plan_mode_result(
                        newt_core::initiative::effective_initiative(),
                    ),
                    ledger_plan: unlimited
                        .as_ref()
                        .and_then(|(_, block)| block.as_deref())
                        .or(ledger_plan),
                },
                file_limited: ledger_now.target_paths.is_some(),
                lift_proposed,
                auto_approve: $session.preferences.active_operating_mode == OperatingMode::FullAuto,
                shepherd: shepherd_at,
            },
            route,
            || checkout.expect("flock checkout prepared above"),
            member_caveats,
        );
        #[cfg(all(unix, feature = "rich-tui"))]
        if effects.approved {
            // A shepherded plan can remain clamped while members run.
            // Even automatic approval can precede the first repaint.
            $session
                .preferences
                .conversation_mode_states
                .plan
                .drafting
                .store(false, std::sync::atomic::Ordering::Release);
            ($session.ui.signal)(crate::cockpit::session::Signal::ApprovedPlan(mount));
        }
        if let Some(plan) = plan_after_question(ledger_now, &effects) {
            newt_core::StepLedger::restore($session.stores.step_ledger, &plan);
        }
        if let Some(start) = start {
            $session.plans.pending_shepherd = Some(start);
        }
        if effects.switch_to_dev {
            // Same two writes `/mode dev` performs: the process-global
            // session mode the next turn's caveats derive from, and the
            // loop's own mirror of it.
            newt_core::operating_mode::set_session_operating_mode(OperatingMode::Dev);
            $session.preferences.active_operating_mode = OperatingMode::Dev;
        }
        if effects.switch_to_chat {
            // #3648: the same two writes `/mode chat` performs.
            newt_core::operating_mode::set_session_operating_mode(OperatingMode::Chat);
            $session.preferences.active_operating_mode = OperatingMode::Chat;
        }
        if let Err(error) = effects.apply_abandonment(
            &$session.preferences.conversation_mode_states,
            $session.stores.step_ledger,
            $session
                .history
                .conversation_store
                .as_ref()
                .map(|store| (store, $session.history.active_conversation_id.as_str())),
        ) {
            print_newt(
                &format!("Could not clear the saved plan: {error}"),
                $session.ui.color,
                $session.ui.verbose,
            );
        }
        let implementing = effects
            .queued
            .as_ref()
            .is_some_and(|turn| turn.kind == PlanTurnKind::Approval);
        if let Some(queued) = effects.queued {
            $session.plans.pending_plan_turn = Some(queued);
        }
        print_newt(&effects.notice, $session.ui.color, $session.ui.verbose);
        // #3370: `/flock shepherd` in the discussion field ran there; the
        // same plan is asked about again. A change at the chat prompt asks
        // about a plan that still waits (`ask_again_about_a_waiting_plan`).
        $session.plans.waiting_plan = (!effects.abandoned && !implementing).then(|| WaitingPlan {
            entry,
            asked_under: setting,
            conversation: $session.history.active_conversation_id.clone(),
        });
        if let Some(reply) = effects.shepherding {
            print_newt(&reply, $session.ui.color, $session.ui.verbose);
            $session.plans.pending_reapproval = Some(AwaitingApproval {
                entry,
                caveats: member_caveats(),
            });
        }
    }};
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:44 EST | Date: 2026-12-27
