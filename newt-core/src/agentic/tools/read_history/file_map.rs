//! Bounded whole-file navigation, using the existing Rust parser.

use super::{Cursor, Range};

pub(super) fn render(
    path: &str,
    contents: &str,
    served: &[Range<Cursor>],
    budget: super::super::output_budget::PageBudget,
) -> Option<String> {
    #[cfg(feature = "ast")]
    {
        if std::path::Path::new(path).extension()?.to_str()? != "rs" {
            return None;
        }
        let entries = crate::ast_outline::whole_file_outline(contents)?;
        if entries.is_empty() {
            return None;
        }
        // #1761: the map is sized like the page it stands in for.
        let page_budget = budget;
        let tokens = page_budget.tokens();
        let budget = if tokens == 0 {
            usize::MAX
        } else {
            super::super::output_budget::cap_estimator().chars_for_tokens(tokens)
        };
        let mut heading = format!("Whole-file outline ({} lines). Read this path with the offset shown.\nPages already served: ", contents.lines().count());
        for (i, range) in served.iter().enumerate() {
            let span = super::span(range);
            if heading.len() + span.len() + 80 > budget / 2 {
                heading.push_str(&format!("; {} more served ranges", served.len() - i));
                break;
            }
            if i > 0 {
                heading.push_str(", ");
            }
            heading.push_str(&span);
        }
        heading.push('\n');
        // Sample across the WHOLE file when its item index cannot fit; never
        // emit just its head and pretend the remaining definitions don't exist.
        let mut stride = 1;
        let mut cut = false;
        loop {
            let mut map = heading.clone();
            if stride > 1 {
                map.push_str(&format!("Sampled index: {} top-level items; omitted items remain accessible with explicit offsets.\n", entries.len()));
            }
            for (i, entry) in entries.iter().enumerate() {
                if i % stride != 0 && i + 1 != entries.len() {
                    continue;
                }
                let header: String = entry.header.chars().take(120).collect();
                map.push_str(&format!(
                    "{}-{}\toffset={}\t{}\n",
                    entry.start_line, entry.end_line, entry.start_line, header
                ));
            }
            // #1761: today's map is served whole when it fits the room; a
            // map that has to be cut must fit with the loop's reserve.
            if map.len() <= budget {
                if (!cut && page_budget.fits(&map)) || page_budget.fits_cut(&map) {
                    return Some(map);
                }
                cut = true;
            }
            if stride >= entries.len() {
                // Tiny operator budgets may not fit even two index entries.
                let mut end = budget.min(map.len());
                while !map.is_char_boundary(end) {
                    end -= 1;
                }
                map.truncate(end);
                // #1761: cut to the page budget only, the map is today's and
                // is served when it fits the room. Cut further for room only
                // to fit with the loop's reserve, and stop at empty: a target
                // below the cost of an empty message is never met.
                if cut || !page_budget.fits(&map) {
                    while !map.is_empty() && !page_budget.fits_cut(&map) {
                        let mut end = map.len() * 9 / 10;
                        while !map.is_char_boundary(end) {
                            end -= 1;
                        }
                        map.truncate(end);
                    }
                }
                return (!map.is_empty()).then_some(map);
            }
            stride = stride.saturating_mul(2);
        }
    }
    #[cfg(not(feature = "ast"))]
    {
        let _ = (path, contents, served, budget);
        None
    }
}
