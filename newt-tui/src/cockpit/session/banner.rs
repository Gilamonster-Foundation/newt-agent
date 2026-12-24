//! The host owns the artwork and status. The bound header owns placement.
use super::{plain_cells, Phase, Session, HISTORY, PLAN};
use crate::brand;
use crate::cockpit::ansi::artwork_row;
use newt_core::{config::HeaderSize, ColorMode};
use newtui::interface::{Control, Pin};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use std::fmt::Write as _;

const LOGO_ROWS: u16 = 8;
const LOGO_COLS: usize = 20;

/// Resolve the same brand overrides as the splash, once per session.
pub(super) struct Brand {
    logo: Vec<Line<'static>>,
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

impl Brand {
    pub(super) fn load() -> Self {
        let art = brand::brand_logo(brand::LOGO_20, "ansi-20");
        let logo = art
            .lines()
            .skip_while(|s| text(s).trim_matches([' ', '⠀']).is_empty())
            .take(usize::from(LOGO_ROWS))
            .map(|line| artwork_row(line, LOGO_COLS))
            .collect();
        Self {
            logo,
            title: text(&brand::brand_tagline()),
            plugins: brand::brand_plugins().as_deref().map(text),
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

    fn shortcuts(&self) -> String {
        let mut hints = String::new();
        for id in [HISTORY, PLAN] {
            if let Some(key) = self.focus_keys.keys_for(&id).next() {
                let _ = write!(hints, "{key} {id}   ");
            }
        }
        hints.push_str("Esc return");
        hints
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
            .unwrap_or("Newt");
        let model = text(model);
        if area.height < LOGO_ROWS {
            let title = if area.width < 14 {
                state.to_owned()
            } else {
                format!(" {label}  {state}  {model}")
            };
            let mut rows = vec![Line::from(Span::styled(title, bold))];
            if area.height > 1 {
                rows.push(Line::from(Span::styled(
                    format!(" {}", self.shortcuts()),
                    muted,
                )));
            }
            if area.height > 2 {
                rows.push(Line::from(Span::styled(
                    self.plan.progress.as_ref().map_or_else(
                        || format!(" v{}", brand::VERSION),
                        |steps| format!(" {steps}"),
                    ),
                    muted,
                )));
            }
            return rows;
        }
        let mut rows = Vec::with_capacity(usize::from(LOGO_ROWS));
        for index in 0..usize::from(LOGO_ROWS) {
            let mut spans = match self.brand.logo.get(index) {
                Some(line) if color => line
                    .spans
                    .iter()
                    .map(|span| Span::styled(span.content.as_ref(), span.style))
                    .collect(),
                Some(line) => vec![Span::raw(line.to_string())],
                None => vec![Span::raw(" ".repeat(LOGO_COLS))],
            };
            spans.push(Span::raw("  "));
            match index {
                0 if label != "Newt" => spans.push(Span::styled(label, bold)),
                1 => {
                    spans.push(Span::styled(model.clone(), bold));
                    if let Some(progress) = self.plan.progress.as_deref() {
                        let separator = if model.is_empty() { "" } else { "  ·  " };
                        spans.push(Span::styled(format!("{separator}{progress}"), muted));
                    }
                }
                2 => {
                    if let Some(plugins) = &self.brand.plugins {
                        spans.push(Span::styled(plugins.as_str(), muted));
                    }
                }
                3 => spans.push(Span::raw(self.brand.title.as_str())),
                4 => spans.push(Span::styled(format!("v{}", brand::VERSION), muted)),
                6 => {
                    let help =
                        if usize::from(area.width) >= LOGO_COLS + 5 + state.len() + help.len() {
                            help
                        } else {
                            match self.phase {
                                Phase::Starting => "input disabled",
                                Phase::Ready if !working => "/help · /exit",
                                _ => help,
                            }
                        };
                    spans.push(Span::styled(format!("{state} — {help}"), state_style));
                }
                7 => spans.push(Span::styled(self.shortcuts(), muted)),
                _ => {}
            }
            rows.push(Line::from(spans));
        }
        rows
    }
}
