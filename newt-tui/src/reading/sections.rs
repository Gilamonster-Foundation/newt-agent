//! Bind literal blocks to NewtUI. The parent owns clipping and focus.
//! No command, plan or response types are needed to mount these sections.
use crate::reading::{detail_style, disclosure};
use crossterm::event::{KeyCode, MouseButton::Left, MouseEvent, MouseEventKind};
use newtui::components::{
    accordion::{Accordion, AccordionSpec, Command, Item},
    fold_list::FoldRow,
};
use ratatui::layout::Rect;
use ratatui::{style::Style, widgets::Paragraph, Frame};
use std::cell::{Ref, RefCell};
use std::sync::Arc;

pub(crate) struct Section {
    pub(crate) id: &'static str,
    pub(crate) title: String,
    pub(crate) key: u8,
    pub(crate) open: bool,
    pub(crate) lines: Arc<[String]>,
}

type Row = (Option<usize>, String, Style);

pub(crate) struct Sections {
    sections: Vec<Section>,
    accordion: Accordion,
    headers: Vec<(Rect, usize)>,
    press: Option<(u16, u16, usize)>,
    mode: newt_core::ColorMode,
    layout: RefCell<Option<(u16, Vec<Row>)>>,
}

impl Sections {
    pub(crate) fn new(sections: Vec<Section>) -> Option<Self> {
        if sections.is_empty() {
            return None;
        }
        let rows = sections.iter().map(|s| 1 + s.lines.len()).sum();
        let items = sections
            .iter()
            .map(|s| Item::new(s.id, &s.title, "").detail(s.id, s.lines.len()));
        let mut accordion = Accordion::new(AccordionSpec::new(rows, rows), items)
            .expect("unique review section identifiers");
        for (index, _) in sections.iter().enumerate().filter(|(_, s)| s.open) {
            accordion.command(Command::Select(index));
            accordion.command(Command::Expand);
        }
        Some(Self {
            sections,
            accordion,
            headers: Vec::new(),
            press: None,
            layout: RefCell::new(None),
            mode: crate::color::resolve_color_mode(
                &|k| std::env::var(k).ok(),
                newt_core::ColorMode::Auto,
            ),
        })
    }

    pub(crate) fn append_inspection(&self, text: &mut String) {
        for section in &self.sections {
            text.push('\n');
            text.push_str(&section.title);
            for line in section.lines.iter() {
                text.push('\n');
                text.push_str(line);
            }
        }
    }

    // Measure, draw and hit test the same wrapped rows. Header metadata
    // stays out of the literal body including when an item wraps.
    fn visit(&self, width: u16, mut row: impl FnMut(Option<usize>, String, Style)) {
        let width = usize::from(width.saturating_sub(2).max(1));
        for source in self.accordion.layout() {
            match source {
                FoldRow::Header { item, state, .. } => {
                    let s = &self.sections[item];
                    let mark = disclosure(self.mode, state);
                    row(
                        Some(item),
                        format!("{mark} {}  F{}", s.title, s.key),
                        crate::theme::style(newt_core::tty::theme::Role::Accent),
                    );
                }
                FoldRow::Body { item, line, .. } => {
                    let text = &self.sections[item].lines[line];
                    for (_, segment) in
                        crate::rich_input::geometry::wrap_segments(text, width, width)
                    {
                        row(None, format!("  {segment}"), detail_style(self.mode));
                    }
                }
                FoldRow::Hint { .. } => {}
            }
        }
    }

    fn rows(&self, width: u16) -> Ref<'_, [Row]> {
        if !matches!(&*self.layout.borrow(), Some((w, _)) if *w == width) {
            let mut rows = Vec::new();
            self.visit(width, |id, text, style| rows.push((id, text, style)));
            self.layout.replace(Some((width, rows)));
        }
        Ref::map(self.layout.borrow(), |cache| &cache.as_ref().unwrap().1[..])
    }

    pub(crate) fn has_folded_body(&self) -> bool {
        self.sections.iter().any(|section| !section.open)
    }

    pub(crate) fn height(&self, width: u16) -> usize {
        self.rows(width).len()
    }

    pub(crate) fn draw(&mut self, frame: &mut Frame, area: Rect, top: usize) {
        let mut headers = Vec::new();
        for (y, (item, text, style)) in
            (area.y..area.bottom()).zip(self.rows(area.width).iter().skip(top))
        {
            let row = Rect::new(area.x, y, area.width, 1);
            frame.render_widget(Paragraph::new(text.as_str()).style(*style), row);
            if let Some(item) = item {
                headers.push((row, *item));
            }
        }
        self.headers = headers;
    }

    fn toggle(&mut self, index: usize) {
        crate::reading::toggle(&mut self.accordion, index);
        self.layout.take();
        self.headers.clear();
    }

    pub(crate) fn key(&mut self, key: KeyCode, width: u16) -> Option<usize> {
        let index = self
            .sections
            .iter()
            .position(|s| key == KeyCode::F(s.key))?;
        self.toggle(index);
        self.rows(width).iter().position(|row| row.0 == Some(index))
    }

    pub(crate) fn cancel(&mut self) {
        self.press = None;
    }

    pub(crate) fn pointer(&mut self, mouse: MouseEvent) {
        let (x, y) = (mouse.column, mouse.row);
        let hit = self
            .headers
            .iter()
            .find(|(rect, _)| rect.contains((x, y).into()))
            .map(|&(_, index)| (x, y, index));
        match mouse.kind {
            MouseEventKind::Down(Left) => self.press = hit,
            MouseEventKind::Up(Left) => {
                if let Some((_, _, index)) = self.press.take().filter(|p| Some(*p) == hit) {
                    self.toggle(index);
                }
            }
            _ => self.cancel(),
        }
    }
}
