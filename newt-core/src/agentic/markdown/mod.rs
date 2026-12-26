//! Markdown → ANSI rendering for assistant chat output (Step 25.1, #568).
//!
//! newt's chat surface is a **plain scroller** (`docs/decisions/plain_scroller_tui.md`):
//! no alternate screen, no widgets, no repainting already-scrolled lines. So we
//! parse Markdown with `pulldown-cmark` and render it ourselves to styled,
//! word-wrapped **scrolled lines** on `crossterm` SGR codes — never a ratatui
//! surface. Color is auto-gated by the caller; with color off this is a
//! byte-for-byte passthrough (and under `--no-default-features` the whole
//! renderer is replaced by a passthrough shim, so the headless wyvern tier
//! carries no markdown dependencies).
//!
//! Renders inline emphasis, headings, lists (bullet/ordered/task), blockquotes,
//! thematic breaks, fenced code (dim by default; syntect-highlighted under the
//! optional `markdown-syntect` feature, 25.6), and GFM tables (box-drawing,
//! width-fit). Block-aware streaming is in `stream.rs` (25.3); the config +
//! `/markdown` toggle (25.4) lives in newt-tui; the wyvern source-tidy is
//! `agentic::tidy_markdown_tables` (25.5).

mod emitter;
mod inline;
mod stream;
mod syntect;
mod table;
mod width;

pub use stream::MarkdownStreamWriter;

use emitter::Emitter;

/// Rendering inputs. `cols` is injected by the caller (the TUI passes
/// `term_cols()`); the renderer never probes the terminal itself, keeping it
/// pure and deterministic for the mocked unit tier.
#[derive(Debug, Clone, Copy)]
pub struct RenderOpts {
    /// Render styled ANSI when `true`; raw passthrough when `false`.
    pub color: bool,
    /// Wrap width in display columns.
    pub cols: usize,
}

/// Render a complete Markdown document to a styled ANSI string (no trailing
/// newline — the caller owns the final line break). With `color == false` the
/// source is returned verbatim.
pub fn render_markdown(src: &str, opts: RenderOpts) -> String {
    render_markdown_with_links(src, opts, None)
}

/// Supply zero-width delimiters for a verified label and destination.
/// Returning None keeps the copyable URL in the rendered text.
pub type LinkRenderer = fn(&str, &str) -> Option<(String, String)>;

/// Render a whole document, fitting links by their visible label before
/// table layout. Only a terminal owner can opt into its own link protocol.
pub fn render_markdown_with_links(
    src: &str,
    opts: RenderOpts,
    renderer: Option<LinkRenderer>,
) -> String {
    if !opts.color {
        return src.to_string();
    }
    let parser = crate::markup::dialect::parse(src);
    let mut em = Emitter::new(opts.cols);
    em.link_renderer = renderer;
    for ev in parser {
        em.handle(ev);
    }
    em.finish()
}

#[cfg(test)]
mod tests {
    use super::{render_markdown, RenderOpts};

    // SGR fragments, mirrored from inline.rs so expectations read clearly.
    const BOLD: &str = "\x1b[1m";
    const ITALIC: &str = "\x1b[3m";
    const UNDER: &str = "\x1b[4m";
    const STRIKE: &str = "\x1b[9m";
    const RESET: &str = "\x1b[0m";
    const HEADING: &str = "\x1b[38;5;12m";
    const BODY: &str = "\x1b[38;5;7m";
    const CODE: &str = "\x1b[38;5;15m";
    const FADE: &str = "\x1b[38;5;8m";

    /// **A1 dialect pins (#1825, epic #1803 bullet 3).** The canonical
    /// dialect's normalization rules, asserted rather than merely described
    /// in `markup::dialect`'s docs: raw HTML is literal text (a scroller has
    /// no DOM and executes nothing), soft breaks fold to a space per
    /// CommonMark, fenced code is never interpreted, and an unknown fence
    /// info string falls back to plain code presentation — visibly, per ADR
    /// law 5. These are today's behavior, frozen so a later slice changing
    /// them must do so deliberately.
    #[test]
    fn raw_html_renders_as_literal_text_never_a_dom() {
        let out = r("before <b>not bold</b> after");
        assert!(
            out.contains("<b>") && out.contains("</b>"),
            "raw HTML must survive as literal text: {out:?}"
        );
        assert!(
            !out.contains(&format!("{BOLD}not bold")),
            "raw HTML must not be interpreted as styling: {out:?}"
        );
        // A script tag is text like any other markup — nothing executes and
        // nothing is silently dropped on the plain surface.
        assert!(r("<script>alert(1)</script>").contains("<script>"));
    }

    #[test]
    fn soft_breaks_fold_and_hard_breaks_do_not() {
        // CommonMark soft break: one paragraph, joined by a space.
        let soft = r("alpha\nbravo");
        assert!(soft.contains("alpha bravo"), "soft break folds: {soft:?}");
        // Two trailing spaces are a hard break: the line is kept.
        let hard = r("alpha  \nbravo");
        assert!(
            !hard.contains("alpha bravo"),
            "a hard break must not fold: {hard:?}"
        );
    }

    #[test]
    fn fenced_code_is_never_interpreted_and_unknown_infos_fall_back_visibly() {
        // Markdown syntax inside a fence stays source, unstyled as markup.
        let fenced = r("```\n**not bold** <b>not html</b>\n```");
        assert!(
            fenced.contains("**not bold**") && fenced.contains("<b>not html</b>"),
            "fenced code is literal: {fenced:?}"
        );
        // An unknown info string is presented as ordinary code, and its
        // content is still visible — never swallowed by an extension guess.
        let unknown = r("```wingdings-9000\nplain content\n```");
        assert!(
            unknown.contains("plain content"),
            "unknown fence info must fall back visibly: {unknown:?}"
        );
    }

    fn r(src: &str) -> String {
        render_markdown(
            src,
            RenderOpts {
                color: true,
                cols: 80,
            },
        )
    }
    fn rw(src: &str, cols: usize) -> String {
        render_markdown(src, RenderOpts { color: true, cols })
    }

    #[test]
    fn plain_text_uses_agent_role() {
        assert_eq!(r("hello world"), format!("{BODY}hello world{RESET}"));
    }

    #[test]
    fn inline_emphasis_variants() {
        assert_eq!(r("**bold**"), format!("{BOLD}{CODE}bold{RESET}"));
        assert_eq!(r("*it*"), format!("{ITALIC}{BODY}it{RESET}"));
        assert_eq!(r("~~s~~"), format!("{STRIKE}{BODY}s{RESET}"));
        assert_eq!(r("`c`"), format!("{BOLD}{CODE}c{RESET}"));
    }

    #[test]
    fn emphasis_adjacent_to_text_has_no_spurious_space() {
        // The whole reason wrap operates on cells, not words.
        assert_eq!(
            r("un**bold**ed"),
            format!("{BODY}un{RESET}{BOLD}{CODE}bold{RESET}{BODY}ed{RESET}")
        );
    }

    #[test]
    fn heading_is_bold_light_blue() {
        assert_eq!(r("# Title"), format!("{BOLD}{HEADING}Title{RESET}"));
    }

    #[test]
    fn paragraphs_are_separated_by_a_blank_line() {
        assert_eq!(strip(&r("a\n\nb")), "a\n\nb");
    }

    #[test]
    fn greedy_word_wrap_breaks_at_spaces() {
        assert_eq!(strip(&rw("alpha beta gamma", 11)), "alpha beta\ngamma");
    }

    #[test]
    fn wrap_counts_display_width_not_chars() {
        // 日本語 = 6 cols, 語 = 2 cols. At budget 8 they cannot share a line
        // (6+1+2 = 9). A char-count budget would see 3+1+1 = 5 and NOT wrap —
        // so this discriminates display-width awareness from char counting.
        assert_eq!(strip(&rw("日本語 語", 8)), "日本語\n語");
    }

    #[test]
    fn bullet_list_tight() {
        assert_eq!(strip(&r("- one\n- two")), "• one\n• two");
    }

    #[test]
    fn ordered_list_numbers() {
        assert_eq!(strip(&r("1. a\n2. b")), "1. a\n2. b");
    }

    #[test]
    fn task_list_markers() {
        assert_eq!(strip(&r("- [x] done\n- [ ] todo")), "• ✓ done\n• ☐ todo");
    }

    #[test]
    fn nested_list_indents_under_parent() {
        // Two-space marker width → child marker sits at column 2.
        assert_eq!(strip(&r("- a\n  - b")), "• a\n  • b");
    }

    #[test]
    fn blockquote_has_a_dim_bar() {
        assert_eq!(r("> quote"), format!("{FADE}│ {RESET}{BODY}quote{RESET}"));
    }

    // The dim stub; with `markdown-syntect` the block is highlighted instead
    // (see `syntect_highlights_a_rust_code_block`).
    #[cfg(not(feature = "markdown-syntect"))]
    #[test]
    fn fenced_code_is_dim_and_inset_not_reflowed() {
        assert_eq!(
            r("```\nlet x = 1;\n```"),
            format!("  {FADE}let x = 1;{RESET}")
        );
    }

    // Step 25.6: with the feature, a fenced block is syntect-highlighted rather
    // than uniformly dim. Only compiles/runs under `--features markdown-syntect`.
    #[cfg(feature = "markdown-syntect")]
    #[test]
    fn syntect_highlights_a_rust_code_block() {
        let out = r("```rust\nfn main() {}\n```");
        // Color codes interleave tokens, so check content after stripping ANSI.
        assert!(
            strip(&out).contains("fn main"),
            "content preserved: {out:?}"
        );
        // Real per-token colors → 24-bit fg escapes beyond the uniform FADE dim,
        // so it is NOT the plain stub rendering.
        assert!(out.contains("\x1b[38;2;"), "has 24-bit color: {out:?}");
        assert_ne!(
            out,
            format!("  {FADE}fn main() {{}}{RESET}"),
            "not the plain dim stub"
        );
    }

    #[test]
    fn thematic_break_is_a_full_width_rule() {
        assert_eq!(r("---"), format!("{FADE}{}{RESET}", "─".repeat(80)));
    }

    #[test]
    fn link_text_is_underlined_with_dim_url() {
        // The space before the dim URL is a wrap separator (regenerated
        // unstyled), so it sits between the two styled runs.
        assert_eq!(
            r("[text](https://x.io)"),
            format!("{UNDER}{BODY}text{RESET}{FADE} (https://x.io){RESET}")
        );
    }

    #[test]
    fn color_off_is_byte_for_byte_passthrough() {
        for s in [
            "first response paragraph\n\nsecond response paragraph",
            "**x** and `y`",
            "# h\n\n- a\n- b",
            "| a | b |\n| - | - |\n| 1 | 2 |",
            "> quote\n\n```\ncode\n```",
            "",
        ] {
            assert_eq!(
                render_markdown(
                    s,
                    RenderOpts {
                        color: false,
                        cols: 80
                    }
                ),
                s,
                "color-off must return source verbatim"
            );
        }
    }

    #[test]
    fn empty_input_renders_empty() {
        assert_eq!(r(""), "");
    }

    // ---- Step 25.2: GFM tables ----

    /// Strip SGR escape sequences so the box-drawing skeleton can be asserted
    /// independently of the styling.
    fn strip(s: &str) -> String {
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for n in chars.by_ref() {
                    if n == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn table_box_drawing_skeleton() {
        let t = "| a | b |\n|---|---|\n| 1 | 2 |";
        assert_eq!(
            strip(&r(t)),
            "┌───┬───┐\n│ a │ b │\n├───┼───┤\n│ 1 │ 2 │\n└───┴───┘"
        );
    }

    #[test]
    fn table_header_is_bold_borders_are_dim() {
        let out = r("| a |\n|---|\n| 1 |");
        assert!(
            out.contains(&format!("{BOLD}{BODY}a")),
            "header cell must be bold"
        );
        assert!(out.contains(FADE), "borders must be dim");
        // A body cell carries no styling.
        assert!(strip(&out).contains("│ 1 │"));
    }

    #[test]
    fn table_right_alignment_pads_on_the_left() {
        // `:--` would be left, `--:` is right. Column width 2 ("ab"); "x" → " x".
        let t = "| ab |\n|---:|\n| x |";
        assert!(
            strip(&r(t)).contains("│  x │"),
            "right-aligned cell pads left"
        );
    }

    #[test]
    fn table_overflow_word_wraps_and_keeps_borders_aligned() {
        let t = "| k | action |\n|---|---|\n| a | safe cleanup of caches |";
        assert_eq!(
            strip(&rw(t, 18)),
            "┌───┬────────────┐\n\
             │ k │ action     │\n\
             ├───┼────────────┤\n\
             │ a │ safe       │\n\
             │   │ cleanup of │\n\
             │   │ caches     │\n\
             └───┴────────────┘"
        );
    }

    #[test]
    fn table_overlong_word_is_split_not_truncated() {
        let t = "| name |\n|------|\n| abcdefgh |";
        let out = strip(&rw(t, 10));
        assert!(out.contains("│ abcdef │\n│ gh     │"), "{out}");
        assert!(!out.contains('…'), "{out}");
    }

    #[test]
    fn table_column_width_counts_cjk_display_width() {
        // 日本語 = 6 display cols → top rule spans 6+2 = 8 dashes (not 3+2 = 5).
        let t = "| 日本語 |\n|--------|\n| x |";
        assert!(
            strip(&r(t)).contains("┌────────┐"),
            "CJK header sized by display width, not char count"
        );
    }

    #[test]
    fn table_inside_blockquote_is_prefixed_with_the_bar() {
        let out = r("> | a |\n> |---|\n> | 1 |");
        // Every rendered table line opens with the quote bar, then the box.
        for line in out.lines() {
            let plain = strip(line);
            assert!(
                plain.starts_with("│ ┌")
                    || plain.starts_with("│ │")
                    || plain.starts_with("│ ├")
                    || plain.starts_with("│ └"),
                "quoted table line must open with the bar then box: {plain:?}"
            );
        }
    }
}
