//! Read-only navigation of the context dispatched in this conversation.
//! The browser has no model, command executor, history writer or prompt sink.
use newt_core::agentic::context_history::{references, ContextHistory, MemberResult};
use newt_core::{attempts::AttemptLedger, MemAddr, MemPayload, MemorySource};
use std::fmt::Write;

#[cfg(test)]
mod tests;

const OFF: &str = "Context recording is off. Use /context record on before the next turn.";
const USAGE: &str = "Use /context browse [turn [request [source …]]] with numbers starting at 1.";

#[derive(Default)]
pub(crate) struct Recorder {
    owner: String,
    history: Option<ContextHistory>,
}

impl Recorder {
    /// Leaving a conversation forgets both the evidence and the opt-in.
    pub(crate) fn bind(&mut self, conversation: &str) {
        if self.owner != conversation {
            self.history = None;
            conversation.clone_into(&mut self.owner);
        }
    }

    pub(crate) fn active(&self) -> Option<ContextHistory> {
        self.history.clone()
    }

    pub(crate) fn ledger(&self) -> AttemptLedger {
        self.history
            .as_ref()
            .map_or_else(AttemptLedger::default, AttemptLedger::recording)
    }

    fn record(&mut self, arg: &str) -> String {
        match arg {
            "on" => {
                self.history.get_or_insert_default();
                "Context recording is on. Inputs and diffs may be sensitive. Use /context browse for requests and /context result for member results. /context record off clears them from memory.".into()
            }
            "off" => {
                self.history = None;
                "Context recording is off. Cleared recorded requests.".into()
            }
            "" => self.history.as_ref().map_or_else(
                || OFF.to_owned(),
                |history| {
                    format!(
                        "Context recording is on. {} requests retained, {} unavailable.",
                        history.turns().len(),
                        history.missed()
                    )
                },
            ),
            _ => "Use /context record [on|off].".into(),
        }
    }

    pub(crate) fn command(
        &mut self,
        rest: &str,
        source: &dyn MemorySource,
        rich: bool,
        surface: &mut dyn crate::InputSurface,
        terminal_owns_turn: bool,
    ) -> Option<anyhow::Result<String>> {
        let (verb, arg) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        match verb {
            "record" => Some(Ok(self.record(arg.trim()))),
            "browse" | "result" => {
                let browser = if verb == "result" {
                    self.result(arg, source)
                } else {
                    self.browse(arg, source)
                };
                #[cfg(feature = "rich-tui")]
                if rich {
                    return Some(browser.and_then(|browser| {
                        crate::transcript_pager::run_context_browser(
                            browser,
                            surface,
                            terminal_owns_turn,
                        )?;
                        Ok(String::new())
                    }));
                }
                let _ = (rich, surface, terminal_owns_turn);
                Some(browser.map(|browser| browser.plain()))
            }
            _ => None,
        }
    }

    fn result<'a>(
        &'a self,
        args: &str,
        source: &'a dyn MemorySource,
    ) -> anyhow::Result<Browser<'a>> {
        let history = self.history.as_ref().ok_or_else(|| anyhow::anyhow!(OFF))?;
        let number = if args.trim().is_empty() {
            None
        } else {
            Some(
                args.trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| anyhow::anyhow!("Use /context result [number]."))?,
            )
        };
        Ok(Browser::result(history, source, history.result(number)?))
    }

    fn browse<'a>(
        &'a self,
        args: &str,
        source: &'a dyn MemorySource,
    ) -> anyhow::Result<Browser<'a>> {
        let history = self.history.as_ref().ok_or_else(|| anyhow::anyhow!(OFF))?;
        let mut numbers = args.split_whitespace().map(|part| {
            part.parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| anyhow::anyhow!(USAGE))
        });
        let turn = numbers.next().transpose()?;
        let mut browser = Browser::open(history, source, turn)?;
        if let Some(request) = numbers.next() {
            let index = browser
                .current
                .checked_add(request? - 1)
                .ok_or_else(|| anyhow::anyhow!(USAGE))?;
            anyhow::ensure!(
                browser.turns.get(index).copied() == turn,
                "No such request in this turn."
            );
            browser.request(index)?;
        }
        for source_number in numbers {
            browser.follow(source_number? - 1)?;
        }
        Ok(browser)
    }
}

#[derive(Clone)]
pub(crate) enum Link {
    Source(Option<usize>, MemAddr),
    Request { label: String, turn: usize },
}

impl Link {
    fn label(&self) -> String {
        match self {
            Self::Source(origin, source) => {
                let origin = origin.map_or_else(String::new, |m| format!("message {m}  "));
                format!("{origin}{}", address(source))
            }
            Self::Request { label, .. } => label.clone(),
        }
    }
}

pub(crate) struct Page {
    pub title: String,
    pub text: String,
    pub links: Vec<Link>,
}

impl Page {
    fn new(title: String, text: String) -> Self {
        let links = references(&text)
            .into_iter()
            .map(|addr| Link::Source(None, addr))
            .collect();
        Self { title, text, links }
    }
}

pub(crate) struct Browser<'a> {
    history: &'a ContextHistory,
    source: &'a dyn MemorySource,
    turns: Vec<usize>,
    current: usize,
    path: Vec<(usize, MemAddr)>,
    return_to: Option<(usize, Page)>,
    pub selected: usize,
    pub page: Page,
}

#[cfg(any(test, feature = "rich-tui"))]
pub(crate) enum Move {
    Previous,
    Next,
    PreviousTurn,
    NextTurn,
    PreviousLink,
    NextLink,
    Follow,
    Back,
}

impl<'a> Browser<'a> {
    fn open(
        history: &'a ContextHistory,
        source: &'a dyn MemorySource,
        turn: Option<usize>,
    ) -> anyhow::Result<Self> {
        let turns = history.turns();
        anyhow::ensure!(
            !turns.is_empty(),
            "No requests retained yet. {} unavailable.",
            history.missed()
        );
        let current = match turn {
            Some(turn) => turns
                .iter()
                .position(|t| *t == turn)
                .ok_or_else(|| anyhow::anyhow!("No such recorded turn."))?,
            None => turns.len() - 1,
        };
        let page = request_page(history, &turns, current)?;
        Ok(Self {
            history,
            source,
            turns,
            current,
            path: Vec::new(),
            return_to: None,
            selected: 0,
            page,
        })
    }

    fn result(
        history: &'a ContextHistory,
        source: &'a dyn MemorySource,
        result: MemberResult,
    ) -> Self {
        // A diff may contain text resembling a store handle. Only the
        // verified input positions can supply links into this recording.
        let turns = history.turns();
        let links = result
            .inputs
            .into_iter()
            .map(|input| Link::Request {
                label: format!(
                    "{} input · /context browse {} · {} request(s)",
                    input.role, input.turn, input.count
                ),
                turn: input.turn,
            })
            .collect();
        Self {
            history,
            source,
            current: turns.len().saturating_sub(1),
            turns,
            path: Vec::new(),
            return_to: None,
            selected: 0,
            page: Page {
                title: "Member result".into(),
                text: result.text,
                links,
            },
        }
    }

    fn request(&mut self, index: usize) -> anyhow::Result<()> {
        let page = request_page(self.history, &self.turns, index)?;
        let previous = std::mem::replace(&mut self.page, page);
        if matches!(previous.links.first(), Some(Link::Request { .. })) {
            self.return_to = Some((self.selected, previous));
        }
        self.current = index;
        self.path.clear();
        self.selected = 0;
        Ok(())
    }

    pub fn follow(&mut self, index: usize) -> anyhow::Result<()> {
        let link = match self.page.links.get(index).cloned() {
            Some(Link::Source(_, link)) => link,
            Some(Link::Request { turn, .. }) => {
                let request = self
                    .turns
                    .iter()
                    .position(|t| *t == turn)
                    .ok_or_else(|| anyhow::anyhow!("Member input missing."))?;
                self.selected = index;
                return self.request(request);
            }
            None => anyhow::bail!("No such source on this page."),
        };
        anyhow::ensure!(
            !self.path.iter().any(|(_, addr)| addr == &link),
            "Source already open."
        );
        self.page = source_page(self.source, &link)?;
        self.path.push((index, link));
        self.selected = 0;
        Ok(())
    }

    #[cfg(any(test, feature = "rich-tui"))]
    pub fn navigate(&mut self, action: Move) -> anyhow::Result<()> {
        let Some(&turn) = self.turns.get(self.current) else {
            // Results still open when no requests could be retained.
            return Ok(());
        };
        let index = match action {
            Move::Previous => self.current.checked_sub(1),
            Move::Next => (self.current + 1 < self.turns.len()).then_some(self.current + 1),
            Move::PreviousTurn => self.turns.iter().position(|t| *t == turn.saturating_sub(1)),
            Move::NextTurn => self.turns.iter().position(|t| *t > turn),
            Move::PreviousLink | Move::NextLink => {
                let n = self.page.links.len().max(1);
                self.selected = (self.selected
                    + if matches!(action, Move::NextLink) {
                        1
                    } else {
                        n - 1
                    })
                    % n;
                None
            }
            Move::Follow => {
                if !self.page.links.is_empty() {
                    self.follow(self.selected)?;
                }
                None
            }
            Move::Back => {
                if let Some((selected, _)) = self.path.pop() {
                    self.page = match self.path.last() {
                        Some((_, link)) => source_page(self.source, link)?,
                        None => request_page(self.history, &self.turns, self.current)?,
                    };
                    self.selected = selected;
                } else if let Some((selected, page)) = self.return_to.take() {
                    self.page = page;
                    self.selected = selected;
                }
                None
            }
        };
        if let Some(index) = index {
            self.request(index)?;
        }
        Ok(())
    }

    pub fn lines(&self) -> Vec<String> {
        let mut lines: Vec<_> = self
            .page
            .links
            .iter()
            .enumerate()
            .map(|(index, link)| {
                let cursor = if index == self.selected { "▶" } else { " " };
                format!("{cursor} {}  {}", index + 1, link.label())
            })
            .collect();
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.extend(self.page.text.lines().map(str::to_owned));
        lines
    }

    fn plain(&self) -> String {
        let mut out = self.page.title.clone();
        for line in self.lines() {
            out.push('\n');
            for c in line.chars() {
                if c.is_control() {
                    out.extend(c.escape_default());
                } else {
                    out.push(c);
                }
            }
        }
        out
    }
}

fn address(link: &MemAddr) -> String {
    match link {
        MemAddr::Compaction { id } => format!("compaction:{id}"),
        MemAddr::Spill { id } => format!("spill:{id}"),
        _ => unreachable!("only compactions and spills are collected"),
    }
}

fn source_page(source: &dyn MemorySource, link: &MemAddr) -> anyhow::Result<Page> {
    let (title, text) = match source.fetch(link)? {
        MemPayload::Found(text) => ("Verified source", text),
        MemPayload::NotFound { .. } => (
            "Source unavailable",
            "This source is unavailable in the current conversation.".into(),
        ),
    };
    // Do not offer the heading's own link as a child of itself.
    let mut page = Page::new(title.to_owned(), text);
    page.text = format!("{}\n\n{}", address(link), page.text);
    Ok(page)
}

fn request_page(history: &ContextHistory, turns: &[usize], index: usize) -> anyhow::Result<Page> {
    use newt_core::attempts::AttemptState;
    let turn = turns[index];
    let request = history.read(index)?;
    let number = index + 1 - turns.partition_point(|t| *t < turn);
    let title = format!(
        "Turn {turn} · request {number} · {} of {}",
        index + 1,
        turns.len()
    );
    let outcome = match request.state {
        Some(AttemptState::Ok) => "completed",
        Some(AttemptState::Failed) => "failed",
        Some(AttemptState::Cancelled) => "cancelled",
        None => "outcome unknown",
    };
    let mut text = format!(
        "{} · {outcome} · request CID {}\nContext CID {}\n",
        request.attempt.role, request.attempt.request, request.id
    );
    if let Some(previous) = request.previous {
        writeln!(text, "Previous context {previous}")?;
    }
    if history.missed() != 0 {
        writeln!(
            text,
            "Partial history · {} requests unavailable",
            history.missed()
        )?;
    }
    let mut links = Vec::new();
    for (i, entry) in request.entries.iter().enumerate() {
        links.extend(
            references(&entry.text)
                .into_iter()
                .map(|addr| Link::Source(Some(i + 1), addr)),
        );
        let note = if entry.redacted { " · redacted" } else { "" };
        writeln!(
            text,
            "\n{:02}  {}{note} · {}\n{}",
            i + 1,
            entry.label,
            request.entry_ids[i],
            entry.text
        )?;
    }
    Ok(Page { title, text, links })
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 16:16 EST | Date: 2026-12-25
