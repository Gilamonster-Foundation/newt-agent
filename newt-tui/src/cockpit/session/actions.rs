//! Bridge the process-local spill archive to the mounted session. The only
//! transcript write happens in the presenter, after a call has settled.
use super::{paint, Address, ColorMode, Entry, Item, Runtime, HISTORY};
use crate::cockpit::ansi::{clip_to_width, Join};
use crate::cockpit::documents::Published;
use crate::cockpit::prompt::{PromptRow, GUTTER};
use crate::session_history::{History, Row, Voice};
use newtui::components::accordion::{Accordion, AccordionSpec, Presentation};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Default)]
pub(super) struct Actions {
    pub(super) log: Option<Arc<History>>,
    visible: Vec<Body>,
    reviewing: Option<String>,
    anchors: BTreeMap<String, Position>,
    pub(super) disclosures: Vec<(usize, Disclosure)>,
    pub(super) documents: Vec<Published>,
}

/// Only the publisher can register a control on a transcript row.
#[derive(Clone)]
pub(in crate::cockpit) enum Disclosure {
    Initialization,
    Activity(String),
    Prompt(PromptTail),
}

impl Disclosure {
    pub(in crate::cockpit) fn occurrence(&self) -> &str {
        match self {
            Self::Initialization => super::START,
            Self::Activity(id) => id,
            Self::Prompt(tail) => &tail.id,
        }
    }
}

/// Only the open occurrence holds a snapshot. Its title and retained
/// output are display data, never parsed back out of terminal cells.
pub(in crate::cockpit) struct Detail {
    pub title: String,
    pub color: ColorMode,
    command: Option<String>,
    lines: Arc<[String]>,
}

impl Detail {
    pub(in crate::cockpit) fn rows(&self, width: usize) -> impl Iterator<Item = PromptRow> + '_ {
        self.command
            .iter()
            .flat_map(|cmd| cmd.split('\n'))
            .chain(self.lines.iter().map(String::as_str))
            .flat_map(move |line| PromptRow::wrap(line, width, self.color, false, Join::Newline))
    }
}

impl super::Session {
    /// A decision temporarily owns the matching activity. The session's
    /// other live tools and completed history remain independently visible.
    pub(in crate::cockpit) fn review_command(
        &mut self,
        pending: &mut newt_core::interaction_surface::PendingCommand,
    ) {
        let row = pending
            .activity
            .as_deref()
            .and_then(|id| self.actions.log.as_ref()?.entry(id))
            .filter(|r| r.active);
        if let Some(row) = row {
            pending.output = row.lines;
            self.actions.reviewing = Some(row.id);
        }
    }

    pub(super) fn return_command(&mut self) {
        self.actions.reviewing = None;
    }

    pub(in crate::cockpit) fn detail(&self, entry: &Disclosure) -> Option<Detail> {
        let color = self.color;
        let (title, command, lines) = match entry {
            Disclosure::Prompt(_) => return None,
            Disclosure::Initialization => (
                self.phase.label(color).to_owned(),
                None,
                self.preamble.lines.iter().cloned().collect(),
            ),
            Disclosure::Activity(id) => {
                let row = self.actions.log.as_ref()?.entry(id)?;
                (row.summary, row.command, row.lines)
            }
        };
        Some(Detail {
            title,
            color,
            command,
            lines,
        })
    }
}

/// A committed preview borrows its original text from the bounded archive.
/// A resize changes wrapping, so retain the first unread byte, not a row count.
#[derive(Clone)]
pub(in crate::cockpit) struct PromptTail {
    // Keep the control consistent with the already committed preview,
    // even when the operator changes settings before reopening it.
    pub(in crate::cockpit) color: ColorMode,
    id: String,
    lines: std::sync::Weak<[String]>,
    line: usize,
    byte: usize,
}

impl PromptTail {
    pub(in crate::cockpit) fn rows(&self, width: usize) -> Vec<PromptRow> {
        self.remaining(width).unwrap_or_else(|| {
            PromptRow::wrap("[prompt expired]", width, self.color, false, Join::Newline).collect()
        })
    }

    pub(in crate::cockpit) fn remaining(&self, width: usize) -> Option<Vec<PromptRow>> {
        let lines = self.lines.upgrade()?;
        let mut rest = lines.get(self.line..)?.iter();
        let first = rest.next()?.get(self.byte..)?;
        Some(
            std::iter::once(first)
                .chain(rest.map(String::as_str))
                .enumerate()
                .flat_map(|(i, line)| {
                    let join = if i == 0 && self.byte != 0 {
                        Join::Adjacent
                    } else {
                        Join::Newline
                    };
                    PromptRow::wrap(line, width, self.color, false, join)
                })
                .collect(),
        )
    }
}

/// Original line and byte, independent of viewport width. Line zero is
/// reserved for a command and positive line numbers include omitted rows.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Position(usize, usize);

struct Body {
    row: Row,
    width: usize,
    starts: Vec<Position>,
}

impl Body {
    fn measure(row: Row, width: usize, show: bool) -> Self {
        let mut starts = Vec::new();
        if show {
            if let Some(command) = &row.command {
                wrap(&mut starts, 0, command, width);
            }
            for (i, line) in row.lines.iter().enumerate() {
                wrap(&mut starts, i + 1 + row.omitted, line, width);
            }
        }
        Self { row, width, starts }
    }

    fn text(&self, index: usize) -> Option<String> {
        let &Position(n, start) = self.starts.get(index)?;
        let line = if n == 0 {
            self.row.command.as_ref()?
        } else {
            self.row.lines.get(n - 1 - self.row.omitted)?
        };
        let end = self
            .starts
            .get(index + 1)
            .filter(|p| p.0 == n)
            .map_or(line.len(), |p| p.1);
        let truncated = if index == 0 && self.row.voice.is_some() && self.row.omitted > 0 {
            "[truncated] "
        } else {
            ""
        };
        let text = line.get(start..end)?.trim_end_matches('\n');
        Some(format!("{truncated}{text}"))
    }

    fn block(&self, index: usize, color: ColorMode) -> Option<PromptRow> {
        let Position(n, byte) = *self.starts.get(index)?;
        let hard_break = byte == 0
            || (n == 0 && self.row.command.as_ref()?.as_bytes().get(byte - 1) == Some(&b'\n'));
        Some(PromptRow {
            text: self.text(index)?,
            join: if hard_break {
                Join::Newline
            } else {
                Join::Adjacent
            },
            first: self.row.voice == Some(Voice::Human) && index == 0,
            color,
        })
    }

    fn item(&self) -> Entry {
        let row = &self.row;
        let mut item = Item::new(&row.id, &row.summary, "").active(row.active);
        if row.has_detail() {
            // A folded item only needs to advertise its disclosure. Measure
            // the full retained body on expansion, before the next paint.
            item = item.detail(&row.id, self.starts.len().max(1));
        }
        match row.voice {
            Some(Voice::Human) => Entry::Authored(item),
            Some(Voice::Assistant) => Entry::Text(item),
            None => Entry::Activity(item),
        }
    }

    fn more(&self, color: ColorMode) -> String {
        let more = if color.is_mono() {
            "> more..."
        } else {
            "▸ more..."
        };
        let bytes = clip_to_width(more.as_bytes(), self.width + GUTTER);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    // Native scrollback receives the original preview exactly once. A
    // manual expansion in the live view cannot change the transcript.
    fn publish(
        self,
        preview_rows: u16,
        color: ColorMode,
        out: &mut Vec<String>,
        actions: &mut Actions,
    ) {
        let Entry::Authored(item) = self.item() else {
            return;
        };
        if self.starts.is_empty() {
            out.push(self.row.summary);
            return;
        }
        let n = self.starts.len();
        let mut list = Accordion::new(AccordionSpec::new(n, n), []).expect("empty list");
        list.refresh_entries([(item, Presentation::Authored { preview_rows })])
            .expect("one prompt");
        if let Some(window) = list.entry_window(&self.row.id) {
            let disclosure = window.disclosure(0, 0, |_| 0);
            let rows: Vec<_> = window
                .rows
                .clone()
                .take_while(|i| disclosure.as_ref().is_none_or(|d| d.row != *i))
                .filter_map(|i| self.block(i, color))
                .collect();
            if !rows.is_empty() {
                actions
                    .documents
                    .push(Published::prompt(rows, self.width + GUTTER, out));
            }
            if let Some(d) = disclosure {
                let Position(line, byte) = self.starts[d.row];
                actions.disclosures.push((
                    out.len(),
                    Disclosure::Prompt(PromptTail {
                        color,
                        id: self.row.id.clone(),
                        lines: Arc::downgrade(&self.row.lines),
                        line: line.saturating_sub(self.row.omitted + 1),
                        byte,
                    }),
                ));
                out.push(self.more(color));
            }
        }
    }
}

fn wrap(out: &mut Vec<Position>, n: usize, line: &str, width: usize) {
    let mut byte = 0;
    for logical in line.split('\n') {
        for (_, part) in crate::rich_input::geometry::wrap_segments(logical, width, width) {
            out.push(Position(n, byte));
            byte += part.len();
        }
        byte += 1;
    }
}

impl super::Session {
    pub(in crate::cockpit) fn transcript_ready(&self) -> bool {
        !self.starting()
            && self
                .actions
                .log
                .as_ref()
                .is_some_and(|log| log.transcript_ready())
    }
}

impl Actions {
    pub(super) fn extend(&mut self, events: &mut Vec<Entry>, ui: &Runtime, cols: u16) {
        let Some(history) = self.log.as_ref() else {
            return;
        };
        let history = history.entries();
        let width = usize::from(cols.saturating_sub(3)).max(1);
        let list = ui.list(HISTORY);
        let mut old: BTreeMap<_, _> = std::mem::take(&mut self.visible)
            .into_iter()
            .map(|b| (b.row.id.clone(), b))
            .collect();
        self.anchors
            .retain(|id, _| history.iter().any(|r| &r.id == id));
        for row in history {
            if row.active && self.reviewing.as_ref() == Some(&row.id) {
                continue;
            }
            let reading = list.and_then(|l| l.reading(&row.id));
            let open = row.voice.is_some()
                || reading.is_some_and(|r| r.expanded)
                || (row.active && !reading.is_some_and(|r| r.manual == Some(false)));
            let cached = old.remove(&row.id).filter(|b| {
                b.width == width
                    && open
                    && !b.starts.is_empty()
                    && b.row.command == row.command
                    && row.omitted == b.row.omitted
                    && Arc::ptr_eq(&b.row.lines, &row.lines)
            });
            let body = if let Some(previous) = cached {
                Body { row, ..previous }
            } else {
                Body::measure(row, width, open)
            };
            events.push(body.item());
            self.visible.push(body);
        }
    }

    pub(super) fn committed(&self, index: usize) -> bool {
        index
            .checked_sub(1)
            .and_then(|i| self.visible.get(i))
            .is_some_and(|b| b.row.committed)
    }

    pub(super) fn decision(&self, id: &str) -> bool {
        self.visible
            .iter()
            .any(|body| body.row.id == id && body.row.decision)
    }

    pub(super) fn block(
        &self,
        index: usize,
        line: usize,
        list: &Accordion,
        color: ColorMode,
    ) -> Option<(PromptRow, Option<Voice>, bool)> {
        let body = self.visible.get(index.checked_sub(1)?)?;
        let window = list.entry_window(&body.row.id)?;
        let more = window
            .disclosure(0, 0, |_| 0)
            .is_some_and(|d| d.row == line);
        let mut row = body.block(line, color)?;
        if more {
            row.text = body.more(color);
        }
        Some((row, body.row.voice, more))
    }

    pub(super) fn publish(
        &mut self,
        cols: u16,
        preview: u16,
        pinned: bool,
        color: ColorMode,
        out: &mut Vec<String>,
    ) {
        self.disclosures.clear();
        self.documents.clear();
        let Some(log) = &self.log else { return };
        let width = usize::from(cols.saturating_sub(3)).max(1);
        for mut row in log.take_completed() {
            if let Some(document) = row.document.take() {
                let reply = document.reply;
                // Reserve the reader's scroll rail before fitting table borders.
                let columns = usize::from(cols.saturating_sub(u16::from(pinned))).max(1);
                self.documents
                    .push(Published::publish(document, columns, out));
                if reply {
                    continue;
                }
            }
            if row.voice == Some(Voice::Human) {
                Body::measure(row, width, true).publish(preview, color, out, self);
            } else if row.voice.is_none() && row.has_detail() {
                self.disclosures
                    .push((out.len(), Disclosure::Activity(row.id)));
                out.push(format!("{} {}", paint::collapsed(color), row.summary));
            } else {
                out.push(row.summary);
            }
        }
    }

    /// A first inspection starts with the command. A previous read wins
    /// over the tail that was visible immediately before automatic folding.
    pub(super) fn reopen(&mut self, id: &str) {
        if self.visible.iter().any(|b| b.row.id == id && !b.row.active) {
            self.anchors.entry(id.to_string()).or_insert(Position(0, 0));
        }
    }

    pub(super) fn remember(&mut self, id: &str, top: Option<usize>) {
        let Some(row) = top else {
            self.anchors.remove(id);
            return;
        };
        if let Some(pos) = self
            .visible
            .iter()
            .find(|b| b.row.id == id)
            .and_then(|b| b.starts.get(row))
        {
            self.anchors.insert(id.to_owned(), *pos);
        }
    }

    pub(super) fn restore(&self, ui: &mut Runtime) {
        for body in &self.visible {
            let id = &body.row.id;
            if let Some(anchor) = self.anchors.get(id) {
                let row = body
                    .starts
                    .partition_point(|p| p <= anchor)
                    .saturating_sub(1);
                ui.restore_row(&Address::node(HISTORY).occurrence(id), id, row);
            }
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 07:54 EST | Date: 2026-12-26
