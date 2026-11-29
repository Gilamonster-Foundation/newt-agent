//! The sub-agent list under the prompt (#3334): one `main` row and one row
//! per member, a movable selection, and the keys that view or stop a member.
//!
//! Pure data in, lines out. The rows are a snapshot of the session's
//! `Roster`, taken by the surface each frame; nothing here reaches into a
//! member. Input always belongs to `main`: the keys handled here move a
//! selection, ask the roster to stop a member, or ask the surface to show a
//! member's log read-only. None of them sends a member anything.
//!
//! The list is absent when the session has no members, and collapses to one
//! line when the terminal is short.

#![cfg_attr(not(feature = "rich-tui"), allow(dead_code))]

use std::time::Duration;

use newt_core::agentic::roster::{fmt_tokens, MemberRow, MemberState};
use newt_core::tty::{fit_line, str_width};

/// Below this terminal height the list is one summary line.
pub(crate) const MIN_FULL_HEIGHT: u16 = 16;
/// Most member rows shown at once; the window follows the selection.
pub(crate) const MAX_MEMBER_ROWS: usize = 6;
/// The hint shown on the `main` row while the list has the keys.
pub(crate) const HINT: &str = "enter view · x stop · X stop all · ↑ or esc back";

/// What the surface draws: the members, and the roster clock they were read at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AgentList {
    pub members: Vec<MemberRow>,
    pub now: Duration,
    /// What `main` is doing while sub-agents run, in a few words, written by
    /// the harness (`Roster::headline`). `main` takes no turn during a run,
    /// so without this its row says nothing and a waiting operator cannot
    /// tell a working session from a hung one.
    pub headline: Option<String>,
}

/// The row a run holds open while no sub-agent is working (one has ended and
/// the next has not started).
pub(crate) const BETWEEN: &str = "    between sub-agents";

impl AgentList {
    /// Nothing to list: no sub-agent, and no run in progress to report on.
    pub(crate) fn is_empty(&self) -> bool {
        self.members.is_empty() && self.headline.is_none()
    }

    /// Member rows the list holds: one per member, and one while a run is in
    /// progress even between members. Without that the list would change
    /// height every time a member ended and the next started, and every such
    /// change moves the prompt.
    fn slots(&self) -> usize {
        self.members.len().max(usize::from(self.headline.is_some()))
    }
}

/// How many rows the list wants: none when there is nothing to list, one on
/// a short terminal, otherwise `main` plus a bounded window of members.
pub(crate) fn list_rows(list: &AgentList, term_h: u16) -> u16 {
    match list.slots() {
        0 => 0,
        _ if term_h < MIN_FULL_HEIGHT => 1,
        n => 1 + n.min(MAX_MEMBER_ROWS) as u16,
    }
}

/// The one-line form: `3 agents · 1 running`, plus `1 waiting` when a member
/// needs the operator, since that is the fact a collapsed list must not hide.
pub(crate) fn summary(list: &AgentList) -> String {
    let count = |state| list.members.iter().filter(|m| m.state == state).count();
    let mut text = format!(
        "{} agent{} · {} running",
        list.members.len(),
        if list.members.len() == 1 { "" } else { "s" },
        count(MemberState::Running)
    );
    let waiting = count(MemberState::Waiting);
    if waiting > 0 {
        text.push_str(&format!(" · {waiting} waiting"));
    }
    if let Some(headline) = &list.headline {
        text.push_str(&format!(" · {headline}"));
    }
    text
}

/// One member's row in `width` columns. The activity is cut first, then the
/// token count is dropped, then the elapsed time; the role is never dropped.
pub(crate) fn member_line(row: &MemberRow, selected: bool, now: Duration, width: usize) -> String {
    let role = match &row.model {
        Some(model) => format!("{} ({model})", row.role),
        None => row.role.clone(),
    };
    let head = format!(
        "{} {} {role}",
        if selected { "❯" } else { " " },
        row.state.glyph()
    );
    let activity = match (row.state.is_live(), row.outcome.is_empty()) {
        (false, false) => format!("{} · {}", row.outcome, row.activity),
        _ => row.activity.clone(),
    };
    let elapsed = newt_core::agentic::fmt_duration(row.elapsed(now));
    let tokens = format!("↓ {}", fmt_tokens(row.tokens));
    // Widest first; each later shape gives up one more thing.
    let tails = [
        format!("  {elapsed} · {tokens}"),
        format!("  {elapsed}"),
        String::new(),
    ];
    for tail in &tails {
        let fixed = str_width(&head) + str_width(tail);
        if fixed > width {
            continue;
        }
        let room = width - fixed;
        // Two columns of gap, then at least a few of text, or no activity at all.
        if room < 6 || activity.is_empty() {
            return format!("{head}{tail}");
        }
        return format!("{head}  {}{tail}", fit(&activity, room - 2));
    }
    fit(&head, width)
}

/// `text` in at most `width` columns. `fit_line` keeps one glyph beside its
/// ellipsis even when only one column exists, so the last step is a hard cut.
fn fit(text: &str, width: usize) -> String {
    let fitted = fit_line(text, width);
    let mut line = format!("{}{}{}", fitted.head, fitted.fade, fitted.ellipsis);
    while str_width(&line) > width {
        line.pop();
    }
    line
}

/// The `main` row. It carries the key hint while the list has the keys, and
/// otherwise what the run is doing.
fn main_line(selected: bool, focused: bool, headline: Option<&str>, width: usize) -> String {
    let head = format!("{} ● main", if selected { "❯" } else { " " });
    let line = match (focused, headline) {
        (true, _) => format!("{head}  {HINT}"),
        (false, Some(headline)) => format!("{head}  {headline}"),
        (false, None) => head,
    };
    fit(&line, width)
}

/// The list's lines for a terminal `width` wide and `term_h` tall: exactly
/// [`list_rows`] of them, none wider than `width`.
pub(crate) fn layout(
    list: &AgentList,
    focus: Option<&Focus>,
    width: u16,
    term_h: u16,
) -> Vec<String> {
    let width = width as usize;
    match list_rows(list, term_h) {
        0 => Vec::new(),
        1 => {
            vec![fit(&format!("  {}", summary(list)), width)]
        }
        rows => {
            let selected = focus.map(|f| f.selected(list));
            let shown = rows as usize - 1;
            // Keep the selected member inside the window.
            let first = match selected {
                Some(index) if index > shown => index - shown,
                _ => 0,
            };
            let mut lines = vec![main_line(
                selected == Some(0),
                focus.is_some(),
                list.headline.as_deref(),
                width,
            )];
            lines.extend(
                list.members
                    .iter()
                    .enumerate()
                    .skip(first)
                    .take(shown)
                    .map(|(i, row)| member_line(row, selected == Some(i + 1), list.now, width)),
            );
            // A run between two members keeps its row.
            lines.resize(rows as usize, fit(BETWEEN, width));
            lines
        }
    }
}

/// A key, as the list understands it. The surface maps its own key events
/// here, so the list's behaviour does not depend on a terminal library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListKey {
    Up,
    Down,
    Enter,
    Stop,
    StopAll,
    Leave,
}

/// What a key asks the surface to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListAction {
    /// The selection moved, or nothing happened; redraw.
    None,
    /// Show member `id`'s log, read-only.
    View(u64),
    /// Ask the roster to stop member `id`.
    Stop(u64),
    /// Ask the roster to stop every member.
    StopAll,
    /// Give the keys back to the prompt.
    Leave,
}

/// The selection: `main`, or a member remembered by id, so a row that moves
/// when another ends keeps the selection and a row that disappears drops it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Focus {
    member: Option<u64>,
}

impl Focus {
    /// The selected row's index: 0 is `main`, `i + 1` is `members[i]`. A
    /// member that is no longer listed selects `main`.
    pub(crate) fn selected(&self, list: &AgentList) -> usize {
        self.member
            .and_then(|id| list.members.iter().position(|m| m.id == id))
            .map_or(0, |i| i + 1)
    }

    /// The selection an operator arriving from the prompt starts with: the
    /// first member, since they came from `main`.
    pub(crate) fn entering(list: &AgentList) -> Self {
        let mut focus = Self::default();
        focus.select(list, 1);
        focus
    }

    fn select(&mut self, list: &AgentList, index: usize) {
        self.member = index
            .checked_sub(1)
            .and_then(|i| list.members.get(i))
            .map(|m| m.id);
    }

    /// Apply one key. Never selects outside the list, never acts on `main`
    /// with a stop, and never stops a member that has already ended.
    pub(crate) fn key(&mut self, key: ListKey, list: &AgentList) -> ListAction {
        let at = self.selected(list);
        let member = at.checked_sub(1).and_then(|i| list.members.get(i));
        match key {
            // `main` is the top row and the prompt is above it, so going up
            // from `main` gives the keys back to the prompt.
            ListKey::Up if at == 0 => return ListAction::Leave,
            ListKey::Up => self.select(list, at - 1),
            ListKey::Down => self.select(list, (at + 1).min(list.members.len())),
            ListKey::Enter => {
                return member.map_or(ListAction::Leave, |m| ListAction::View(m.id));
            }
            ListKey::Stop => {
                return member
                    .filter(|m| m.state.is_live())
                    .map_or(ListAction::None, |m| ListAction::Stop(m.id));
            }
            ListKey::StopAll => return ListAction::StopAll,
            ListKey::Leave => return ListAction::Leave,
        }
        ListAction::None
    }
}

#[cfg(test)]
#[path = "agent_list_tests.rs"]
mod tests;
