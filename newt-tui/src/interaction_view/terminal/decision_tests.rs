//! Exercise real harness choices through the Rich terminal decoder.
use super::*;
use crate::permissions::{permission_interaction, PromptChoice};
use crossterm::event::{KeyEvent, MouseButton::Left, MouseEvent, MouseEventKind};
use newt_policy::{DenialKind, PermissionRequest};
use ratatui::{backend::TestBackend, Terminal};

fn permission(kind: DenialKind, target: &str) -> SurfaceInteraction {
    let roots: String = (1..=30).map(|i| format!("Read root {i}\n\n")).collect();
    permission_interaction(
        &PermissionRequest {
            tool: "lifecycle".into(),
            kind,
            target: target.into(),
            reason: format!("{roots}Write root: workspace only"),
            harness_bound: false,
        },
        &crate::danger::DangerTable::builtin(),
        PromptChoice::Deny,
    )
}

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn pointer(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn render(input: &mut ModalInput, window: &mut Window<'_>, width: u16, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| draw_in(f, input, None, window)).unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

/// Keep the authored checklist out of the actual offer and answer log.
/// The body and inspector should show literal text even if it looks like
/// Markdown, and scrolling should never move or submit the selected choice.
#[cfg(unix)]
#[test]
fn review_keeps_plan_steps_literal_and_choices_stationary() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let question = "Edit only approved files\nHost checks\nApprove the work?";
    let form = crate::permissions::choice_form(question, newt_core::agentic::PLAN_APPROVAL_CHOICES);
    let other =
        crate::permissions::choice_form(question, &newt_policy::permissions::PUBLICATION_CHOICES);
    let mut steps = vec![" [>] read **literal** | path".to_string()];
    steps.extend((2..=60).map(|n| format!(" [ ] verify phase {n}")));
    assert!(plan_review(&other, &steps).is_none());
    let display = plan_review(&form, &steps).unwrap();
    assert_eq!(form.definition.markdown, question);
    assert_eq!(
        form.definition.note.as_deref(),
        Some(newt_core::tty::MODAL_CONTROL_HINT)
    );
    assert_eq!(display.definition.controls, form.definition.controls);
    assert_eq!(display.definition.note, form.definition.note);
    assert_eq!(display.default_choice(), form.default_choice());
    let mut input = ModalInput::new(&display);
    input.resizable = true;
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    let height = requested_rows(&display, (102, 57));
    assert!(height <= 29);
    let first = render(&mut input, &mut window, 102, height);
    let text = first.join("\n");
    for expected in [
        "Host checks",
        "Approve the work?",
        "Plan · 60 steps",
        "**literal** | path",
        "PgUp/PgDn",
    ] {
        assert!(text.contains(expected), "missing {expected} in {text}");
    }
    assert!(!text.contains("Shift+PgUp"), "no history reader here");
    let arrows = if input.button_rows > 1 {
        "↑↓"
    } else {
        "←→"
    };
    assert!(text.contains(arrows), "{text}");
    assert!(input.inspection_text.contains("verify phase 60"));
    assert_eq!(input.window_event(key(KeyCode::F(2)), &mut window), None);
    let folded = render(&mut input, &mut window, 102, height).join("\n");
    assert!(folded.contains("Plan · 60 steps") && !folded.contains("**literal**"));
    assert_eq!(input.window_event(key(KeyCode::F(2)), &mut window), None);
    assert_eq!(render(&mut input, &mut window, 102, height), first);
    let first_button = usize::from(window.area().bottom() - 1 - input.button_rows);
    let at = window.area();
    let selected = input.selection();
    assert_eq!(
        input.window_event(
            pointer(MouseEventKind::ScrollDown, at.x + 3, at.y + 3),
            &mut window
        ),
        None
    );
    assert!(input.scroll > 0);
    for _ in 0..20 {
        assert_eq!(
            input.window_event(key(KeyCode::PageDown), &mut window),
            None
        );
    }
    let last = render(&mut input, &mut window, 102, height);
    assert!(last.join("\n").contains("verify phase 60"), "{last:?}");
    assert_eq!(input.selection(), selected);
    assert_eq!(first[first_button..], last[first_button..]);
    assert_eq!(
        input.window_event(key(KeyCode::Enter), &mut window),
        Some(PromptLine::Line("yes".into()))
    );
}

fn interpreter() -> SurfaceInteraction {
    permission_interaction(
        &PermissionRequest {
            tool: "run_command".into(),
            kind: DenialKind::Exec,
            target: "/bin/bash".into(),
            reason: "outside the granted authority".into(),
            harness_bound: false,
        },
        &crate::danger::DangerTable::builtin(),
        PromptChoice::Deny,
    )
}

fn retry() -> SurfaceInteraction {
    let mut request = interpreter();
    request.attach_shell_review(Some(newt_policy::permissions::ShellReview {
        command: "bash task.sh 2>&1; echo \"EXIT=$?\"",
        cwd: "project",
        activity: Some("active"),
        script: None,
    }));
    request.pending_command.as_mut().unwrap().output =
        (1..=60).map(|i| format!("attempt {i} EXIT=126")).collect();
    request
}

#[test]
fn lean_review_traces_match_the_decision_window() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let request = retry();
    let mut count = 0;
    for line in include_str!("../../../../formal/NewtInteraction/terminal.tsv").lines() {
        let fields: Vec<_> = line.split('\t').collect();
        let ["review", actions, armed, command, output, confirm] = fields.as_slice() else {
            continue;
        };
        count += 1;
        let mut input = if *armed == "true" {
            ModalInput::new(&request)
        } else {
            ModalInput::new_shared(&request)
        };
        let initial = input.selection();
        let mut layouts = Layouts::for_input(&input);
        let windows = layouts.open();
        let mut window = windows.active(&input);
        let mut frame = render(&mut input, &mut window, 102, 29);
        for action in actions.bytes() {
            let code = KeyCode::F(action - b'0');
            assert_eq!(input.window_event(key(code), &mut window), None, "{line}");
            assert_eq!(input.selection(), initial, "{line}");
            frame = render(&mut input, &mut window, 102, 29);
        }
        let text = frame.join("\n");
        assert_eq!(
            text.contains("bash task.sh"),
            *command == "true",
            "{line}\n{text}"
        );
        assert_eq!(
            text.contains("attempt 1 EXIT=126"),
            *output == "true",
            "{line}\n{text}"
        );
        let expected = (*confirm == "true").then(|| PromptLine::Line("deny".into()));
        assert_eq!(
            input.window_event(key(KeyCode::Enter), &mut window),
            expected,
            "{line}"
        );
    }
    assert!(count > 0, "missing review traces");
}

#[test]
fn nested_command_and_output_leave_the_permission_alone() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let request = retry();
    let mut input = ModalInput::new(&request);
    let initial = input.selection();
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    let height = requested_rows(&request, (102, 57));
    let first = render(&mut input, &mut window, 102, height);
    let text = first.join("\n");
    for expected in [
        "interpreter",
        "one invocation",
        "Command",
        "F2",
        "Previous output",
        "F3",
        "bash task.sh 2>&1; echo \"EXIT=$?\"",
        "project",
    ] {
        assert!(text.contains(expected), "missing {expected}\n{text}");
    }
    assert!(!text.contains("EXIT=126"));
    // Clicking the body and releasing on a response can never answer it.
    let x = window.area().x + 5;
    let cmd_row = first.iter().position(|r| r.contains("Command")).unwrap() as u16;
    let allow = first.iter().position(|r| r.contains("llow once")).unwrap() as u16;
    assert_eq!(
        input.window_event(pointer(MouseEventKind::Down(Left), x, cmd_row), &mut window),
        None
    );
    assert_eq!(
        input.window_event(pointer(MouseEventKind::Up(Left), x, allow), &mut window),
        None
    );
    assert_eq!(input.selection(), initial);
    let area = window.area();
    let buttons = usize::from(area.bottom() - 1 - input.button_rows);
    let y = first
        .iter()
        .position(|row| row.contains("Previous output"))
        .unwrap() as u16;
    let click = |kind| pointer(kind, area.x + 4, y);
    for kind in [
        MouseEventKind::Down(Left),
        MouseEventKind::Drag(Left),
        MouseEventKind::Up(Left),
    ] {
        assert_eq!(input.window_event(click(kind), &mut window), None);
    }
    assert_eq!(render(&mut input, &mut window, 102, height), first);
    for kind in [MouseEventKind::Down(Left), MouseEventKind::Up(Left)] {
        assert_eq!(input.window_event(click(kind), &mut window), None);
    }
    let both = render(&mut input, &mut window, 102, height).join("\n");
    assert!(
        both.contains("bash task") && both.contains("attempt 1 EXIT=126"),
        "{both}"
    );
    assert_eq!(
        input.window_event(click(MouseEventKind::ScrollDown), &mut window),
        None
    );
    assert_eq!(input.scroll, 1);
    for _ in 0..20 {
        assert_eq!(
            input.window_event(key(KeyCode::PageDown), &mut window),
            None
        );
    }
    let last = render(&mut input, &mut window, 102, height);
    assert!(last.join("\n").contains("attempt 60 EXIT=126"), "{last:?}");
    assert_eq!(&first[buttons..], &last[buttons..]);
    assert_eq!(input.window_event(key(KeyCode::F(3)), &mut window), None);
    assert_eq!(render(&mut input, &mut window, 102, height), first);
    assert_eq!(input.window_event(key(KeyCode::F(6)), &mut window), None);
    assert!(window.folded());
    assert_eq!(input.window_event(key(KeyCode::Enter), &mut window), None);
    assert!(!window.folded());
    render(&mut input, &mut window, 102, height);
    assert_eq!(input.selection(), initial);
    assert_eq!(
        input.window_event(key(KeyCode::Enter), &mut window),
        Some(PromptLine::Line("deny".into()))
    );
}

#[test]
fn a_short_command_reserves_only_the_space_its_sections_need() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let mut request = retry();
    request.pending_command.as_mut().unwrap().output = vec!["EXIT=126".to_owned()].into();
    let mut input = ModalInput::new(&request);
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    let height = requested_rows(&request, (102, 57));
    assert!(height < 25, "a short command took {height} out of 57 rows");
    let first = render(&mut input, &mut window, 102, height).join("\n");
    assert!(
        first.contains("1 line") && !first.contains("1 lines"),
        "{first}"
    );
    assert_eq!(input.window_event(key(KeyCode::F(3)), &mut window), None);
    let opened = render(&mut input, &mut window, 102, height).join("\n");
    assert!(
        opened.contains("one invocation") && opened.contains("EXIT=126"),
        "{opened}"
    );
}

#[test]
fn an_offscreen_section_shortcut_reveals_the_requested_body() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let mut request = retry();
    request.pending_command.as_mut().unwrap().command = "printf '%s' item\n".repeat(60);
    let mut input = ModalInput::new(&request);
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    render(&mut input, &mut window, 80, 23);
    assert_eq!(input.window_event(key(KeyCode::F(3)), &mut window), None);
    let open = render(&mut input, &mut window, 80, 23).join("\n");
    assert!(
        open.contains("Previous output") && open.contains("attempt 1 EXIT=126"),
        "{open}"
    );
    assert_eq!(input.window_event(key(KeyCode::F(2)), &mut window), None);
    let closed = render(&mut input, &mut window, 80, 23).join("\n");
    assert!(
        closed.contains("Command") && !closed.contains("printf"),
        "{closed}"
    );
}

#[test]
fn a_script_approval_shows_the_actual_command_and_keeps_inspection_separate() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let mut request = interpreter();
    request.command_review = Some(CommandReview::Script(
        newt_policy::permissions::ScriptReview {
            browse_dir: None,
            path: "check.sh".into(),
            cwd: "project".into(),
            command: "bash check.sh '**literal**' 2>&1".into(),
            source: Ok("printf 'testing'".into()),
        },
    ));
    let mut input = ModalInput::new(&request);
    let initial = input.selection();
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    let rows = render(&mut input, &mut window, 102, 36);
    let text = rows.join("\n");
    assert!(text.contains("bash check.sh '**literal**' 2>&1"), "{text}");
    assert!(
        text.contains("F2") && text.contains("F4 review script"),
        "{text}"
    );
    assert_eq!(input.window_event(key(KeyCode::F(2)), &mut window), None);
    let closed = render(&mut input, &mut window, 102, 36).join("\n");
    assert!(
        !closed.contains("**literal**") && closed.contains("interpreter"),
        "{closed}"
    );
    assert_eq!(input.window_event(key(KeyCode::F(4)), &mut window), None);
    assert!(input.inspection.is_some());
    assert_eq!(input.selection(), initial);
}

/// A four-way interpreter prompt in a 102 by 57 pane used six body
/// rows and repeated the clipped footer choices inside the scroller.
#[test]
fn an_interpreter_request_has_one_button_group_and_room_for_the_warning() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let request = permission_interaction(
        &PermissionRequest {
            tool: "run_command".into(),
            kind: DenialKind::Exec,
            target: "/usr/bin/awk".into(),
            reason: "denied: exec of \"/usr/bin/awk\" is not within the granted authority".into(),
            harness_bound: false,
        },
        &crate::danger::DangerTable::builtin(),
        PromptChoice::AllowOnce,
    );
    let mut input = ModalInput::new(&request);
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    let height = requested_rows(&request, (102, 57));
    let rows = render(&mut input, &mut window, 102, height);
    let text = rows.join("\n");
    assert_eq!(input.button_rows, 4);
    let first = usize::from(window.area().bottom() - 1 - input.button_rows);
    for (i, label) in input.labels().iter().enumerate() {
        assert!(rows[first + i].contains(label), "{text}");
        assert_eq!(text.matches(label).count(), 1, "{text}");
    }
    assert!(
        text.contains("interpreter") && text.contains("one invocation"),
        "{text}"
    );
    assert!(window.area().height >= 14, "{text}");
    assert!(!text.contains('▓'), "the whole warning fits\n{text}");
    input.window_event(key(KeyCode::PageDown), &mut window);
    assert_eq!(input.scroll, 0);
    // A short viewport should advertise the remaining action and zoom
    // without ending the hint mid-word or repeating a single page index.
    input.resizable = true;
    let short = render(&mut input, &mut window, 50, 9).join("\n");
    assert!(
        short.contains("1–3 of 4") && short.contains("Ctrl-Z zoom"),
        "{short}"
    );
    for _ in 0..3 {
        assert_eq!(input.window_event(key(KeyCode::Down), &mut window), None);
    }
    let last = render(&mut input, &mut window, 50, 9).join("\n");
    assert!(last.contains(" 4 of 4 ") && last.contains("[P]"), "{last}");
    assert!(!last.contains("[a]"));
    assert_eq!(
        input.window_event(key(KeyCode::Esc), &mut window),
        Some(PromptLine::Back)
    );
}

/// #3375: moving through the roots must neither hide the offered scopes
/// nor switch a pending decision to session authority.
#[test]
fn the_build_request_pins_the_offered_scopes_while_its_roots_scroll() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let request = permission(DenialKind::Build, "workspace");
    let mut input = ModalInput::new(&request);
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    let rows = render(&mut input, &mut window, 80, 40);
    let buttons = usize::from(window.area().bottom() - 2);
    assert_eq!(input.button_rows, 5);
    let pinned = buttons + 1 - usize::from(input.button_rows)..=buttons;
    for (line, label) in rows[pinned.clone()].iter().zip(input.labels()) {
        assert!(line.contains(&label), "{line}");
    }
    let initial = input.selection();
    assert_eq!(
        input.options.as_ref().unwrap()[initial.unwrap()]
            .id
            .as_str(),
        PromptChoice::Deny.as_str()
    );
    assert!(rows[buttons - 2].contains("> [d]eny (default)"));
    let corner = window.area();
    for event in [
        key(KeyCode::PageDown),
        pointer(MouseEventKind::ScrollDown, corner.x + 2, corner.y + 2),
        key(KeyCode::PageUp),
    ] {
        assert_eq!(input.window_event(event, &mut window), None);
        let after = render(&mut input, &mut window, 80, 40);
        assert_eq!(rows[pinned.clone()], after[pinned.clone()]);
        assert_eq!(input.selection(), initial);
    }
    assert!(input.scroll > 0);
    assert_eq!(
        input.window_event(key(KeyCode::Enter), &mut window),
        Some(PromptLine::Line(PromptChoice::Deny.as_str().into()))
    );
}

/// A clipped label must not silently authorize a permanent allow. Give
/// the operator the complete scope before the second gesture.
#[test]
fn clicking_a_clipped_permanent_choice_only_previews_its_scope() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let request = permission(DenialKind::Exec, "/usr/bin/date");
    let mut input = ModalInput::new(&request);
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    let lines = render(&mut input, &mut window, 38, 19);
    let y = u16::try_from(lines.iter().position(|r| r.contains("[A]")).unwrap()).unwrap();
    let line = &lines[usize::from(y)];
    assert!(line.contains('…'));
    let x = u16::try_from(newt_core::tty::str_width(line.split_once("[A]").unwrap().0)).unwrap();
    for kind in [MouseEventKind::Down(Left), MouseEventKind::Up(Left)] {
        assert_eq!(input.window_event(pointer(kind, x, y), &mut window), None);
    }
    let preview = render(&mut input, &mut window, 38, 19);
    assert!(preview.iter().any(|row| row.contains("Allow permanently")));
    assert_eq!(input.window_event(key(KeyCode::F(4)), &mut window), None);
    assert!(input.inspection.is_some());
    assert_eq!(input.window_event(key(KeyCode::Esc), &mut window), None);
    let wide = render(&mut input, &mut window, 102, 19).join("\n");
    assert!(
        wide.contains("> [A]llow permanently (signs a durable grant)"),
        "{wide}"
    );
    assert_eq!(
        input.window_event(key(KeyCode::Esc), &mut window),
        Some(PromptLine::Back)
    );
}

#[test]
fn typed_permission_ids_and_dismissal_are_unchanged_by_a_fold_or_resize() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let request = permission(DenialKind::Build, "workspace");
    let ControlKind::Choice { options } = &request.definition.controls[0].kind else {
        unreachable!()
    };
    for choice in options {
        let mut input = ModalInput::new(&request);
        let mut layouts = Layouts::for_input(&input);
        let windows = layouts.open();
        let mut window = windows.active(&input);
        let plain = newt_interaction::binding::resolve_typed(options, &choice.key).unwrap();
        render(&mut input, &mut window, 102, 16);
        for code in [
            KeyCode::Char(choice.key.chars().next().unwrap()),
            KeyCode::F(6),
            KeyCode::Enter,
        ] {
            assert_eq!(input.window_event(key(code), &mut window), None);
            render(&mut input, &mut window, 44, 9);
        }
        assert_eq!(
            input.window_event(key(KeyCode::Enter), &mut window),
            Some(PromptLine::Line(plain.as_str().into()))
        );
    }
}

/// Reading the next page of cropped choices must not accept one. Resizing
/// the same dialog back to a single row preserves the operator's selection.
#[test]
fn a_page_arrow_reveals_another_group_and_preserves_the_pending_request() {
    let _defaults = crate::modal::window::default_choice_fixture();
    let request = permission(DenialKind::Exec, "/usr/bin/date");
    let mut input = ModalInput::new(&request);
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    render(&mut input, &mut window, 44, 10);
    assert_eq!(
        input.window_event(key(KeyCode::Char('a')), &mut window),
        None
    );
    let first = render(&mut input, &mut window, 44, 10);
    let y = window.area().bottom() - 1;
    let bottom = &first[usize::from(y)];
    assert!(bottom.contains("of 6"), "{bottom}");
    let x = u16::try_from(newt_core::tty::str_width(bottom.split_once('▶').unwrap().0)).unwrap();
    let first_hidden = usize::from(input.button_rows);
    for kind in [MouseEventKind::Down(Left), MouseEventKind::Up(Left)] {
        assert_eq!(input.window_event(pointer(kind, x, y), &mut window), None);
        render(&mut input, &mut window, 44, 10);
    }
    assert_eq!(input.selection(), Some(first_hidden));
    let wider = render(&mut input, &mut window, 360, 15);
    assert_eq!(input.button_rows, 1);
    assert_eq!(input.selection(), Some(first_hidden));
    let last = &wider[usize::from(window.area().bottom() - 2)];
    for label in input.labels() {
        assert!(last.contains(&label), "{last}");
    }
    assert!(!wider[usize::from(window.area().bottom() - 1)].contains('▶'));
    assert_eq!(
        input.window_event(key(KeyCode::Esc), &mut window),
        Some(PromptLine::Back)
    );
}
