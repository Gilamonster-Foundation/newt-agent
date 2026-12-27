use super::*;
use crossterm::event::{KeyModifiers, MouseButton::Left, MouseEventKind::*};

fn event(kind: MouseEventKind, x: u16, y: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }
}

fn setup() -> Layout {
    Layout::choices(true, &["Allow once".into(), "Deny".into()])
}

/// #2573. A resize can arrive twice at the same dimensions. The first fit
/// filled 50 columns, then the next silently shrank the panel to 47.
#[test]
fn repeated_panel_fits_keep_compact_width_and_granted_height() {
    let mut layout = Layout::panel();
    let mut window = layout.open();
    for (cols, rows, width) in [(80, 24, 75), (50, 24, 50), (56, 24, 52), (80, 7, 80)] {
        let viewport = Rect::new(0, 0, cols, rows);
        let height = rows.min(8);
        for _ in 0..2 {
            window.fit_panel(viewport, height, false);
            let area = window.project(viewport, None, |_| 0).area;
            assert_eq!(area.width, width);
            assert_eq!(area.height, height);
            assert_eq!(area.x, (cols - width) / 2);
            assert_eq!(area.y, (rows - height) / 2);
        }
    }
}

/// A compact panel can still be resized and moved by its grip and title.
/// After the grip drag the driver stops auto-fitting on ordinary redraws.
#[test]
fn compact_panel_redraw_keeps_the_operators_size_and_position() {
    let mut layout = Layout::panel();
    let mut window = layout.open();
    let viewport = Rect::new(0, 0, 50, 24);
    window.fit_panel(viewport, 12, false);
    let grip = window.project(viewport, None, |_| 0).grip.unwrap();
    window.pointer(event(Down(Left), grip.x, grip.y));
    // The centered grip moves both edges until the first title drag.
    window.pointer(event(Drag(Left), grip.x - 4, grip.y - 1));
    window.pointer(event(Up(Left), grip.x - 4, grip.y - 1));
    let sized = window.project(viewport, None, |_| 0).area;
    assert_eq!((sized.width, sized.height), (42, 10));
    window.pointer(event(Down(Left), sized.x + 3, sized.y));
    window.pointer(event(Drag(Left), sized.x + 5, sized.y + 2));
    window.pointer(event(Up(Left), sized.x + 5, sized.y + 2));
    let moved = window.project(viewport, None, |_| 0).area;
    assert_eq!((moved.x, moved.y), (sized.x + 2, sized.y + 2));
    assert_eq!((moved.width, moved.height), (42, 10));
    assert_eq!(window.project(viewport, None, |_| 0).area, moved);
}

#[test]
fn title_drag_stays_inside_the_live_occurrence_and_reclamps_on_resize() {
    let _guard = default_choice_fixture();
    let mut runtime = setup();
    let mut window = runtime.open();
    let area = Rect::new(2, 15, 100, 23);
    let opening = window.project(area, Some(1), |_| 80).clone();
    assert_eq!(rect(opening.bounds), Rect::new(2, 16, 100, 22));
    assert!(opening.area.x > area.x && opening.area.y > area.y + 1);
    let (x, y) = (opening.area.x + 3, opening.area.y);
    window.pointer(event(Down(Left), x, y));
    window.pointer(event(Drag(Left), 0, 0));
    window.pointer(event(Up(Left), 0, 0));
    let moved = window.project(area, Some(1), |_| 80);
    assert_eq!((moved.area.x, moved.area.y), (2, 16));
    let grip = moved.grip.unwrap();
    window.pointer(event(Down(Left), grip.x, grip.y));
    window.pointer(event(Drag(Left), grip.x - 18, grip.y - 3));
    window.pointer(event(Up(Left), grip.x - 18, grip.y - 3));
    let resized = window.project(area, Some(1), |_| 80);
    assert_eq!(resized.area.width, opening.area.width - 18);
    assert_eq!(resized.area.height, opening.area.height - 3);
    for (width, height) in [(22, 7), (2, 2), (0, 0), (50, 12)] {
        let parent = Rect::new(3, 20, width, height);
        let view = window.project(parent, Some(1), |_| 80);
        if !rect(view.area).is_empty() {
            assert_eq!(rect(view.area).intersection(parent), rect(view.area));
            assert!(view.area.y > parent.y);
        }
    }
}

/// #3810. The old panel drag treated the entire viewport row as the
/// title. Only NewtUI's title hit can resize the host's inline loan.
#[test]
fn the_projected_title_owns_an_inline_resize_until_release() {
    let _guard = default_choice_fixture();
    let mut layout = Layout::choices(false, &["Yes".into(), "No".into()]);
    let mut window = layout.open();
    let area = Rect::new(0, 13, 100, 18);
    let opening = window.project(area, Some(1), |_| 80).clone();
    assert_eq!(opening.area.height, area.height);
    let close = opening.close.unwrap();
    for (x, y) in [(0, 13), (close.x, close.y), (10, 20)] {
        window.pointer(event(Down(Left), x, y));
        let drag = event(Drag(Left), x, 5);
        assert_eq!(window.edge_size(drag, area), None);
        window.pointer(drag);
        assert_ne!(window.pointer(event(Up(Left), x, 5)), Pointer::Close);
    }

    let mut size = ModalSize::new(area.height);
    let mut loan = area;
    window.pointer(event(Down(Left), 10, 13));
    for (y, height) in [(5, 26), (25, 6)] {
        let resize = window.edge_size(event(Drag(Left), 10, y), loan).unwrap();
        assert_eq!(resize, SizeKey::To(height));
        assert_eq!(
            window.size_request(&mut size, resize, loan.height),
            Some(height)
        );
        loan = Rect::new(0, y, 100, height);
        window.project(loan, Some(1), |_| 80);
    }
    window.pointer(event(Up(Left), 10, 25));
    assert_eq!(window.edge_size(event(Drag(Left), 10, 2), loan), None);
    assert_eq!(window.dialog.selected(), Some(1));
}

/// A grip resize used to cap the dialog even when Ctrl-Z enlarged the
/// host viewport. Zoom must restore the grip size and the selected choice.
#[test]
fn zoom_after_a_grip_resize_uses_the_loan_and_restores_the_window() {
    let _guard = default_choice_fixture();
    let mut runtime = setup();
    let mut window = runtime.open();
    let area = Rect::new(0, 38, 102, 19);
    let full = Rect::new(0, 0, 102, 57);
    let grip = window.project(area, Some(1), |_| 80).grip.unwrap();
    window.pointer(event(Down(Left), grip.x, grip.y));
    window.pointer(event(Drag(Left), grip.x - 22, grip.y - 5));
    window.pointer(event(Up(Left), grip.x - 22, grip.y - 5));
    let small = window.project(area, Some(1), |_| 80).area;
    let mut size = ModalSize::new(area.height);
    window.size_request(&mut size, SizeKey::Zoom, area.height);
    let zoom = window.project(full, None, |_| 80);
    assert_eq!(zoom.area, zoom.bounds);
    assert_eq!(window.dialog.selected(), Some(1));
    window.size_request(&mut size, SizeKey::Zoom, full.height);
    assert_eq!(window.project(area, None, |_| 80).area, small);
    window.size_request(&mut size, SizeKey::Grow, area.height);
    let grown = window.project(Rect::new(0, 37, 102, 20), None, |_| 80);
    assert_eq!(grown.area.height, small.height + 1);
    assert_eq!(grown.area.width, small.width);
}

/// F6 leaves a hosted request one row. Fitting the dialog into that row
/// replaced the size the operator had given it.
#[test]
fn a_fold_to_one_row_keeps_the_operators_size() {
    let _guard = default_choice_fixture();
    let mut runtime = setup();
    let mut window = runtime.open();
    let area = Rect::new(0, 38, 102, 19);
    let grip = window.project(area, Some(1), |_| 80).grip.unwrap();
    window.pointer(event(Down(Left), grip.x, grip.y));
    window.pointer(event(Drag(Left), grip.x - 22, grip.y - 5));
    window.pointer(event(Up(Left), grip.x - 22, grip.y - 5));
    let sized = window.project(area, Some(1), |_| 80).area;
    let f6 = KeyEvent::new(KeyCode::F(6), KeyModifiers::NONE);
    assert!(window.disclosure(f6) && window.folded());
    window.project(Rect::new(0, 56, 102, 1), Some(1), |_| 80);
    assert!(window.disclosure(f6) && !window.folded());
    assert_eq!(window.project(area, None, |_| 80).area, sized);
}

/// Underlining a whole response cell painted a horizontal rule across
/// every inactive choice in a column, including the empty trailing cells.
#[test]
fn choices_have_no_underlined_rows_in_either_layout() {
    let _guard = default_choice_fixture();
    use newt_core::{
        interaction_view::{RowKind, ViewRow},
        markup::spans::{Emphasis, Span},
    };
    use ratatui::{backend::TestBackend, style::Modifier, Terminal};
    let rows = [
        ViewRow {
            kind: RowKind::Option { index: 1 },
            spans: vec![Span::styled("[d]", Emphasis::Strong), Span::plain("eny")],
        },
        ViewRow {
            kind: RowKind::Option { index: 2 },
            spans: vec![
                Span::styled("[D]", Emphasis::Strong),
                Span::plain("eny for this session"),
            ],
        },
    ];
    let mut layout = Layout::choices(
        true,
        &[
            "[a]llow once (default)".into(),
            "[d]eny".into(),
            "[D]eny for this session".into(),
            "[P]ermanently deny".into(),
        ],
    );
    let mut window = layout.open();
    for width in [102, 160] {
        let mut terminal = Terminal::new(TestBackend::new(width, 20)).unwrap();
        let view = window
            .project(Rect::new(0, 0, width, 20), Some(0), |_| 2)
            .clone();
        assert_eq!(view.buttons.len(), 4);
        assert_eq!(view.response_rows(), if width == 102 { 4 } else { 1 });
        terminal
            .draw(|frame| window.paint_choices(frame, Some(0), &rows))
            .unwrap();
        let buffer = terminal.backend().buffer();
        for button in &view.buttons {
            let area = rect(button.area);
            let mut bold = String::new();
            for x in area.x..area.right() {
                let cell = &buffer[(x, area.y)];
                if cell.modifier.contains(Modifier::BOLD) {
                    bold.push_str(cell.symbol());
                }
                assert_eq!(
                    cell.modifier.contains(Modifier::REVERSED),
                    button.index == 0
                );
                assert!(
                    !cell.modifier.contains(Modifier::UNDERLINED),
                    "response {} underlined at {x} in a {width}-column pane",
                    button.index
                );
            }
            match button.index {
                0 => assert_eq!(bold.trim(), "> [a]llow once (default)"),
                1 => assert_eq!(bold, "[d]"),
                2 => assert_eq!(bold, "[D]"),
                _ => assert!(bold.is_empty(), "brackets alone do not make a shortcut"),
            }
        }
    }
}

/// A compact button cannot submit a request when the pointer is in
/// the empty space beside it. Reopening a dialog picks up the new layout.
#[test]
fn compact_choices_ignore_padding_and_follow_session_layout_changes() {
    let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
    let area = Rect::new(0, 0, 96, 19);
    let mut layout = setup();
    for (mode, rows) in [("column", 2), ("row", 1), ("auto", 1)] {
        newt_core::process_env::set_var("NEWT_DIALOG_LAYOUT", mode);
        newt_core::process_env::set_var("NEWT_DIALOG_STYLE", "buttons");
        let mut window = layout.open();
        let view = window.project(area, Some(1), |_| 1).clone();
        let target = rect(view.buttons[0].area);
        let x = target.right() - 1;
        window.pointer(event(Down(Left), x, target.y));
        assert_eq!(
            window.pointer(event(Up(Left), x, target.y)),
            Pointer::Ignored
        );
        assert_eq!(view.response_rows(), rows);
        assert_eq!(window.dialog.selected(), Some(1));
        let inside = target.x + if rows == 1 { target.width / 2 } else { 3 };
        window.pointer(event(Down(Left), inside, target.y));
        assert_eq!(
            window.pointer(event(Up(Left), inside, target.y)),
            Pointer::Chosen(0)
        );
    }
}

/// The plain presentation keeps a visible pointer even in monochrome.
#[test]
fn plain_choices_keep_the_pointer_without_a_background() {
    use ratatui::{backend::TestBackend, style::Modifier, Terminal};
    let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
    newt_core::process_env::set_var("NEWT_DIALOG_LAYOUT", "column");
    newt_core::process_env::set_var("NEWT_DIALOG_STYLE", "plain");
    let mut layout = setup();
    let mut window = layout.open();
    let mut terminal = Terminal::new(TestBackend::new(80, 18)).unwrap();
    let view = window
        .project(Rect::new(0, 0, 80, 18), Some(1), |_| 2)
        .clone();
    terminal.draw(|frame| window.paint(frame, Some(1))).unwrap();
    let buffer = terminal.backend().buffer();
    for button in &view.buttons {
        let cell = &buffer[(button.area.x, button.area.y)];
        assert_eq!(cell.symbol(), if button.index == 1 { ">" } else { " " });
        assert!(!cell
            .modifier
            .intersects(Modifier::REVERSED | Modifier::UNDERLINED));
    }
}

#[test]
fn only_a_matched_release_can_choose_a_live_button() {
    let _guard = default_choice_fixture();
    let mut runtime = setup();
    let mut window = runtime.open();
    let area = Rect::new(0, 15, 90, 14);
    let view = window.project(area, Some(1), |_| 120);
    let first = view.buttons[0].area;
    let last = view.buttons[1].area;
    let press = event(Down(Left), first.x, first.y);
    let release = event(Up(Left), first.x, first.y);
    assert_eq!(window.pointer(release), Pointer::Ignored);
    assert_eq!(window.pointer(press), Pointer::Ignored);
    assert_eq!(
        window.pointer(event(Up(Left), last.x, last.y)),
        Pointer::Ignored
    );
    window.pointer(press);
    window.pointer(event(Drag(Left), first.x + 2, first.y));
    assert_eq!(window.pointer(release), Pointer::Ignored);
    window.pointer(press);
    assert!(window.toggle());
    let folded = window.project(area, Some(1), |_| 120);
    assert!(folded.buttons.is_empty());
    assert_eq!(window.pointer(release), Pointer::Ignored);
    assert!(window.toggle());
    window.project(area, Some(1), |_| 120);
    assert_eq!(window.pointer(press), Pointer::Ignored);
    assert_eq!(window.pointer(release), Pointer::Chosen(0));
    assert_eq!(window.pointer(release), Pointer::Ignored);
}

#[test]
fn a_clipped_button_needs_another_click_and_resizing_cancels_the_preview() {
    let _guard = default_choice_fixture();
    let mut runtime = Layout::choices(
        true,
        &[
            "Confirm for this entire session and future sessions".into(),
            "Back".into(),
        ],
    );
    let mut window = runtime.open();
    for width in [42, 40] {
        let view = window.project(Rect::new(0, 0, width, 10), Some(0), |_| 1);
        let b = view.buttons[0].area;
        assert_eq!(
            window.pointer(event(Down(Left), b.x, b.y)),
            Pointer::Ignored
        );
        assert_eq!(
            window.pointer(event(Up(Left), b.x, b.y)),
            Pointer::Preview(0)
        );
    }
    let view = window.project(Rect::new(0, 0, 40, 10), Some(0), |_| 1);
    let b = view.buttons[0].area;
    assert_eq!(
        window.pointer(event(Down(Left), b.x, b.y)),
        Pointer::Ignored
    );
    assert_eq!(
        window.pointer(event(Up(Left), b.x, b.y)),
        Pointer::Chosen(0)
    );
}

#[test]
fn the_scrollbar_and_close_control_cannot_answer() {
    let _guard = default_choice_fixture();
    let mut runtime = setup();
    let mut window = runtime.open();
    let view = window.project(Rect::new(0, 0, 82, 20), Some(1), |_| 140);
    let bar = view.scrollbars(0).next().unwrap();
    let gutter = rect(bar.area());
    let close = view.close.unwrap();
    let x = gutter.x;
    assert_eq!(
        window.pointer(event(Down(Left), x, gutter.bottom() - 1)),
        Pointer::Scroll { top: 1, left: 0 }
    );
    assert_eq!(
        window.pointer(event(Down(Left), x, bar.thumb())),
        Pointer::Scroll { top: 1, left: 0 }
    );
    let scrolled = window.pointer(event(Drag(Left), x, gutter.bottom() - 2));
    assert!(
        matches!(scrolled, Pointer::Scroll { top:n, left:0 } if n > 100),
        "{scrolled:?}"
    );
    window.pointer(event(Up(Left), x, gutter.bottom() - 2));
    assert_eq!(
        window.pointer(event(Down(Left), close.x, close.y)),
        Pointer::Ignored
    );
    assert_eq!(
        window.pointer(event(Up(Left), close.x, close.y)),
        Pointer::Close
    );
}

#[test]
fn reading_a_wide_line_has_a_bottom_bar_disjoint_from_the_legend() {
    let mut layout = Layout::viewer();
    let mut window = layout.open();
    let (mut top, mut left) = (7, 0);
    let (cols, lines) = (73_000, 89);
    let area = Rect::new(5, 2, 80, 15);
    let regions = window.reader(area, cols, lines, &mut top, &mut left);
    let view = window.dialog.view().unwrap();
    let bar = view
        .scrollbar(0, newtui::interface::scrollbar::Axis::Horizontal)
        .unwrap();
    let gutter = rect(bar.area());
    assert_eq!(regions.body.bottom(), gutter.y);
    assert_eq!(gutter.bottom(), regions.legend.y);
    let last = cols - usize::from(regions.body.width);
    let y = gutter.y;
    let _ = window.pointer(event(Down(Left), bar.thumb(), y));
    assert_eq!(
        window.pointer(event(Drag(Left), gutter.right(), y)),
        Pointer::Scroll { top: 7, left: last }
    );
    window.pointer(event(Up(Left), gutter.right(), y));
    let mut left = last;
    window.reader(area, cols, lines, &mut top, &mut left);
    assert_eq!(
        window.pointer(event(Down(Left), gutter.x, y)),
        Pointer::Scroll {
            top: 7,
            left: last - 1
        }
    );
    window.reader(area, 2, lines, &mut top, &mut left);
    assert_eq!(left, 0);
    assert!(window
        .dialog
        .view()
        .unwrap()
        .scrollbar(0, Axis::Horizontal)
        .is_none());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:27 EST | Date: 2026-12-27
