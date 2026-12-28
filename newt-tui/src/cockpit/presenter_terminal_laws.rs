//! Replay the executable Lean model against the actual event, layout,
//! hit testing, and clipboard paths. No generated Rust implementation.
use super::*;
use crate::completed_spill::CompletedSpillArchive;
use crossterm::event::{KeyEvent, MouseEvent};
use newt_core::ColorMode;
use newtui::components::fold_list::FoldState;

const CASES: &str = include_str!("../../../formal/NewtInteraction/terminal.tsv");

#[test]
#[serial_test::serial(tty_arbiter)]
fn lean_terminal_witnesses_match_the_presenter() {
    let mut counts = [0; 5];
    for line in CASES.lines() {
        let fields: Vec<_> = line.split('\t').collect();
        let num = |s: &str| s.parse::<u16>().unwrap();
        let flag = |s: &str| s.parse::<bool>().unwrap();
        match fields.as_slice() {
            // Checked against the real permission decoder in decision_tests.
            ["review", ..] => continue,
            ["wheel", last, at, older, newer] => {
                counts[0] += 1;
                let (mut s, _) = screen_with_block(80, 24, 21, 3, &[], (0, 21));
                s.scrollback.active = true;
                s.scrollback.lent = 12;
                s.tail
                    .extend((0..num(last) + 7).map(|n| n.to_string().into_bytes()));
                s.read_page(2, 79);
                assert_eq!(s.scrollback.end, usize::from(num(last)));
                for (kind, expected) in [
                    (MouseEventKind::ScrollUp, older),
                    (MouseEventKind::ScrollDown, newer),
                ] {
                    s.scrollback.seek(num(at).into());
                    s.read_page(2, 79);
                    s.review_scroll(&Event::Mouse(MouseEvent {
                        kind,
                        row: 4,
                        column: 2,
                        modifiers: KeyModifiers::NONE,
                    }))
                    .unwrap();
                    assert_eq!(s.scrollback.page[0].1, expected.as_bytes(), "{line}");
                }
            }
            ["banner", cols, rows, height] => {
                counts[1] += 1;
                let mut s = Session::framed(true);
                s.capture(&[b"ready".to_vec()]);
                s.transition(Phase::Ready);
                s.measure(num(cols), num(rows), 3);
                s.finished_lines();
                assert_eq!(s.top_rows(), num(height), "{line}");
                for key in [KeyCode::F(6), KeyCode::Right, KeyCode::Left] {
                    assert!(s.intercept(&Event::Key(KeyEvent::new(key, KeyModifiers::NONE))));
                    s.measure(num(cols), num(rows), 3);
                    assert_eq!(
                        s.banner_lines("fixture", false).len(),
                        usize::from(num(height)),
                        "{line}"
                    );
                }
            }
            ["mark", mono, body, open, rendered] => {
                counts[2] += 1;
                let mode = if flag(mono) {
                    ColorMode::Mono
                } else {
                    ColorMode::Dark
                };
                let state = match (flag(body), flag(open)) {
                    (false, _) => FoldState::Plain,
                    (_, true) => FoldState::Expanded,
                    (_, false) => FoldState::Collapsed,
                };
                let mark = paint::disclosure(mode, state).to_string();
                assert_eq!(format!("[{}]", mark.trim()), *rendered, "{line}");
            }
            ["fit", cols, reader, original, fits] => {
                counts[3] += 1;
                let (mut s, _) = screen_with_block(num(cols), 24, 21, 3, &[], (0, 21));
                s.scrollback.active = flag(reader);
                s.scrollback
                    .documents
                    .push_back(crate::cockpit::documents::Published::prompt(
                        Vec::new(),
                        num(original).into(),
                        &mut Vec::new(),
                    ));
                assert_eq!(!s.overflows(12), flag(fits), "{line}");
            }
            ["copy", source, expected] => {
                counts[4] += 1;
                let source = source.replace("\\n", "\n");
                let expected = expected.replace("\\n", "\n");
                for width in [14, 35, 91] {
                    let (mut s, _) = screen_with_block(width, 40, 37, 3, &[], (0, 37));
                    let mut session = Session::new(true);
                    let archive = Arc::new(CompletedSpillArchive::default());
                    let history = archive.enable_history();
                    session.set_history(history.clone());
                    session.signal(Signal::Configure {
                        sticky: true,
                        header: Default::default(),
                        percent: 40,
                        preview: 0,
                        color: ColorMode::Dark,
                    });
                    session.transition(Phase::Ready);
                    session.measure(width, 40, 3);
                    session.finished_lines();
                    history.prompt(&source, || true);
                    s.commit_session(&mut session, "fixture").unwrap();
                    let (_, ys) = s.on_screen();
                    s.pointer_down(0, ys[0]).unwrap();
                    s.pointer_drag(width - 1, s.top - 1).unwrap();
                    assert_eq!(
                        s.pointer_up().unwrap(),
                        pointer_on_screen::Release::Copy(expected.clone()),
                        "{line}"
                    );
                }
            }
            _ => panic!("unhandled witness {line}"),
        }
    }
    assert!(counts.into_iter().all(|n| n > 0), "missing witness family");
}
