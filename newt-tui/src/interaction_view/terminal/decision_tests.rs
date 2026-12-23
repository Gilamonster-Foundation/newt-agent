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
