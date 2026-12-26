//! A published document occupies a stable range of native transcript rows.
//! The reader may lay it out at another width without rewriting that range.
use super::ansi::wrap_row;
use crate::session_history::Document;
use crate::terminal_hyperlink::{issue_link, supports_osc8};
use newt_core::agentic::{render_markdown_with_links, reply_cols, RenderOpts, REPLY_MARKER};

pub(super) struct Published {
    pub start: u64,
    pub count: usize,
    pub original_width: usize,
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
        let mut item = Self {
            start: out.len() as u64,
            count: 0,
            original_width: width,
            document,
            links,
            width: 0,
            lines: Vec::new(),
        };
        item.layout(width);
        item.count = item.lines.len();
        out.extend(item.lines.iter().cloned());
        item
    }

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

    /// Keep the anchor relative to the same occurrence, even when its
    /// physical line count changes. Only oversized tokens need a hard wrap.
    pub fn visit(&mut self, width: usize, mut emit: impl FnMut(usize, Vec<u8>, bool)) {
        self.layout(width);
        let mut offset = 0;
        for line in &self.lines {
            for (n, bytes) in wrap_row(line.as_bytes(), width).into_iter().enumerate() {
                let cells = super::ansi::visible_width(&bytes);
                emit(offset, bytes, n > 0);
                offset += cells.max(1);
            }
        }
    }
}
