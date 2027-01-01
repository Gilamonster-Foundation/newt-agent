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

/// Use the same pager, including its continuation validation. Both the line
/// span and byte cost are reduced so even a single long line can make progress.
fn narrower_page(
    path: &str,
    contents: &str,
    offered: &str,
    span: Range<Cursor>,
    budget: super::output_budget::PageBudget,
) -> Option<(String, Cursor)> {
    let room = budget.room?;
    let tokens = room.cost(offered) / 2;
    if tokens <= super::ReadRoom::notice_bound(room.estimation) {
        return None;
    }
    let (line, column) = span.start;
    let limit = span.end.0.saturating_sub(line).div_ceil(2).max(1);
    let smaller = super::output_budget::PageBudget {
        room: Some(super::ReadRoom {
            tokens,
            reserve: 0,
            whole: 0,
            ..room
        }),
        ..budget
    };
    let page = super::output_budget::fit_read_page(
        path,
        contents,
        Some(line),
        Some(limit),
        Some(column),
        smaller,
    )
    .ok()?;
    let next = crate::prune::read_page_continuation(&page, path, line, column)?;
    (next > span.start && next < span.end && page.len() < offered.len()).then_some((page, next))
}

/// #1761. Keep one smaller alternative for a measured request. The normal
/// pager creates it from the same authorized bytes while they are in hand.
/// We retain neither a second full file nor a pathname to reopen on retry.
struct SmallerPage {
    call_id: String,
    path: String,
    offered: RawContentId,
    page: String,
    previous: Vec<Range<Cursor>>,
    span: Range<Cursor>,
}

/// Owned by a single turn; no global cache and no filesystem reads. Identity
/// comes from the exact authorized bytes used to produce the page/map.
#[derive(Default)]
pub(crate) struct ReadHistory {
    files: HashMap<String, FileRead>,
    counted_call: Option<String>,
    smaller: Option<Box<SmallerPage>>,
    /// #4007: the path whose last read came back as a no-room notice.
    no_room: Option<String>,
}

impl ReadHistory {
    /// Only the newest read can be retried. A response, another tool or a
    /// different turn retires the pending page.
    pub(crate) fn expect_count(&mut self, id: Option<&str>) {
        self.smaller = None;
        self.counted_call = id.map(str::to_owned);
    }

    /// A provider measured the pending request over budget. An altered,
    /// redacted or already replaced result must never be reconstructed here.
    pub(crate) fn narrow_counted_page(
        &mut self,
        messages: &mut [serde_json::Value],
        disclosure: Option<&crate::ocap::DisclosureFilter>,
    ) -> bool {
        let Some(smaller) = self.smaller.take() else {
            return false;
        };
        let Some(tool) = messages.iter_mut().rev().find(|m| m["role"] == "tool") else {
            return false;
        };
        let Some(text) = tool["content"].as_str() else {
            return false;
        };
        if tool["tool_call_id"] != smaller.call_id
            || smaller.offered != RawContentId::from_content(text.as_bytes())
            || disclosure.is_some_and(|d| d.leaks(&smaller.page))
            || crate::redact::redact_secrets(&smaller.page) != smaller.page
        {
            return false;
        }
        let Some(state) = self.files.get_mut(&smaller.path) else {
            return false;
        };
        state.served = smaller.previous;
        state.record(smaller.span);
        tool["content"] = serde_json::Value::String(smaller.page);
        true
    }

    pub(crate) fn read(
        &mut self,
        path: &str,
        contents: &str,
        offset: Option<usize>,
        limit: Option<usize>,
        char_offset: Option<usize>,
        budget: impl Into<super::output_budget::PageBudget>,
    ) -> String {
        let budget = budget.into();
        match self.read_page(path, contents, offset, limit, char_offset, budget) {
            Ok(reply) => {
                self.no_room = None;
                reply
            }
            // #4007: a second no-room read of this path in a row. Do not ask
            // for the same read again.
            Err(_) if self.no_room.as_deref() == Some(path) => budget.no_retry_notice(path),
            Err(notice) => {
                self.no_room = Some(path.to_owned());
                notice
            }
        }
    }

    pub(crate) fn read_page(
        &mut self,
        path: &str,
        contents: &str,
        offset: Option<usize>,
        limit: Option<usize>,
        char_offset: Option<usize>,
        budget: super::output_budget::PageBudget,
    ) -> Result<String, String> {
        use super::output_budget::fit_read_page;
        let content_id = RawContentId::from_content(contents.as_bytes());
        let state = self
            .files
            .entry(path.to_owned())
            .or_insert_with(|| FileRead {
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
        let mut page = fit_read_page(path, contents, offset, limit, char_offset, budget)?;
        let mut next = crate::prune::read_page_continuation(&page, path, start.0, start.1);
        if plain && state.plain_read && next.is_some() {
            if !state.map_served {
                if let Some(map) = file_map::render(path, contents, &state.served, budget) {
                    state.map_served = true;
                    return Ok(map);
                }
            }
            start = state.next_unread();
            if start >= eof {
                let served: Vec<String> = state.served.iter().map(span).collect();
                return Ok(format!(
                    "All file pages already served this turn: {path} has {} lines, and lines {} \
                     were served. To reread a span, call read_file with path=\"{path}\" \
                     offset=1 limit=200, changing offset and limit to the span you need.",
                    eof.0 - 1,
                    served.join(", ")
                ));
            }
            page = fit_read_page(path, contents, Some(start.0), limit, Some(start.1), budget)?;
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
            let end = next.unwrap_or(eof);
            if let Some(call_id) = self.counted_call.take() {
                self.smaller = narrower_page(path, contents, &page, start..end, budget).map(
                    |(shorter, to)| {
                        Box::new(SmallerPage {
                            call_id,
                            path: path.to_owned(),
                            offered: RawContentId::from_content(page.as_bytes()),
                            page: shorter,
                            previous: state.served.clone(),
                            span: start..to,
                        })
                    },
                );
            }
            state.record(start..end);
        }
        Ok(page)
    }
}

#[cfg(test)]
mod tests;
