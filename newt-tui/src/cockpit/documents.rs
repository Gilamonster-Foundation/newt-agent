//! A published document occupies a stable range of native transcript rows.
//! The reader may lay it out at another width without rewriting that range.
use super::ansi::{wrap_row, Join};
use super::prompt::{PromptRow, GUTTER};
use crate::session_history::Document;
use crate::terminal_hyperlink::{issue_link, supports_osc8};
use newt_core::agentic::{render_markdown_with_links, reply_cols, RenderOpts, REPLY_MARKER};

use std::ops::Range;

pub(super) struct Published {
    pub start: u64,
    pub count: usize,
    pub original_width: usize,
    content: Content,
}

enum Content {
    Markdown(Markdown),
    Prompt(Vec<PromptRow>),
}

struct Markdown {
    document: Document,
    links: bool,
    width: usize,
    lines: Vec<String>,
}

impl Published {
    pub fn publish(document: Document, width: usize, out: &mut Vec<String>) -> Self {
        Self::with_links(document, width, out, supports_osc8())
    }

    pub(super) fn with_links(
        document: Document,
        width: usize,
        out: &mut Vec<String>,
        links: bool,
    ) -> Self {
        let mut body = Markdown {
            document,
            links,
            width: 0,
            lines: Vec::new(),
        };
        body.layout(width);
        let start = out.len() as u64;
        out.extend(body.lines.iter().cloned());
        Self {
            start,
            count: body.lines.len(),
            original_width: width,
            content: Content::Markdown(body),
        }
    }

    pub fn prompt(rows: Vec<PromptRow>, width: usize, out: &mut Vec<String>) -> Self {
        let start = out.len() as u64;
        out.extend(rows.iter().map(|row| row.render(width)));
        Self {
            start,
            count: rows.len(),
            original_width: width,
            content: Content::Prompt(rows),
        }
    }

    /// The report is the first paragraph of a reply. Resolve its handle
    /// from the source, before Markdown wraps the command across rows.
    pub fn report_spill(&self) -> Option<&str> {
        let Content::Markdown(body) = &self.content else {
            return None;
        };
        if !body.document.reply {
            return None;
        }
        let heading = body
            .document
            .source
            .lines()
            .next()?
            .strip_prefix("▸ Observed · ")?;
        super::folds::spill_handle(heading)
    }

    pub fn prompt_at(&self, at: u64) -> Option<&PromptRow> {
        let Content::Prompt(rows) = &self.content else {
            return None;
        };
        rows.get(at.checked_sub(self.start)? as usize)
    }

    /// The body laid out at `width`, to replace the published rows. `None` for
    /// a prompt, or when the layout needs more than `limit` rows.
    pub fn relaid(&mut self, width: usize, limit: usize) -> Option<&[String]> {
        let Content::Markdown(body) = &mut self.content else {
            return None;
        };
        body.layout(width);
        let rows: usize = body
            .lines
            .iter()
            .map(|line| wrap_row(line.as_bytes(), width).len())
            .sum();
        if rows > limit {
            return None;
        }
        self.count = body.lines.len();
        self.original_width = width;
        Some(&body.lines)
    }

    /// Keep the anchor relative to the same occurrence, even when its
    /// physical line count changes. Retain only the published prompt preview.
    pub fn visit(
        &mut self,
        width: usize,
        mut emit: impl FnMut(usize, Vec<u8>, Join, Option<Range<usize>>),
    ) {
        let mut offset = 0;
        match &mut self.content {
            Content::Markdown(body) => {
                body.layout(width);
                for line in &body.lines {
                    for (n, bytes) in wrap_row(line.as_bytes(), width).into_iter().enumerate() {
                        let cells = super::ansi::visible_width(&bytes);
                        emit(
                            offset,
                            bytes,
                            if n > 0 { Join::Adjacent } else { Join::Newline },
                            None,
                        );
                        offset += cells.max(1);
                    }
                }
            }
            Content::Prompt(rows) => {
                let mut paint = |row: &PromptRow| {
                    let cells = row.cells();
                    let len = cells.len();
                    emit(
                        offset,
                        row.render(width).into_bytes(),
                        row.join,
                        Some(cells),
                    );
                    offset += len.max(1);
                };
                if width == self.original_width {
                    rows.iter().for_each(paint);
                    return;
                }
                for group in rows.chunk_by(|_, row| row.join == Join::Adjacent) {
                    let head = &group[0];
                    let text: String = group.iter().map(|row| row.text.as_str()).collect();
                    for row in PromptRow::wrap(
                        &text,
                        width.saturating_sub(GUTTER),
                        head.color,
                        head.first,
                        head.join,
                    ) {
                        paint(&row);
                    }
                }
            }
        }
    }
}

impl Markdown {
    fn layout(&mut self, width: usize) {
        if self.width == width {
            return;
        }
        let doc = &self.document;
        let cols = if doc.reply { reply_cols(width) } else { width };
        let opts = RenderOpts {
            color: doc.color,
            cols,
        };
        let mut text =
            render_markdown_with_links(&doc.source, opts, self.links.then_some(issue_link));
        if doc.reply {
            text.insert_str(0, REPLY_MARKER);
        }
        self.width = width;
        self.lines = text.split('\n').map(str::to_owned).collect();
    }
}
