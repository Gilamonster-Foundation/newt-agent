use super::*;
use crate::{
    config_panel::{render_panel, RowView},
    modal::window::{Layout, Window},
    shell::{Body, Section, Shell},
};
use crossterm::event::{KeyModifiers, MouseEventKind};
use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};

fn paint(screen: &dyn Screen, dialog: &mut Window<'_>, area: Rect) -> (Targets, Buffer) {
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let mut targets = Targets::default();
    terminal
        .draw(|f| {
            dialog.project(area, None, |_| 0);
            screen.draw_in(Canvas {
                frame: f,
                area: dialog.area(),
                targets: &mut targets,
            });
            dialog.paint(f, None);
        })
        .unwrap();
    (targets, terminal.backend().buffer().clone())
}

fn dispatch(
    screen: &mut dyn Screen,
    mouse: &mut Mouse,
    dialog: &mut Window<'_>,
    targets: &Targets,
    events: &[(MouseEventKind, u16, u16)],
) -> Flow {
    for &(kind, column, row) in events {
        let event = MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        if let flow @ Flow::Close(_) = mouse.handle(screen, targets, event, dialog.pointer(event)) {
            return flow;
        }
    }
    Flow::Stay
}

#[test]
fn clicking_a_section_after_moving_the_window_opens_only_that_section() {
    let link = |name, accel| Section {
        name,
        accel,
        summary: String::new(),
        body: Body::Link,
    };
    let mut screen = Shell::new(vec![link("Session", 's'), link("Backends", 'b')]);
    let mut layout = Layout::panel();
    let mut dialog = layout.open();
    let mut mouse = Mouse::default();
    let area = Rect::new(3, 7, 96, 21);
    let (old, _) = paint(&screen, &mut dialog, area);
    let start = dialog.area();
    dispatch(
        &mut screen,
        &mut mouse,
        &mut dialog,
        &old,
        &[
            (Down(Left), start.x + 6, start.y),
            (Drag(Left), 0, 0),
            (Up(Left), 0, 0),
        ],
    );
    let (t, _) = paint(&screen, &mut dialog, area);
    assert_ne!(old.body, t.body);
    assert_eq!(dialog.area().x, area.x);
    let (x, y) = (t.body.x + 4, t.body.y + 1);
    for events in [
        [(Down(Left), 0, 0), (Up(Left), x, y)],
        [(Down(Left), x, y - 1), (Up(Left), x, y)],
    ] {
        assert_eq!(
            dispatch(&mut screen, &mut mouse, &mut dialog, &t, &events),
            Flow::Stay
        );
    }
    assert_eq!(screen.linked(), None);
    assert_eq!(
        dispatch(
            &mut screen,
            &mut mouse,
            &mut dialog,
            &t,
            &[(Down(Left), x, y), (Up(Left), x, y)]
        ),
        Flow::Close(false)
    );
    assert_eq!(screen.linked(), Some(1));
}

/// A fixed nine-model slice loses the ends of the scrollbar after a resize.
#[test]
fn a_model_list_exposes_every_row_to_the_thumb() {
    let models = (0..52)
        .map(|i| crate::config_panel::ModelChoice {
            name: format!("model-{i}"),
            tag: String::new(),
        })
        .collect();
    let mut screen = crate::models_panel::ModelsPanel::new(models, "model-0".into());
    let mut layout = Layout::panel();
    let mut dialog = layout.open();
    let mut mouse = Mouse::default();
    let area = Rect::new(0, 1, 90, 21);
    let (t, _) = paint(&screen, &mut dialog, area);
    assert_eq!(t.count, 52);
    let bar = t.bar.unwrap();
    let x = bar.area().x;
    dispatch(
        &mut screen,
        &mut mouse,
        &mut dialog,
        &t,
        &[
            (Down(Left), x, bar.thumb()),
            (Drag(Left), x, 29),
            (Up(Left), x, 29),
        ],
    );
    let (t, _) = paint(&screen, &mut dialog, area);
    assert_eq!(t.selected, Some(51));
    assert_eq!(t.top + usize::from(t.body.height), 52);
}

/// Group headings occupy cells but never consume a keyboard selection.
#[test]
fn a_click_across_mcp_sources_skips_headings_without_selecting_the_next_server() {
    use crate::mcp_panel::{McpPanel, ServerView};
    use newt_core::mcp::McpSource;
    let server = |name, source| ServerView {
        entry: toml::from_str(&format!(
            "name='{name}'\ntype='http'\nurl='https://example.test'"
        ))
        .unwrap(),
        source,
        status: None,
        auth: String::new(),
        tools: Vec::new(),
        muted: false,
        conflict: None,
    };
    let mut screen = McpPanel::new(
        vec![
            server("one", McpSource::Configuration),
            server("two", McpSource::Configuration),
            server("three", McpSource::UserMcpFile),
            server("four", McpSource::UserMcpFile),
        ],
        true,
    );
    let mut layout = Layout::panel();
    let mut dialog = layout.open();
    let mut mouse = Mouse::default();
    let area = Rect::new(0, 1, 90, 21);
    // Add, source heading, two servers, source heading, two servers.
    for (row, selected) in [(4, 2), (5, 5), (3, 3)] {
        let (t, _) = paint(&screen, &mut dialog, area);
        let (x, y) = (t.body.x + 4, t.body.y + row);
        assert_eq!(
            dispatch(
                &mut screen,
                &mut mouse,
                &mut dialog,
                &t,
                &[(Down(Left), x, y), (Up(Left), x, y)]
            ),
            Flow::Stay
        );
        let (t, _) = paint(&screen, &mut dialog, area);
        assert_eq!(t.selected, Some(selected));
        assert!(screen.take_action().is_none());
    }
}

#[derive(Default)]
struct Dials {
    at: usize,
    changes: i32,
}

#[test]
fn all_index_rows_belong_to_the_same_scroll_range() {
    let mut layout = Layout::panel();
    let mut dialog = layout.open();
    let mut mouse = Mouse::default();
    let mut screen = Shell::new(
        (0..25)
            .map(|_| Section {
                name: "Toolkit",
                accel: 't',
                summary: String::new(),
                body: Body::Link,
            })
            .collect(),
    );
    let area = Rect::new(1, 5, 86, 10);
    let (t, _) = paint(&screen, &mut dialog, area);
    assert_eq!(t.count, 25);
    let bar = t.bar.unwrap();
    let x = bar.area().x;
    dispatch(
        &mut screen,
        &mut mouse,
        &mut dialog,
        &t,
        &[
            (Down(Left), x, bar.thumb()),
            (Drag(Left), x, 29),
            (Up(Left), x, 29),
        ],
    );
    let (t, _) = paint(&screen, &mut dialog, area);
    assert_eq!(t.selected, Some(24));
    let y = t.body.bottom() - 1;
    assert_eq!(
        dispatch(
            &mut screen,
            &mut mouse,
            &mut dialog,
            &t,
            &[(Down(Left), x + 3, y), (Up(Left), x + 3, y)]
        ),
        Flow::Close(false)
    );
    assert_eq!(screen.linked(), Some(24));
}

impl Screen for Dials {
    fn draw_in(&self, canvas: Canvas<'_, '_>) {
        let rows = (0..36)
            .map(|i| RowView {
                label: "test",
                value: "漢字".into(),
                provenance: String::new(),
                editable: true,
                selected: self.at == i,
            })
            .collect::<Vec<_>>();
        render_panel(canvas, "Example", &rows, "Esc close".into(), 8, 8);
    }

    fn key(&mut self, key: Key) -> Flow {
        match key {
            Key::Up => self.at = self.at.saturating_sub(1),
            Key::Down => self.at = (self.at + 1).min(35),
            Key::Right => self.changes += 1,
            Key::Left => self.changes -= 1,
            Key::Esc => return Flow::Close(false),
            Key::Enter => panic!("a dial click must never apply the form"),
            _ => {}
        }
        Flow::Stay
    }
}

#[test]
fn dial_hits_follow_wide_values_and_a_drag_cannot_apply() {
    let mut layout = Layout::panel();
    let mut dialog = layout.open();
    let mut mouse = Mouse::default();
    let mut screen = Dials::default();
    let area = Rect::new(7, 11, 90, 17);
    let (t, buffer) = paint(&screen, &mut dialog, area);
    let (left, right) = t.arrows.unwrap();
    let y = t.body.y;
    assert_eq!(buffer[(left, y)].symbol(), "‹");
    assert_eq!(buffer[(right, y)].symbol(), "›");
    dispatch(
        &mut screen,
        &mut mouse,
        &mut dialog,
        &t,
        &[
            (Down(Left), right, y),
            (Drag(Left), right, y),
            (Up(Left), right, y),
            (Down(Left), left + 1, y),
            (Up(Left), left + 1, y),
        ],
    );
    assert_eq!(screen.changes, 0);
    dispatch(
        &mut screen,
        &mut mouse,
        &mut dialog,
        &t,
        &[(Down(Left), right, y), (Up(Left), right, y)],
    );
    assert_eq!(screen.changes, 1);
    let bar = t.bar.unwrap();
    let x = bar.area().x;
    dispatch(
        &mut screen,
        &mut mouse,
        &mut dialog,
        &t,
        &[
            (Down(Left), x, bar.thumb()),
            (Drag(Left), x, 29),
            (Up(Left), x, 29),
        ],
    );
    assert_eq!(screen.at, 35);
    let (t, buffer) = paint(&screen, &mut dialog, Rect::new(5, 9, 18, 7));
    assert_eq!(t.top + t.body.height as usize, 36);
    let close = (0..100).find(|&x| buffer[(x, 9)].symbol() == "×").unwrap();
    assert_eq!(
        dispatch(
            &mut screen,
            &mut mouse,
            &mut dialog,
            &t,
            &[(Down(Left), close, 9), (Up(Left), close, 9)]
        ),
        Flow::Close(false)
    );
    assert_eq!(screen.changes, 1);
}
