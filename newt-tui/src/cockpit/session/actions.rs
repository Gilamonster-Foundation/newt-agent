//! Bridge the process-local spill archive to the mounted session. The only
//! transcript write happens in the presenter, after a call has settled.
use super::{Address, Entry, Item, Runtime, HISTORY};
use crate::session_history::{History, Row};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Default)]
pub(super) struct Actions {
    pub(super) log: Option<Arc<History>>,
    visible: Vec<Body>,
    anchors: BTreeMap<String, Position>,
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
        Some(format!(
            " {} {}",
            if n == 0 && start == 0 { "$" } else { "|" },
            line.get(start..end)?
        ))
    }

    fn item(&self) -> Entry {
        let row = &self.row;
        let mut item = Item::new(&row.id, &row.summary, "").active(row.active);
        if row.active || !row.lines.is_empty() || row.command.is_some() {
            // A folded item only needs to advertise its disclosure. Measure
            // the full retained body on expansion, before the next paint.
            item = item.detail(&row.id, self.starts.len().max(1));
        }
        Entry::Activity(item)
    }
}

fn wrap(out: &mut Vec<Position>, n: usize, line: &str, width: usize) {
    out.push(Position(n, 0));
    let mut cols = 0;
    for (i, c) in line.char_indices() {
        let w = newt_core::tty::ch_width(c);
        if cols > 0 && cols + w > width {
            out.push(Position(n, i));
            cols = 0;
        }
        cols += w;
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
            let reading = list.and_then(|l| l.reading(&row.id));
            let open = reading.is_some_and(|r| r.expanded)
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

    pub(super) fn text(&self, index: usize, line: usize) -> Option<String> {
        self.visible.get(index.checked_sub(1)?)?.text(line)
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
