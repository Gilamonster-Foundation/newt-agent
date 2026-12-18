//! `newt phantoms` — tally the phantom tool reaches recorded on every turn
//! (`turns.phantom_reaches`): the names models called that are not newt
//! tools, and how newt resolved each. The store has recorded these since
//! #717; this is the first place an operator can read them.

use newt_core::PhantomReachTally;

/// Cap on the resolution column, in display cells; a `correct` reach carries
/// a whole guidance message.
const DETAIL_WIDTH: usize = 72;

/// Render the tally as a table. Pure, so the layout is testable.
fn render(rows: &[PhantomReachTally]) -> String {
    use newt_core::markup::table::{render_table, Align, Column};
    if rows.is_empty() {
        return "No phantom tool reaches recorded.\n".to_string();
    }
    let columns = [
        Column::new("count").align(Align::Right),
        Column::new("convs").align(Align::Right),
        Column::new("called"),
        Column::new("resolved as").max_width(DETAIL_WIDTH),
    ];
    let data: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            let resolved = if r.detail.is_empty() {
                r.kind.clone()
            } else {
                format!("{}: {}", r.kind, r.detail)
            };
            vec![
                r.count.to_string(),
                r.conversations.to_string(),
                r.name_as_called.clone(),
                resolved,
            ]
        })
        .collect();
    render_table(&columns, &data)
}

pub fn run() -> anyhow::Result<()> {
    // The tally spans every workspace, so the workspace the store is opened
    // on only has to exist; the prune cap applies to creation, never reads.
    let store = newt_core::ConversationStore::new(
        newt_tui::conversation_root_dir(),
        std::env::current_dir()?,
        0,
    )?;
    print!("{}", render(&store.phantom_reach_tally()?));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        name: &str,
        kind: &str,
        detail: &str,
        count: i64,
        conversations: i64,
    ) -> PhantomReachTally {
        PhantomReachTally {
            name_as_called: name.into(),
            kind: kind.into(),
            detail: detail.into(),
            count,
            conversations,
        }
    }

    #[test]
    fn render_tallies_as_a_table_and_caps_long_guidance() {
        let long = "x".repeat(200);
        let out = render(&[
            row("git_query", "unknown", "", 3, 2),
            row("bash", "rewrite", "run_command", 1, 1),
            row("edit", "correct", &long, 1, 1),
        ]);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 5, "header, delimiter, three rows: {out}");
        assert!(lines[0].contains("count") && lines[0].contains("resolved as"));
        assert!(lines[2].contains("| git_query |") && lines[2].contains("unknown"));
        assert!(lines[3].contains("rewrite: run_command"), "{out}");
        assert!(lines[4].contains("correct: xxx") && lines[4].contains('…'));
        assert!(!lines[4].contains(&long), "long guidance is capped: {out}");
    }

    #[test]
    fn render_says_so_when_nothing_is_recorded() {
        assert_eq!(render(&[]), "No phantom tool reaches recorded.\n");
    }
}
