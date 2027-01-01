use super::*;

fn large_rust() -> String {
    format!(
        "fn first() {{\n{} }}\nfn target() {{\n    target_body();\n}}\n",
        "    // padding\n".repeat(2100)
    )
}

/// #2745: the second plain read must expose definitions beyond page one.
#[test]
#[cfg(feature = "ast")]
fn repeated_plain_read_maps_the_whole_file() {
    let source = large_rust();
    let mut history = ReadHistory::default();
    let first = history.read("large.rs", &source, None, None, None, false);
    assert!(first.starts_with("fn first()"));
    assert!(!first.contains("fn target()"));
    let map = history.read("large.rs", &source, None, None, None, false);
    assert!(map.contains("Whole-file outline"), "{map}");
    assert!(map.contains("1-2102") && map.contains("2103-2105"), "{map}");
    assert!(
        map.contains("offset=2103") && map.contains("fn target()"),
        "{map}"
    );
    assert!(map.contains("Pages already served: 1-2000"), "{map}");
}

/// A third identical plain read is served the first unread page, not the map
/// again: the map names the offset once, and the repeat delivers it.
#[test]
#[cfg(feature = "ast")]
fn a_third_plain_read_advances_past_the_map() {
    let source = large_rust();
    let mut history = ReadHistory::default();
    history.read("large.rs", &source, None, None, None, false);
    let map = history.read("large.rs", &source, None, None, None, false);
    assert!(map.contains("Whole-file outline"), "{map}");
    let third = history.read("large.rs", &source, None, None, None, false);
    assert!(
        !third.contains("Whole-file outline"),
        "the map was served twice: {third}"
    );
    assert!(
        third.contains("fn target()") && !third.starts_with("fn first()"),
        "the repeat must deliver the first unread page: {third}"
    );
    // And a fourth, with every page now served, says so rather than looping.
    let fourth = history.read("large.rs", &source, None, None, None, false);
    assert!(
        fourth.starts_with("All file pages already served this turn"),
        "{fourth}"
    );
}

/// #2745: explicit requests remain byte-for-byte the existing paging output.
#[test]
fn explicit_offset_and_small_file_are_unchanged() {
    let source = large_rust();
    let mut history = ReadHistory::default();
    history.read("large.rs", &source, None, None, None, false);
    let explicit = history.read("large.rs", &source, Some(2103), None, None, false);
    assert_eq!(
        explicit,
        super::super::output_budget::read_file_page(
            "large.rs",
            &source,
            Some(2103),
            None,
            None,
            false
        )
    );
    for _ in 0..3 {
        assert_eq!(
            history.read("small.rs", "fn small() {}\n", None, None, None, false),
            "fn small() {}\n"
        );
    }
}

/// #2745: unsupported languages advance using the existing page cursor.
#[test]
fn repeated_non_rust_read_advances() {
    let source = (1..=2105)
        .map(|n| format!("line {n}\n"))
        .collect::<String>();
    let mut history = ReadHistory::default();
    history.read("large.txt", &source, None, None, None, false);
    let second = history.read("large.txt", &source, None, None, None, false);
    assert!(second.starts_with("line 2001\n"), "{second}");
}

/// #2745: history is scoped to both content and turn, not just the locator.
#[test]
fn changed_content_and_new_turn_start_at_page_one() {
    let source = large_rust();
    let mut history = ReadHistory::default();
    let first = history.read("large.rs", &source, None, None, None, false);
    history.read("large.rs", &source, None, None, None, false);
    let changed = source.replace("fn first", "fn changed");
    assert!(history
        .read("large.rs", &changed, None, None, None, false)
        .starts_with("fn changed"));
    assert_eq!(
        ReadHistory::default().read("large.rs", &source, None, None, None, false),
        first
    );
}

/// #2745: continuation uses character positions, not byte or line guesses.
#[test]
fn non_rust_mid_line_continuation_does_not_lose_unicode() {
    let source = format!("{}{}", "α".repeat(15000), "β".repeat(15000));
    let mut history = ReadHistory::default();
    let first = history.read("long.txt", &source, None, None, None, false);
    let cursor = crate::prune::read_page_continuation(&first, "long.txt", 1, 0).unwrap();
    let second = history.read("long.txt", &source, None, None, None, false);
    assert_eq!(
        second,
        super::super::output_budget::read_file_page(
            "long.txt",
            &source,
            Some(cursor.0),
            None,
            Some(cursor.1),
            false
        )
    );
    assert!(second.starts_with('β'));
    assert!(history
        .read("long.txt", &source, None, None, None, false)
        .starts_with("All file pages"));
}

/// #2745: explicit reads count as served, but do not claim the gaps were read.
#[test]
#[cfg(feature = "ast")]
fn map_reports_explicit_pages_without_marking_gaps_served() {
    let source = large_rust();
    let mut history = ReadHistory::default();
    history.read("large.rs", &source, Some(2103), None, None, false);
    let first = history.read("large.rs", &source, None, None, None, false);
    assert!(
        first.starts_with("fn first()"),
        "first plain read is unchanged"
    );
    let map = history.read("large.rs", &source, None, None, None, false);
    assert!(
        map.contains("Pages already served: 1-2000, 2103-2105"),
        "{map}"
    );
}

/// #2745: an oversized index remains bounded and represents the file's tail.
#[test]
#[cfg(feature = "ast")]
fn large_outline_fits_the_page_and_spill_budgets() {
    let source = (0..2000)
        .map(|i| format!("fn item_{i:04}() {{\n    // {}\n}}\n", "body".repeat(20)))
        .collect::<String>();
    for offload in [false, true] {
        let mut history = ReadHistory::default();
        history.read("many.rs", &source, None, None, None, offload);
        let map = history.read("many.rs", &source, None, None, None, offload);
        let budget = super::super::output_budget::cap_estimator()
            .chars_for_tokens(super::super::output_budget::read_page_tokens(offload));
        assert!(map.len() <= budget, "{} > {budget}", map.len());
        assert!(map.contains("Sampled index: 2000 top-level items"));
        assert!(map.contains("fn item_0000()") && map.contains("fn item_1999()"));
        assert!(map.contains("offset=5998"));
    }
}

/// #2745: builds without AST still make progress through plain Rust reads.
#[test]
#[cfg(not(feature = "ast"))]
fn rust_without_ast_advances_instead_of_repeating() {
    let source = large_rust();
    let mut history = ReadHistory::default();
    history.read("large.rs", &source, None, None, None, false);
    let second = history.read("large.rs", &source, None, None, None, false);
    assert!(second.contains("fn target()"));
    assert!(!second.starts_with("fn first()"));
}

/// Real-resource proof grounding the pure history tests: the actual dispatch
/// shares history but still authorizes every call before exposing a map (#2745).
#[tokio::test]
#[cfg(feature = "ast")]
#[ignore = "real filesystem dispatch proof; run explicitly"]
async fn native_dispatch_maps_only_authorized_reads() {
    use crate::agentic::{
        tools::{execute_tool_with_collaborators, ToolCollaborators},
        NoMcp,
    };
    use newt_policy::caveats::{Caveats, Scope};
    let _settings = crate::test_guard::GlobalSettingsGuard::acquire();
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("large.rs"), large_rust()).unwrap();
    let mut history = ReadHistory::default();
    for (allowed, expected) in [
        (true, "fn first()"),
        (false, "denied"),
        (true, "Whole-file outline"),
    ] {
        let caveats = Caveats {
            fs_read: if allowed { Scope::All } else { Scope::none() },
            exec: Scope::none(),
            net: Scope::none(),
            fs_write: Scope::none(),
            ..Caveats::top()
        };
        let result = execute_tool_with_collaborators(
            "read_file",
            &serde_json::json!({"path": "large.rs"}),
            ws.path().to_str().unwrap(),
            false,
            20,
            &caveats,
            &mut NoMcp,
            ToolCollaborators {
                read_history: Some(&mut history),
                ..Default::default()
            },
            false,
            crate::agentic::prompt_intake::PromptDisposition::Act,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(result.contains(expected), "{result}");
        if !allowed {
            assert!(!result.contains("Whole-file outline"));
        }
    }
}

/// A file shaped like the one in #1761: long enough that a plain read is cut
/// by the char cap, with a blank line where an explicit page ends.
fn blank_line_ending_page_file() -> String {
    (1..=731)
        .map(|n| {
            if n % 10 == 9 {
                "\n".to_owned()
            } else {
                format!("    let value_{n:03} = compute_the_value_for_line({n:03}); // pad\n")
            }
        })
        .collect()
}

/// #1761 slice A: the argument shapes from the session ledger, in order. Read
/// 5 (`offset=10 limit=140`) ends on a blank line; its own footer was rejected,
/// so the history marked the whole file served and the next plain read said
/// "All file pages already served" while lines past the first page were never
/// shown.
#[test]
fn a_page_ending_on_a_blank_line_does_not_mark_the_file_served() {
    let source = blank_line_ending_page_file();
    assert_eq!(source.lines().nth(148), Some(""), "line 149 must be blank");
    let path = "notes.txt";
    let mut history = ReadHistory::default();
    let first = history.read(path, &source, None, None, None, true);
    assert!(first.contains("payload truncated"), "{first}");
    for (offset, limit) in [(10, 70), (80, 100), (10, 60), (10, 140)] {
        history.read(path, &source, Some(offset), Some(limit), None, true);
    }
    let next = history.read(path, &source, None, Some(100), None, true);
    assert!(!next.starts_with("All file pages"), "{next}");
    let unread = crate::prune::read_page_continuation(&first, path, 1, 0)
        .unwrap()
        .0;
    assert!(
        next.starts_with(&format!("    let value_{unread:03}")),
        "{next}"
    );
}

/// #1761 slice A: when every line has been served, the reply names the size,
/// the served ranges, and an exact call to reread a span.
#[test]
fn all_served_reply_names_the_ranges_and_a_reread_call() {
    let source = (1..=2105)
        .map(|n| format!("line {n}\n"))
        .collect::<String>();
    let mut history = ReadHistory::default();
    history.read("large.txt", &source, None, None, None, false);
    history.read("large.txt", &source, None, None, None, false);
    let done = history.read("large.txt", &source, None, None, None, false);
    assert!(
        done.starts_with("All file pages already served this turn"),
        "{done}"
    );
    assert!(
        done.contains("2105 lines") && done.contains("1-2105"),
        "{done}"
    );
    assert!(done.contains("offset=1 limit=200"), "{done}");
    assert!(
        !done.contains("line 1\n"),
        "a bare repeat must not hand back page 1"
    );
}

/// #1761 review: a map is rendered for a page that was served whole, which
/// needs only `cost <= tokens`, so `tokens` may be below the loop's reserve.
/// The map's room-cut loop must still end (it once truncated forever toward a
/// target below the cost of an empty message).
#[test]
#[cfg(feature = "ast")]
fn map_render_ends_when_the_room_is_below_the_reserve() {
    let source = large_rust();
    let budget = super::super::output_budget::PageBudget {
        tool_offload: false,
        room: Some(super::super::output_budget::ReadRoom {
            tokens: 40,
            next_step: 40,
            reserve: 1_000,
            whole: 0,
            estimation: crate::tokens::TokenEstimation::default(),
        }),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(file_map::render("big.rs", &source, &[], budget)));
    let map = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("render must return, not loop forever");
    assert!(
        map.is_none_or(|m| budget.fits(&m)),
        "a cut map leaves the reserve free"
    );
}

fn counted_room() -> super::super::output_budget::PageBudget {
    super::super::output_budget::PageBudget {
        tool_offload: false,
        room: Some(super::super::ReadRoom {
            tokens: 5000,
            reserve: 0,
            whole: 0,
            next_step: 5000,
            estimation: Default::default(),
        }),
    }
}

/// #1761. A page declined by the exact count must not advance the cursor
/// beyond its shorter replacement. Other ranges already seen stay served.
#[test]
fn a_counted_retry_replaces_only_the_unsent_span() {
    let mut history = ReadHistory::default();
    let source = (1..=500)
        .map(|n| format!("line {n:04} content\n"))
        .collect::<String>();
    let path = "input.txt";
    history.read(path, &source, Some(490), None, None, false);
    history.expect_count(Some("read-1"));
    let offered = history.read(path, &source, None, None, None, counted_room());
    let mut messages = [
        serde_json::json!({"role":"tool","tool_call_id":"read-1","content":offered}),
        serde_json::json!({"role":"user","content":"Follow the instruction."}),
    ];
    assert!(history.narrow_counted_page(&mut messages, None));
    let page = messages[0]["content"].as_str().unwrap();
    assert!(page.len() < offered.len());
    let next = crate::prune::read_page_continuation(page, path, 1, 0).unwrap();
    assert_eq!(
        history.files[path].served,
        [(1, 0)..next, (490, 0)..(501, 0)]
    );
    assert_eq!(messages[1]["content"], "Follow the instruction.");
    assert!(!history.narrow_counted_page(&mut messages, None));
}

/// #1761. A page after disclosure filtering, a differently identified call,
/// or another tool cannot be replaced from the pending source.
#[test]
fn a_counted_retry_preserves_changed_or_unrelated_output() {
    let source = "x".repeat(8_000);
    for (id, changed) in [("other", false), ("call", true)] {
        let mut history = ReadHistory::default();
        history.expect_count(Some("call"));
        let text = history.read("input", &source, None, None, None, counted_room());
        assert!(
            history.smaller.is_some(),
            "the long line needs a char_offset page"
        );
        let body = if changed { "withheld" } else { text.as_str() };
        let mut messages = [serde_json::json!({"role":"tool","tool_call_id":id,"content":body})];
        assert!(!history.narrow_counted_page(&mut messages, None));
        assert_eq!(messages[0]["content"], body);
    }
}

/// #4007: the first no-room notice may say "read again in your next step".
/// Said twice in a row for one path it makes a loop, so the second one says
/// reading again will not help. A served page in between starts over.
#[test]
fn a_no_room_notice_does_not_ask_for_the_same_read_twice() {
    use super::super::output_budget::{PageBudget, ReadRoom};
    let source: String = (1..=5_000)
        .map(|n| format!("L{n:04} the quick brown fox\n"))
        .collect();
    let room = |tokens, next_step| PageBudget {
        tool_offload: false,
        room: Some(ReadRoom {
            tokens,
            next_step,
            reserve: 0,
            whole: 0,
            estimation: crate::tokens::TokenEstimation::default(),
        }),
    };
    let tight = room(40, 2_040);
    let mut history = ReadHistory::default();

    let first = history.read("big.txt", &source, Some(1), None, None, tight);
    assert!(first.contains("again in your next step"), "{first}");

    let second = history.read("big.txt", &source, Some(1), None, None, tight);
    assert!(
        second.contains("reading again will not change that"),
        "{second}"
    );
    assert!(!second.contains("again in your next step"), "{second}");

    // A page served in between starts over.
    let page = history.read("big.txt", &source, Some(1), None, None, room(8_000, 8_000));
    assert!(page.contains("L0001"), "{page}");
    let again = history.read("big.txt", &source, Some(1), None, None, tight);
    assert!(again.contains("again in your next step"), "{again}");
}
