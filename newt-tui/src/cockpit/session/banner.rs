//! The host owns the artwork and status. The bound header owns placement.
use super::{plain_cells, Phase, Session, HISTORY, PLAN};
use crate::brand;
use crate::cockpit::ansi::artwork_row;
use crossterm::event::KeyCode;
use newt_core::{config::HeaderSize, ColorMode};
use newtui::interface::{Control, Pin};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

const LOGO_ROWS: u16 = 8;
const LOGO_COLS: usize = 20;
const MARK_ROWS: usize = 3;
const MARK_COLS: usize = 10;
/// The narrowest identity line that still names its model.
const WORDS: u16 = 14;
/// Blank cells between the artwork and the words.
const GUTTER: usize = 2;
/// The label in `assets/session.yaml`. Any other came from the operator's layout.
const STOCK_LABEL: &str = "Newt";
const HINT_GAP: &str = "   ";

/// A part of the pinned header that a click can land on.
#[cfg(any(test, feature = "live-spill"))]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum HeaderTarget {
    /// The artwork at the left of any size. Nothing is bound to it yet.
    Logo,
    /// A hint, carrying the key it advertises.
    Shortcut(KeyCode),
}

/// Resolve the same brand overrides as the splash, once per session.
pub(super) struct Brand {
    logo: Vec<Line<'static>>,
    /// The small logo's body, for a header of three rows.
    mark: Vec<Line<'static>>,
    /// A profile drawn for a single row.
    line: Vec<Line<'static>>,
    /// The host's name, in place of the stock label.
    pub(super) name: Option<String>,
    pub(super) version: String,
    title: String,
    plugins: Option<String>,
}

fn text(raw: &str) -> String {
    plain_cells(raw.as_bytes())
        .into_iter()
        .map(|(c, _)| c)
        .filter(|c| !c.is_control())
        .collect()
}

/// The densest window keeps the body of a logo taller than its header.
fn artwork(art: &str, rows: usize, cols: usize) -> Vec<Line<'static>> {
    let lines: Vec<_> = art.lines().collect();
    let ink = |from: usize| {
        let window = lines.iter().skip(from).take(rows);
        let cells = window.flat_map(|row| text(row).chars().collect::<Vec<_>>());
        cells.filter(|cell| !matches!(cell, ' ' | '⠀')).count()
    };
    let start = (0..=lines.len().saturating_sub(rows))
        .max_by_key(|&from| (ink(from), std::cmp::Reverse(from)))
        .unwrap_or(0);
    let window = lines.iter().skip(start).take(rows);
    window.map(|row| artwork_row(row, cols)).collect()
}

impl Brand {
    pub(super) fn load() -> Self {
        let logo = brand::brand_logo(brand::LOGO_20, "ansi-20");
        let mark = brand::brand_logo(brand::LOGO_10, "ansi-10");
        let line = brand::brand_logo(brand::LOGO_1, "ansi-1");
        Self {
            logo: artwork(&logo, usize::from(LOGO_ROWS), LOGO_COLS),
            mark: artwork(&mark, MARK_ROWS, MARK_COLS),
            line: artwork(&line, 1, MARK_COLS),
            name: brand::host_name().as_deref().map(text),
            version: text(&brand::brand_version()),
            title: text(&brand::brand_tagline()),
            plugins: brand::brand_plugins().as_deref().map(text),
        }
    }

    /// The artwork a header of this size opens with, and its width.
    /// A header too narrow for both keeps its words.
    fn art(&self, width: u16, height: u16) -> (&[Line<'static>], usize) {
        let (art, cols) = match usize::from(height) {
            rows if rows >= usize::from(LOGO_ROWS) => (&self.logo[..], LOGO_COLS),
            MARK_ROWS => (&self.mark[..], MARK_COLS),
            _ => (&self.line[..], MARK_COLS),
        };
        if art.is_empty() || usize::from(width) < cols + GUTTER + usize::from(WORDS) {
            (&[], 1)
        } else {
            (art, cols + GUTTER)
        }
    }

    pub(super) fn height(&self, cols: u16, rows: u16, size: HeaderSize) -> usize {
        if size == HeaderSize::Full && cols >= 56 && rows >= 21 && !self.logo.is_empty() {
            usize::from(LOGO_ROWS)
        } else if size != HeaderSize::OneLine && cols >= 30 && rows >= 10 {
            3
        } else {
            1
        }
    }
}

impl Session {
    /// The launch marker belongs to the ready session. A pinned header
    /// keeps its live status and never contributes a second copy to the log.
    pub(in crate::cockpit) fn launch_banner(&self, model: &str) -> Vec<Line<'_>> {
        if self.phase == Phase::Ready && !self.committed && !self.pinned() {
            self.banner_lines(model, false)
        } else {
            Vec::new()
        }
    }

    pub(in crate::cockpit) fn pinned(&self) -> bool {
        self.ui.layout().node("banner").is_some_and(|node| {
            matches!(
                node.control,
                Control::Status {
                    pin: Pin::OnReach,
                    ..
                }
            )
        })
    }

    /// Startup and the explicit history reader already occupy the screen.
    /// During chat the presenter keeps the banner separate from the footer.
    pub(in crate::cockpit) fn top_rows(&self) -> u16 {
        if self.phase == Phase::Ready && !self.reading_history() {
            self.region_height("banner")
        } else {
            0
        }
    }

    /// Each hint with the key that opens it. A click resolves the same cells.
    fn shortcuts(&self) -> Vec<(Option<KeyCode>, String)> {
        let mut hints: Vec<_> = [HISTORY, PLAN]
            .into_iter()
            .filter_map(|id| {
                let key = *self.focus_keys.keys_for(&id).next()?;
                Some((Some(key), format!("{key} {id}")))
            })
            .collect();
        hints.push((None, "Esc return".into()));
        hints
    }

    fn shortcut_text(&self) -> String {
        let hints: Vec<_> = self.shortcuts().into_iter().map(|(_, hint)| hint).collect();
        hints.join(HINT_GAP)
    }

    /// Resolve a click on the pinned header. Every size opens with the
    /// artwork, and every size taller than a row ends with the shortcuts.
    #[cfg(any(test, feature = "live-spill"))]
    pub(super) fn header_target(&self, col: u16, row: u16) -> Option<HeaderTarget> {
        let height = self.top_rows();
        if !self.pinned() || row >= height {
            return None;
        }
        let width = self.ui.region("banner")?.region.area.width;
        let (art, mut start) = self.brand.art(width, height);
        let col = usize::from(col);
        if col + GUTTER < start && usize::from(row) < art.len() {
            return Some(HeaderTarget::Logo);
        }
        if height < 2 || row + 1 != height {
            return None;
        }
        for (key, hint) in self.shortcuts() {
            let end = start + hint.chars().count();
            if (start..end).contains(&col) {
                return key.map(HeaderTarget::Shortcut);
            }
            start = end + HINT_GAP.len();
        }
        None
    }

    /// A hint acts like its key. The artwork takes the click and does nothing.
    #[cfg(feature = "live-spill")]
    pub(in crate::cockpit) fn click_header(&mut self, col: u16, row: u16) -> bool {
        let target = self.header_target(col, row);
        if let Some(HeaderTarget::Shortcut(key)) = target {
            self.intercept(&crossterm::event::Event::Key(key.into()));
        }
        target.is_some()
    }

    pub(in crate::cockpit) fn banner_lines(&self, model: &str, working: bool) -> Vec<Line<'_>> {
        let Some(header) = self.ui.region("banner") else {
            return Vec::new();
        };
        let area = header.region.area;
        let color = !matches!(self.color, ColorMode::Mono | ColorMode::Never);
        let bold = Style::default().add_modifier(Modifier::BOLD);
        // Match the inline wordmark, version and help text exactly.
        let muted = if color {
            Style::default().fg(Color::Rgb(100, 100, 100))
        } else {
            Style::default().add_modifier(Modifier::DIM)
        };
        let (state, help) = match self.phase {
            Phase::Starting => ("starting", "input disabled until setup completes"),
            Phase::Ready if working => ("working", "Ctrl+C to interrupt"),
            Phase::Ready => ("ready", "type a task, /help for commands, /exit to quit"),
            Phase::Failed => ("failed", "session setup failed"),
            Phase::Cancelled => ("cancelled", "startup cancelled"),
        };
        let state_style = if working && color {
            bold.fg(brand::NEWT_ORANGE)
        } else {
            muted
        };
        let label = self
            .ui
            .layout()
            .node("banner")
            .and_then(|node| node.label.as_deref())
            .filter(|label| *label != STOCK_LABEL)
            .or(self.brand.name.as_deref())
            .unwrap_or(STOCK_LABEL);
        // Every size opens with this line and closes with the shortcuts.
        let mut identity = vec![Span::styled(state, state_style)];
        if area.width >= WORDS {
            identity.insert(0, Span::styled(format!("{label}  "), bold));
            identity.push(Span::styled(format!("  {}", text(model)), bold));
        }
        let version = Span::styled(format!("v{}", self.brand.version), muted);
        let progress = self.plan.progress.as_deref();
        let shortcuts = vec![Span::styled(self.shortcut_text(), muted)];
        let (art, left) = self.brand.art(area.width, area.height);
        let words = if area.height < LOGO_ROWS {
            let detail = progress.map_or(version, |steps| Span::styled(steps, muted));
            let mut words = vec![identity, vec![detail], shortcuts];
            if area.height < 3 {
                words.remove(1);
            }
            words.truncate(usize::from(area.height));
            words
        } else {
            if let Some(progress) = progress {
                identity.push(Span::styled(format!("  ·  {progress}"), muted));
            }
            let help = if usize::from(area.width) >= left + help.len() {
                help
            } else {
                match self.phase {
                    Phase::Starting => "input disabled",
                    Phase::Ready if !working => "/help · /exit",
                    _ => help,
                }
            };
            let plugins = self.brand.plugins.as_deref();
            vec![
                Vec::new(),
                identity,
                plugins.map_or_else(Vec::new, |list| vec![Span::styled(list, muted)]),
                vec![Span::raw(self.brand.title.as_str())],
                vec![version],
                Vec::new(),
                vec![Span::styled(help, muted)],
                shortcuts,
            ]
        };
        let rows = words.into_iter().enumerate().map(|(index, words)| {
            let mut spans = match art.get(index) {
                Some(line) if color => line
                    .spans
                    .iter()
                    .map(|span| Span::styled(span.content.as_ref(), span.style))
                    .collect(),
                Some(line) => vec![Span::raw(line.to_string())],
                None => Vec::new(),
            };
            let drawn: usize = spans.iter().map(Span::width).sum();
            spans.push(Span::raw(" ".repeat(left - drawn)));
            spans.extend(words);
            Line::from(spans)
        });
        rows.collect()
    }
}
