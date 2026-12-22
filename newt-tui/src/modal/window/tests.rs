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

#[test]
fn title_drag_stays_inside_the_live_occurrence_and_reclamps_on_resize() {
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

#[test]
fn only_a_matched_release_can_choose_a_live_button() {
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
    let mut runtime = Layout::choices(
        true,
        &["Confirm for this entire session".into(), "Back".into()],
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
