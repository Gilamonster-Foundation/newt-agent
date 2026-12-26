//! Read-only navigation of the context dispatched in this conversation.
//! The browser has no model, command executor, history writer or prompt sink.
use newt_core::agentic::context_history::{references, ContextHistory};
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

    pub(crate) fn ledger(&self) -> AttemptLedger {
        self.history
            .as_ref()
            .map_or_else(AttemptLedger::default, AttemptLedger::recording)
    }

    fn record(&mut self, arg: &str) -> String {
        match arg {
            "on" => {
                self.history.get_or_insert_default();
                "Context recording is on. Inputs may be sensitive. /context browse opens recorded requests. /context record off clears them from memory.".into()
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
            "browse" => {
                let browser = self.browse(arg, source);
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

pub(crate) struct Page {
    pub title: String,
    pub text: String,
    pub links: Vec<(Option<usize>, MemAddr)>,
}

impl Page {
    fn new(title: String, text: String) -> Self {
        let links = references(&text)
            .into_iter()
            .map(|addr| (None, addr))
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
            selected: 0,
            page,
        })
    }

    fn request(&mut self, index: usize) -> anyhow::Result<()> {
        self.page = request_page(self.history, &self.turns, index)?;
        self.current = index;
        self.path.clear();
        self.selected = 0;
        Ok(())
    }

    pub fn follow(&mut self, index: usize) -> anyhow::Result<()> {
        let Some((_, link)) = self.page.links.get(index).cloned() else {
            anyhow::bail!("No such source on this page.");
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
        let turn = self.turns[self.current];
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
            .map(|(index, (message, link))| {
                let cursor = if index == self.selected { "▶" } else { " " };
                let origin = message.map_or_else(String::new, |m| format!("message {m}  "));
                format!("{cursor} {}  {origin}{}", index + 1, address(link))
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
                .map(|addr| (Some(i + 1), addr)),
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
