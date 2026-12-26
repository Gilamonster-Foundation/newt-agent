use super::*;

/// The narrator + list-item printers write to stdout (hard to capture here),
/// so this just exercises every branch — color/no-color × active/inactive ×
/// verbose — to keep them from rotting and to cover them for the gate.
#[test]
fn printers_cover_every_branch_without_panicking() {
    for color in [true, false] {
        for verbose in [true, false] {
            print_newt("narrator line", color, verbose);
        }
        print_list_item("name · ollama · model @ url", true, color);
        print_list_item("name · ollama · model @ url", false, color);
        print_harness_notice(
            "over budget — dispatching and letting the backend decide",
            color,
        );
    }
}

/// #291. Terminal control bytes from a tool cannot become narrator or tool UI.
#[test]
fn model_control_bytes_are_inert_in_narration_and_tool_headers() {
    let field = "résumé\u{1b}\u{7}\r\u{9b}末";
    let mut bytes = Vec::new();
    ToolDisplay::new(&mut bytes, false, 150, 3, false).call(field, field);
    let header = String::from_utf8(bytes).unwrap();
    for text in [
        header,
        newt_line(field, true, false),
        newt_line(field, false, true),
    ] {
        assert!(
            !text.trim_end_matches('\n').chars().any(char::is_control),
            "{text:?}"
        );
        assert!(text.contains("résumé") && text.contains('末'));
        assert!(
            text.contains("<U+000D>"),
            "Show where the control appeared: {text:?}"
        );
    }
}

/// #291. A refusal may contain a path supplied by the caller. Preserve
/// intentional result rows, without letting the path redraw the terminal.
#[test]
fn model_control_bytes_are_visible_in_denials_without_changing_input() {
    let denied = "capability denied: a\r\u{1b}\u{7}b\nKeep the next row";
    let mut display = ToolDisplay::new(Vec::new(), false, 150, 0, false);
    display.result(denied);
    let text = String::from_utf8(display.into_inner()).unwrap();
    assert!(text.contains("a<U+000D><U+001B><U+0007>b"), "{text:?}");
    assert!(text.contains("Keep the next row"));
    assert!(!text.contains('\r'));
    assert!(denied.contains('\r'));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:48 EST | Date: 2026-12-25
