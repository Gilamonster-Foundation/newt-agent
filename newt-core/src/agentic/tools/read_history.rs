//! Turn-local navigation for repeated unpositioned file reads (#2745).

use content_addressable::RawContentId;
use std::collections::HashMap;
use std::ops::Range;

mod file_map;

type Cursor = (usize, usize);

/// A served range as the model would ask for it again.
fn span(range: &Range<Cursor>) -> String {
    if range.start.1 == 0 && range.end.1 == 0 {
        format!("{}-{}", range.start.0, range.end.0 - 1)
    } else {
        format!(
            "{}:{}..{}:{} (line:char, end exclusive)",
            range.start.0, range.start.1, range.end.0, range.end.1
        )
    }
}

struct FileRead {
    content_id: RawContentId,
    plain_read: bool,
    /// The whole-file map was served once for this content. A later plain
    /// repeat advances to the first unread page instead of serving the map
    /// again: measured on 2026-10-07, a model that never passed the offset the
    /// map named re-read the same file seven times after a failed edit, got
    /// seven identical maps, and spent its last round-cap grace window on
    /// them. The page it was pointed at is what the repeat delivers now.
    map_served: bool,
    served: Vec<Range<Cursor>>,
}

impl FileRead {
    fn record(&mut self, range: Range<Cursor>) {
        if range.start >= range.end {
            return;
        }
        self.served.push(range);
        self.served.sort_by_key(|r| r.start);
        let mut merged: Vec<Range<Cursor>> = Vec::new();
        for range in self.served.drain(..) {
            if let Some(last) = merged.last_mut().filter(|last| last.end >= range.start) {
                last.end = last.end.max(range.end);
            } else {
                merged.push(range);
            }
        }
        self.served = merged;
    }

    fn next_unread(&self) -> Cursor {
        self.served
            .first()
            .filter(|r| r.start == (1, 0))
            .map_or((1, 0), |r| r.end)
    }
}

/// Owned by a single turn; no global cache and no filesystem reads. Identity
/// comes from the exact authorized bytes used to produce the page/map.
#[derive(Default)]
pub(crate) struct ReadHistory(HashMap<String, FileRead>);

impl ReadHistory {
    pub(crate) fn read(
        &mut self,
        path: &str,
        contents: &str,
        offset: Option<usize>,
        limit: Option<usize>,
        char_offset: Option<usize>,
        budget: impl Into<super::output_budget::PageBudget>,
    ) -> String {
        use super::output_budget::fit_read_page;
        let budget = budget.into();
        let content_id = RawContentId::from_content(contents.as_bytes());
        let state = self.0.entry(path.to_owned()).or_insert_with(|| FileRead {
            content_id,
            plain_read: false,
            map_served: false,
            served: Vec::new(),
        });
        if state.content_id != content_id {
            *state = FileRead {
                content_id,
                plain_read: false,
                map_served: false,
                served: Vec::new(),
            };
        }
        let plain = offset.is_none() && char_offset.is_none();
        let mut start = (
            offset.filter(|&n| n > 0).unwrap_or(1),
            char_offset.unwrap_or(0),
        );
        let eof = (contents.lines().count() + 1, 0);
        // #1761: a page the request cannot carry is a notice, never served source.
        let mut page = match fit_read_page(path, contents, offset, limit, char_offset, budget) {
            Ok(page) => page,
            Err(notice) => return notice,
        };
        let mut next = crate::prune::read_page_continuation(&page, path, start.0, start.1);
        if plain && state.plain_read && next.is_some() {
            if !state.map_served {
                if let Some(map) = file_map::render(path, contents, &state.served, budget) {
                    state.map_served = true;
                    return map;
                }
            }
            start = state.next_unread();
            if start >= eof {
                let served: Vec<String> = state.served.iter().map(span).collect();
                return format!(
                    "All file pages already served this turn: {path} has {} lines, and lines {} \
                     were served. To reread a span, call read_file with path=\"{path}\" \
                     offset=1 limit=200, changing offset and limit to the span you need.",
                    eof.0 - 1,
                    served.join(", ")
                );
            }
            page = match fit_read_page(path, contents, Some(start.0), limit, Some(start.1), budget)
            {
                Ok(page) => page,
                Err(notice) => return notice,
            };
            next = crate::prune::read_page_continuation(&page, path, start.0, start.1);
        }
        state.plain_read |= plain;
        // Out-of-range requests are messages, not evidence of served source.
        if start < eof
            && (start.1 == 0
                || contents
                    .lines()
                    .nth(start.0 - 1)
                    .is_some_and(|line| start.1 < line.chars().count()))
        {
            state.record(start..next.unwrap_or(eof));
        }
        page
    }
}

#[cfg(test)]
mod tests;
