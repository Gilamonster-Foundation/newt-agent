//! The display and pointer must follow the bound slots, including when
//! the inline block is much shorter than the terminal.
use super::*;
use newt_core::StepLedger;
use newtui::interface::documents::Format;
use ratatui::{backend::TestBackend, Terminal};
use std::sync::Arc;

const PLAN_FIRST: &str = r#"
version: 1
root:
  id: session
  kind: frame
  children:
    - { id: history, kind: accordion, slot: above_input, source: events, window_percent: 60 }
    - { id: plan, kind: accordion, slot: body, source: steps, hide_when_empty: true }
    - { id: prompt, kind: input, slot: footer, source: draft, enabled: ready, max_rows: 4 }
"#;

fn plan_first() -> Session {
    let mut session = Session::new(false);
    let json = include_str!("../../../assets/plan-first.json");
    session.ui = Runtime::new(layout::parse(json, Format::Json).unwrap(), PROMPT);
    let ledger = Arc::new(newt_core::SessionStepLedger::default());
    ledger.set_plan(&["Build".into(), "Verify".into()]);
    session.signal(Signal::Plan(plan::reader(ledger)));
    session.capture(&[b"loading".to_vec()]);
    session.transition(Phase::Ready);
    session
}

/// The old painter put history first even when the layout placed it directly
/// above the draft. Check the rendered cells as well as the editor rectangle.
#[test]
fn render_follows_slots_instead_of_declaration_order() {
    let mut s = plan_first();
    let height = s.measure(80, 24, 8);
    let mut term = Terminal::new(TestBackend::new(80, height)).unwrap();
    term.draw(|frame| {
        let input = s.paint(frame, "model", false).unwrap();
        assert_eq!((input.height, input.bottom()), (4, height));
    })
    .unwrap();
    let rows: Vec<String> = term
        .backend()
        .buffer()
        .content()
        .chunks(80)
        .map(|row| row.iter().map(|c| c.symbol()).collect())
        .collect();
    assert!(rows[0].starts_with("▼ Plan 0/2"), "{rows:?}");
    assert!(rows[usize::from(height - 5)].starts_with("▶ Initialization · Session ready"));
}

/// The old pointer dispatched to history when a plan occupied the first row.
#[cfg(feature = "live-spill")]
#[test]
fn click_follows_plan_slot_in_an_offset_viewport() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let mut s = plan_first();
    let height = s.measure(80, 24, 8);
    let area = ratatui::layout::Rect::new(5, 24 - height, 80, height);
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        assert!(s.pointer(
            MouseEvent {
                kind,
                column: area.right() - 1,
                row: area.y,
                modifiers: KeyModifiers::NONE
            },
            area
        ));
    }
    assert_eq!(s.ui.focused(), Some(PLAN));
}

/// A layout that binds in a general-purpose NewtUI host may have an
/// always-enabled or hidden editor. Neither is a valid Newt session.
#[test]
fn reject_unsafe_session_shapes_before_they_reach_the_presenter() {
    for (from, to) in [
        ("enabled: ready, ", ""),
        ("enabled: ready", "enabled: ready, visible: ready"),
        ("id: session", "id: other"),
        ("id: history", "id: history, visible: ready"),
        ("source: events", "source: steps"),
        ("source: steps", "source: events"),
        ("id: plan", "id: plan, id: second"),
        ("slot: above_input", "slot: footer"),
        ("max_rows: 4", "max_rows: 0"),
        ("max_rows: 4", "command: submit"),
        ("source: draft", "source: other"),
        ("version: 1", "version: 2"),
    ] {
        let text = PLAN_FIRST.replace(from, to);
        assert_ne!(text, PLAN_FIRST);
        assert!(
            layout::parse(&text, Format::Yaml).is_err(),
            "accepted {to:?}"
        );
    }
}

/// A config signal arriving after the first frame must not reset an
/// explicitly selected layout or enable submission during startup.
#[test]
fn explicit_file_supplies_layout_while_the_host_owns_readiness_and_color() {
    let mut s = Session::new(true);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("screen.yml");
    std::fs::write(&path, PLAN_FIRST).unwrap();
    s.load_layout(&path).unwrap();
    s.signal(Signal::Configure {
        sticky: true,
        header: Default::default(),
        percent: 21,
        preview: 9,
        color: ColorMode::Mono,
    });
    s.measure(60, 18, 8);
    assert!(s.ui.region("banner").is_none());
    assert_eq!(s.region_height(PROMPT), 4);
    assert!(!s.ui.region(PROMPT).unwrap().enabled);
    assert!(s.intercept(&Event::Paste("future".into())));
    assert_eq!(s.color, ColorMode::Mono);
    assert!(s.transition(Phase::Ready));
    s.measure(60, 18, 8);
    assert!(s.ui.region(PROMPT).unwrap().enabled);
}

/// A bad edit must never change the active bindings or a reader's open folds.
#[test]
fn reload_keeps_the_live_session_and_rejects_incomplete_edits() {
    let mut s = plan_first();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("screen.yaml");
    std::fs::write(&path, PLAN_FIRST).unwrap();
    s.load_layout(&path).unwrap();
    s.measure(80, 24, 7);
    assert!(s.ui.enter(HISTORY));
    s.inspect(Key::Right);
    let previous = s.ui.snapshot();
    std::fs::write(&path, "version: 1\nroot: {").unwrap();
    let err = s.reload_layout().unwrap_err();
    assert!(err.to_string().contains("line"), "{err}");
    assert_eq!(s.ui.snapshot(), previous);
    std::fs::write(&path, PLAN_FIRST.replace("max_rows: 4", "max_rows: 6")).unwrap();
    s.reload_layout().unwrap();
    s.measure(80, 24, 7);
    assert_eq!(s.ui.focused(), Some(HISTORY));
    assert!(s.ui.list(HISTORY).unwrap().reading(START).unwrap().expanded);
    assert_eq!(s.region_height(PROMPT), 6);
}

#[test]
fn layout_files_are_bounded_regular_documents_with_safe_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Session::new(false);
    for (name, text, reason) in [
        ("unknown.toml", PLAN_FIRST.to_owned(), ".json"),
        ("big.yaml", " ".repeat(65_537), "64 KiB"),
        (
            "bad.json",
            r#"{"private_content": false}"#.to_owned(),
            "layout",
        ),
        (
            "bad.yml",
            PLAN_FIRST.replace("source: events", "source: private_content"),
            "source",
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        let error = s.load_layout(&path).unwrap_err().to_string();
        assert!(
            error.contains(reason) && !error.contains("private_content"),
            "{error}"
        );
    }
    let path = dir.path().join("directory.yaml");
    std::fs::create_dir(&path).unwrap();
    assert!(s
        .load_layout(&path)
        .unwrap_err()
        .to_string()
        .contains("regular"));
    assert!(s.layout_path.is_none());
}

/// A header cannot inject terminal commands via its label.
#[test]
fn reject_banner_controls() {
    let yaml = include_str!("../../../assets/session.yaml");
    let text = yaml.replace("label: Newt", r#"label: "Newt\u001b[2J""#);
    assert!(layout::parse(&text, Format::Yaml).is_err());
}

/// Flattening the braille cells to one orange lost the original shadows,
/// highlights and background. Check the same RGB samples as the inline logo.
#[test]
fn the_live_logo_keeps_the_inline_artwork_palette_and_text_styles() {
    use ratatui::style::{Color, Modifier};
    let mut s = Session::new(true);
    for phase in [Phase::Starting, Phase::Ready] {
        s.transition(phase);
        s.measure(100, 32, 3);
        let mut term = Terminal::new(TestBackend::new(100, 8)).unwrap();
        term.draw(|f| {
            f.render_widget(
                ratatui::widgets::Paragraph::new(s.banner_lines("local", false)),
                f.area(),
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        for (col, rgb) in [
            (0, (69, 40, 31)),
            (1, (211, 38, 9)),
            (2, (255, 62, 21)),
            (5, (194, 21, 2)),
        ] {
            let cell = &buf[(col, 1)];
            assert_eq!(cell.fg, Color::Rgb(rgb.0, rgb.1, rgb.2));
            assert_eq!(cell.bg, Color::Rgb(20, 20, 20));
            assert_eq!(cell.modifier, Modifier::empty());
        }
        assert_eq!(buf[(22, 3)].fg, Color::Reset);
        assert_eq!(buf[(22, 3)].modifier, Modifier::empty());
        for y in [4, 6] {
            assert_eq!(buf[(22, y)].fg, Color::Rgb(100, 100, 100));
            assert_eq!(buf[(22, y)].modifier, Modifier::empty());
        }
        assert_eq!(buf[(20, 1)].bg, Color::Reset, "logo background ended");
    }
    s.color = ColorMode::Mono;
    assert!(s
        .banner_lines("local", false)
        .iter()
        .flat_map(|line| &line.spans)
        .all(|span| span.style.fg.is_none() && span.style.bg.is_none()));
}

/// A preference or a live edit changes the same header. The first write
/// releases a scrolling banner and leaves the user's draft area intact.
#[test]
fn a_live_layout_can_pin_or_release_the_session_header() {
    let yaml = include_str!("../../../assets/session.yaml");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("session.yaml");
    let mut s = Session::new(false);
    s.configure(false, 40, 3);
    s.transition(Phase::Ready);
    s.measure(80, 24, 3);
    assert_eq!(s.top_rows(), 8);
    assert!(!s.pinned());
    s.finished_lines();
    assert_eq!(s.measure(80, 24, 3), 3);
    assert_eq!(s.top_rows(), 0);
    std::fs::write(&file, yaml).unwrap();
    s.load_layout(&file).unwrap();
    for (policy, height) in [("on_reach", 8), ("scroll", 0), ("on_reach", 8)] {
        std::fs::write(
            &file,
            yaml.replace("pin: scroll", &format!("pin: {policy}")),
        )
        .unwrap();
        s.reload_layout().unwrap();
        s.configure(policy == "scroll", 40, 3);
        assert_eq!(s.measure(80, 24, 3), 3);
        assert_eq!(s.top_rows(), height);
        assert_eq!(s.pinned(), height != 0);
        assert_eq!(s.ui.focused(), Some(PROMPT));
    }
}

/// #3805. Docked has no reserved banner rows to lend a modal, even after
/// the session grows enough to fit the largest framed layout.
#[cfg(feature = "live-spill")]
#[test]
fn a_docked_window_uses_the_body_without_repinning_the_header() {
    let mut session = Session::new(false);
    session.transition(Phase::Ready);
    session.finished_lines();
    session.window_opened();
    session.host(90);
    for rows in [24, 57, 12, 24] {
        let footer = session.measure(103, rows, 3);
        assert_eq!(
            (footer, session.top_rows(), session.pinned()),
            (3, 0, false)
        );
        assert_eq!(session.lent(rows - footer), rows - footer);
    }
    session.host(0);
    session.window_closed();
    assert_eq!(session.measure(103, 24, 3), 3);
    assert!(!session.pinned());
    assert!(!session.hosting());
}

/// A hosted window has the last rows of the body. One that does not fit
/// under the whole header folds it to its status line, still pinned, before
/// it is itself cut short: on 57 rows with a 3-row footer the body holds 46.
#[cfg(feature = "live-spill")]
#[test]
fn a_hosted_window_takes_the_headers_rows_before_it_is_cut_short() {
    let mut s = Session::framed(false);
    s.transition(Phase::Ready);
    s.finished_lines();
    for (asked, header, lent) in [(0, 8, 0), (46, 8, 46), (47, 1, 47), (90, 1, 53), (0, 8, 0)] {
        s.host(asked);
        let footer = s.measure(103, 57, 3);
        assert_eq!((footer, s.top_rows(), s.pinned()), (3, header, true));
        assert_eq!((s.lent(57 - footer), s.hosting()), (lent, asked > 0));
        let lines = s.banner_lines("local", true);
        assert!(lines.iter().any(|l| l.to_string().contains("working")));
    }
}

/// A window that opens over the history view has the frame around it as at
/// the prompt. The view comes back row for row when the window closes.
#[cfg(feature = "live-spill")]
#[test]
fn a_window_sets_the_history_view_aside_and_brings_it_back() {
    let mut s = Session::framed(false);
    let archive = crate::completed_spill::CompletedSpillArchive::with_limits(64, 32768, 8192);
    let archive = Arc::new(archive);
    let history = archive.enable_history();
    s.set_history(history.clone());
    s.transition(Phase::Ready);
    let request = newt_core::interaction_form::confirm("request", "", "", "");
    for _ in 0..40 {
        history.decision(&request, &newt_policy::HumanQuestionOutcome::Cancelled);
    }
    s.finished_lines();
    s.measure(80, 24, 3);
    for (key, times) in [(KeyCode::F(6), 1), (KeyCode::Up, 30), (KeyCode::Down, 15)] {
        for _ in 0..times {
            assert!(s.intercept(&Event::Key(key.into())));
            assert_eq!((s.measure(80, 24, 3), s.top_rows()), (24, 0));
        }
    }
    let view = |s: &Session| {
        let list = s.ui.list(HISTORY).unwrap();
        (list.top(), format!("{:?}", list.layout()))
    };
    let before = view(&s);
    s.window_opened();
    // Under the transcript, then inside the frame.
    for rows in [0, 12] {
        s.host(rows);
        assert_eq!((s.measure(80, 24, 3), s.top_rows()), (3, 8));
        assert_eq!(s.lent(21), rows);
    }
    s.host(0);
    s.window_closed();
    assert_eq!((s.measure(80, 24, 3), s.top_rows()), (24, 0));
    assert_eq!(view(&s), before);

    // The terminal may lose or regain the size for a frame meanwhile.
    for [open, close] in [[24, 7], [7, 24]] {
        s.measure(80, open, 3);
        s.window_opened();
        s.measure(80, close, 3);
        s.window_closed();
        for rows in [7, 24] {
            s.measure(80, rows, 3);
            assert_eq!(s.pinned(), rows == 24, "{open} then {close} rows");
        }
    }
}

/// A manual maximum may step down under pressure, then recover.
#[test]
fn framed_header_size_limits_and_restores_the_live_view() {
    use newt_core::config::HeaderSize::{Compact, Full, OneLine};
    let mut s = Session::new(false);
    s.transition(Phase::Ready);
    s.finished_lines();
    for (header, desired) in [(Full, 8), (Compact, 3), (OneLine, 1), (Full, 8)] {
        s.signal(Signal::Configure {
            sticky: true,
            header,
            percent: 40,
            preview: 3,
            color: ColorMode::Mono,
        });
        for (cols, rows, expected) in [
            (103, 57, desired),
            (42, 16, desired.min(3)),
            (22, 9, 1),
            (15, 6, 0),
            (103, 57, desired),
        ] {
            s.measure(cols, rows, 3);
            assert_eq!(s.top_rows(), expected, "{header:?} at {cols}x{rows}");
            let lines = s.banner_lines("local", true);
            assert_eq!(lines.len(), usize::from(expected));
            if expected > 0 {
                assert!(lines
                    .iter()
                    .any(|line| line.to_string().contains("working")));
            }
        }
    }
}

/// gila's header said "Newt" and newt's version beside gila's own artwork.
#[test]
fn a_host_names_every_header_size_unless_the_layout_does() {
    use newt_core::config::HeaderSize::{Compact, Full, OneLine};
    let header = |s: &mut Session, header| {
        s.signal(Signal::Configure {
            sticky: true,
            header,
            percent: 40,
            preview: 3,
            color: ColorMode::Never,
        });
        s.measure(100, 32, 3);
        let lines = s.banner_lines("local", false);
        let rows: Vec<_> = lines.iter().map(|line| line.to_string()).collect();
        rows.join("\n")
    };
    let mut s = Session::new(false);
    s.brand.name = Some("host".into());
    s.brand.version = "1.2.3 (abc)".into();
    s.transition(Phase::Ready);
    s.finished_lines();
    for size in [Full, Compact, OneLine] {
        let shown = header(&mut s, size);
        assert!(shown.contains("host  ready  local"), "{shown}");
        assert!(!shown.contains("Newt"), "{shown}");
        assert_eq!(shown.contains("v1.2.3 (abc)"), size != OneLine, "{shown}");
    }

    let yaml = include_str!("../../../assets/session.yaml");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.yaml");
    let mine = yaml.replace("label: Newt", "label: Mine");
    std::fs::write(&path, mine.replace("pin: scroll", "pin: on_reach")).unwrap();
    s.load_layout(&path).unwrap();
    let shown = header(&mut s, Full);
    assert!(shown.contains("Mine  ready  local"), "{shown}");
}

/// The three sizes used to order and style the same facts differently.
/// Each now opens with the lizard and one identity line, and closes with
/// the shortcuts. A click on the artwork or a hint resolves to that part.
#[test]
fn every_header_size_shares_its_artwork_identity_and_shortcuts() {
    use banner::HeaderTarget::{Logo, Shortcut};
    use newt_core::config::HeaderSize::{Compact, Full, OneLine};
    let configure = |s: &mut Session, header, color| {
        s.signal(Signal::Configure {
            sticky: true,
            header,
            percent: 40,
            preview: 3,
            color,
        });
        s.measure(100, 32, 3);
    };
    let mut s = Session::new(false);
    s.transition(Phase::Ready);
    s.finished_lines();
    for (header, height, left, version) in
        [(Full, 8, 22, 4), (Compact, 3, 12, 1), (OneLine, 1, 12, 0)]
    {
        configure(&mut s, header, ColorMode::Always);
        let lines = s.banner_lines("local", false);
        let inked = |span: &ratatui::text::Span| {
            span.content.contains(['⣿', '⣶'])
                && matches!(span.style.fg, Some(ratatui::style::Color::Rgb(..)))
        };
        assert!(lines[usize::from(header == Full)].spans.iter().any(inked));
        println!(
            "{}",
            lines
                .iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        );
        let rows: Vec<_> = lines
            .iter()
            .map(|line| line.to_string().chars().skip(left).collect::<String>())
            .collect();
        assert_eq!(rows.len(), height, "{header:?}");
        assert_eq!(rows[usize::from(header == Full)], "Newt  ready  local");
        let (last, hints) = (height as u16 - 1, left as u16);
        assert_eq!(s.header_target(hints - 3, last.min(2)), Some(Logo));
        assert_eq!(s.header_target(hints - 2, 0), None, "the gutter");
        if height == 1 {
            assert_eq!(s.header_target(hints, 0), None);
            continue;
        }
        assert_eq!(rows[height - 1], "F6 history   F7 plan   Esc return");
        assert_eq!(rows[version], format!("v{}", crate::brand::VERSION));
        for (col, target) in [
            (hints, Some(Shortcut(KeyCode::F(6)))),
            (hints + 9, Some(Shortcut(KeyCode::F(6)))),
            (hints + 10, None),
            (hints + 13, Some(Shortcut(KeyCode::F(7)))),
            (hints + 23, None),
        ] {
            assert_eq!(s.header_target(col, last), target, "{header:?} {col}");
        }
        assert_eq!(s.header_target(hints, last - 1), None);
    }
    // Too narrow for both: the words stay and no cell claims to be artwork.
    s.measure(24, 32, 3);
    assert_eq!(
        s.banner_lines("local", false)[0].to_string(),
        " Newt  ready  local"
    );
    assert_eq!(s.header_target(0, 0), None);
    #[cfg(feature = "live-spill")]
    {
        configure(&mut s, Compact, ColorMode::Mono);
        assert!(s.click_header(0, 2) && !s.reading_history());
        assert!(s.click_header(12, 2) && s.reading_history());
        assert!(!s.click_header(12, 2), "the reader hides the header");
    }
}

/// #3805 and #3834. The bundled layout used to pin the header before
/// the first configuration signal. Large panes must also start Docked.
#[test]
fn the_bundled_session_never_enters_framed_without_an_opt_in() {
    let mut s = Session::new(false);
    assert!(!s.pinned());
    s.transition(Phase::Ready);
    s.finished_lines();
    for (cols, rows) in [(120, 40), (20, 8), (11, 4), (120, 40)] {
        s.measure(cols, rows, 3);
        assert!(!s.pinned());
        assert_eq!(s.top_rows(), 0);
        assert_eq!(s.ui.focused(), Some(PROMPT));
        assert!(s.finished_lines().is_empty());
    }
}

/// #3805. Release the frame for a compact terminal and restore it after growth.
#[test]
fn resize_releases_and_restores_the_requested_frame() {
    let mut s = Session::new(false);
    s.configure(true, 40, 3);
    s.transition(Phase::Ready);
    s.measure(80, 24, 3);
    s.finished_lines();
    for (cols, rows, height) in [(80, 24, 8), (19, 8, 0), (80, 7, 0), (20, 8, 1), (80, 24, 8)] {
        s.measure(cols, rows, 3);
        assert_eq!(s.top_rows(), height, "{cols} x {rows}");
        assert!(s.finished_lines().is_empty());
        assert_eq!(s.ui.focused(), Some(PROMPT));
    }
}

/// Model changes and ledger progress must update the live text without
/// replacing the artwork or leaving stale steps after a dismissal.
#[test]
fn the_header_tracks_plan_progress_and_keeps_its_size_for_inspection() {
    let ledger = Arc::new(newt_core::SessionStepLedger::default());
    let mut s = Session::framed(false);
    s.signal(Signal::Plan(plan::reader(ledger.clone())));
    s.transition(Phase::Ready);
    ledger.set_plan(&["edit".into(), "verify".into()]);
    s.measure(100, 30, 3);
    let text = |s: &Session, model: &str| {
        s.banner_lines(model, false)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(text(&s, "local").contains("local  ·  0 of 2 steps done"));
    ledger.advance();
    s.measure(100, 30, 3);
    assert!(text(&s, "updated").contains("updated  ·  1 of 2 steps done"));
    assert!(s.ui.enter(HISTORY));
    s.measure(100, 30, 3);
    assert_eq!(s.region_height("banner"), 8);
    assert_eq!(s.top_rows(), 0);
    s.ui.back();
    ledger.clear();
    s.measure(100, 30, 3);
    assert!(!text(&s, "updated").contains("steps done"));
    assert_eq!(s.top_rows(), 8);
    for (cols, rows, height) in [(32, 16, 3), (20, 8, 1), (100, 30, 8)] {
        s.measure(cols, rows, 3);
        assert_eq!(s.top_rows(), height);
        assert_eq!(s.banner_lines("local", false).len(), usize::from(height));
    }
}

/// The plan-first example should keep short plans completely visible.
#[test]
fn a_small_plan_uses_the_available_body() {
    let mut s = plan_first();
    s.measure(80, 24, 3);
    assert_eq!(s.ui.region(PLAN).unwrap().region.rows.len(), 3);
}

/// The host can change or remove inspector shortcuts without modifying
/// a layout, the editor or the hints printed on the next frame.
#[test]
fn remapping_the_inspectors_updates_keys_and_their_hints() {
    use crossterm::event::KeyEvent;
    let mut s = Session::framed(false);
    assert_eq!(s.transcript_hint().as_deref(), Some("F8"));
    s.focus_keys
        .replace(HISTORY, [KeyCode::F(8), KeyCode::F(9)]);
    assert!(s.transcript_hint().is_none());
    assert!(!s.transcript_key(KeyCode::F(8)));
    s.focus_keys.replace(PLAN, []);
    s.transition(Phase::Ready);
    s.finished_lines();
    s.measure(80, 24, 3);
    let mut term = Terminal::new(TestBackend::new(80, s.top_rows())).unwrap();
    term.draw(|frame| {
        frame.render_widget(
            ratatui::widgets::Paragraph::new(s.banner_lines("fixture", false)),
            frame.area(),
        );
    })
    .unwrap();
    let text: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        text.contains("F8 history") && !text.contains("F7 plan"),
        "{text}"
    );
    let key = |n| Event::Key(KeyEvent::new(KeyCode::F(n), KeyModifiers::NONE));
    assert!(!s.intercept(&key(6)));
    assert!(!s.intercept(&key(7)));
    assert!(s.intercept(&key(9)));
    assert!(s.reading_history());
    assert!(s.intercept(&key(8)));
    assert!(!s.inspecting());
}

/// Publication to scrollback must use the same preview as the live prompt.
#[cfg(feature = "live-spill")]
#[test]
fn prompt_disclosure_reserves_a_row_inside_the_file_limit() {
    use crate::{completed_spill::CompletedSpillArchive, session_history::Submission};
    let mut s = plan_first();
    let archive = Arc::new(CompletedSpillArchive::default());
    let log = archive.enable_history();
    s.set_history(log.clone());
    assert_eq!(
        log.prompt("a\n12345678\nc\nd", || true),
        Submission::Recorded
    );
    s.measure(20, 24, 1);
    let rows = s.finished_lines();
    assert_eq!(rows.last().unwrap(), "▸ more...");
    assert!(s.finished_lines().is_empty());
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:39 EST | Date: 2026-12-26
