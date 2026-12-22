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

/// #3375: moving through the roots must neither hide the offered scopes
/// nor switch a pending decision to session authority.
#[test]
fn the_build_request_pins_the_offered_scopes_while_its_roots_scroll() {
    let request = permission(DenialKind::Build, "workspace");
    let mut input = ModalInput::new(&request);
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    let rows = render(&mut input, &mut window, 80, 40);
    let buttons = usize::from(window.area().bottom() - 2);
    for key in ["[a]", "[s]", "[d]", "[D]", "[P]"] {
        assert!(rows[buttons].contains(key), "{}", rows[buttons]);
    }
    let initial = input.selection();
    assert_eq!(
        input.options.as_ref().unwrap()[initial.unwrap()]
            .id
            .as_str(),
        PromptChoice::Deny.as_str()
    );
    assert!(
        rows[buttons - 1].contains("deny (default)"),
        "{}",
        rows[buttons - 1]
    );
    let corner = window.area();
    for event in [
        key(KeyCode::PageDown),
        pointer(MouseEventKind::ScrollDown, corner.x + 2, corner.y + 2),
        key(KeyCode::PageUp),
    ] {
        assert_eq!(input.window_event(event, &mut window), None);
        let after = render(&mut input, &mut window, 80, 40);
        assert_eq!(rows[buttons], after[buttons]);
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
    let request = permission(DenialKind::Exec, "/usr/bin/date");
    let mut input = ModalInput::new(&request);
    let mut layouts = Layouts::for_input(&input);
    let windows = layouts.open();
    let mut window = windows.active(&input);
    let lines = render(&mut input, &mut window, 102, 19);
    let y = window.area().bottom() - 2;
    let line = &lines[usize::from(y)];
    let x = u16::try_from(newt_core::tty::str_width(line.split_once("[A]").unwrap().0)).unwrap();
    for kind in [MouseEventKind::Down(Left), MouseEventKind::Up(Left)] {
        assert_eq!(input.window_event(pointer(kind, x, y), &mut window), None);
    }
    let preview = render(&mut input, &mut window, 102, 19);
    assert!(preview[usize::from(y - 1)].contains("Allow permanently (signs a durable grant)"));
    assert_eq!(
        input.window_event(key(KeyCode::Esc), &mut window),
        Some(PromptLine::Back)
    );
}

#[test]
fn typed_permission_ids_and_dismissal_are_unchanged_by_a_fold_or_resize() {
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
