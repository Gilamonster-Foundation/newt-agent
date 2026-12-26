//! Server-rendered HTML — the whole front end (vendored HTMX + one inline
//! EventSource hook per agent; no JS build toolchain). User/model text is
//! either escaped directly or rendered from Markdown through the sanitizer.

use crate::agents::{Registry, Snapshot};
use axum::extract::{Query, State};
use axum::response::{Html, IntoResponse};
use std::sync::Arc;

/// Minimal HTML escape for text nodes and attribute values.
///
/// One implementation, in the library, shared with the form helpers — see
/// [`newt_web::escape_attr`] for why `'` is covered too.
pub(crate) fn escape(s: &str) -> String {
    newt_web::escape_attr(s)
}

/// Render message text as Markdown → sanitized HTML.
///
/// Parses in the ONE Newt Markup dialect (`newt_core::markup::dialect::parse`)
/// — the same events the ANSI scroller sees, so the two surfaces cannot drift.
/// Before C3a (#1857) this site chose `Options::all()` to match Scrybe's
/// `scrybe-render`; that matrix silently swallowed newt's own `+++` envelope
/// and re-punctuated text the model is re-sent verbatim, so it is gone. See
/// the dialect module for the full reasoning and the two sanctioned
/// rendering-side divergences.
///
/// The transcript carries UNTRUSTED model, tool, and docked-peer text
/// (epic law 11), so the generated HTML is run through an `ammonia` allowlist
/// before it reaches the page: `<script>`/`<style>`, event-handler attributes,
/// and `javascript:`/`data:` URLs are dropped. The corpus in
/// `tests::c3a_xss` is what keeps that claim honest.
///
/// Soft line breaks become hard breaks so chat text keeps its newlines — one
/// of the two divergences the dialect module names, not a second dialect.
pub(crate) fn render_markdown(src: &str) -> String {
    use pulldown_cmark::{html, CodeBlockKind, Event, Tag, TagEnd};

    // #1941: `ammonia` allowlists TAGS and ATTRIBUTES; it does not touch the
    // characters inside a text node, and a browser implements UAX #9 — so a
    // `U+202E` sails through the sanitizer and reorders the rendered page
    // exactly as it reorders a terminal. Neutralised before parsing, through
    // the same `newt_core` function the plain and span projections use.
    let src = &*newt_core::notes_scan::neutralize_for_display(src);

    // SANITIZE FIRST, THEN WRAP (#1848). The extension marker is built
    // AFTER `ammonia` has run and is never present in its input, so it
    // cannot be forged — not merely filtered. `data-markdown-extension`
    // and `class` are deliberately NOT allowlisted on `pre`: `ammonia`
    // allowlists by TAG, with no way to tell newt's element from one the
    // model typed, and raw HTML in a transcript reaches it as
    // `Event::Html` looking identical (epic law 11).
    let sanitize = |raw: &str| -> String {
        ammonia::Builder::default()
            .add_tag_attributes("code", &["class"])
            .clean(raw)
            .to_string()
    };

    let mut out = String::new();
    let mut buffered: Vec<Event> = Vec::new();
    // Nesting depth of open tags. A fence is enhanceable only at depth 0:
    // splitting the event stream mid-list or mid-blockquote would change
    // what the Markdown MEANS, and a diagram is not worth that.
    let mut depth = 0usize;
    let mut diagram: Option<String> = None;

    let flush = |out: &mut String, buffered: &mut Vec<Event>| {
        if buffered.is_empty() {
            return;
        }
        let mut raw = String::new();
        html::push_html(&mut raw, buffered.drain(..));
        out.push_str(&sanitize(&raw));
    };

    for event in newt_core::markup::dialect::parse(src) {
        // Collecting a diagram: its body is TEXT, kept verbatim for escaping.
        if let Some(source) = diagram.as_mut() {
            match event {
                Event::Text(ref text) => {
                    source.push_str(text);
                    continue;
                }
                Event::End(TagEnd::CodeBlock) => {
                    let source = diagram.take().unwrap_or_default();
                    flush(&mut out, &mut buffered);
                    // Built here, downstream of the transcript's sanitizer —
                    // the #1848 shape, unchanged. Whether this becomes a
                    // drawing or the source, it is spliced in AFTER the
                    // transcript has been cleaned, so authored markup never
                    // reaches ammonia carrying a marker or an `<svg>`.
                    out.push_str(&present_diagram(&source));
                    continue;
                }
                _ => continue,
            }
        }

        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(ref info)))
                if depth == 0 && is_diagram_fence(info) =>
            {
                diagram = Some(String::new());
            }
            Event::SoftBreak => buffered.push(Event::HardBreak),
            other => {
                match &other {
                    Event::Start(_) => depth += 1,
                    Event::End(_) => depth = depth.saturating_sub(1),
                    _ => {}
                }
                buffered.push(other);
            }
        }
    }
    flush(&mut out, &mut buffered);
    out
}

/// Whether a fence's info string names a registered extension.
fn is_diagram_fence(info: &str) -> bool {
    info.split_whitespace()
        .next()
        .is_some_and(|lang| lang.eq_ignore_ascii_case(newt_core::markup::extension::mermaid::INFO))
}

/// The registry this surface presents fenced extensions through (E0a, #1863).
fn registry() -> newt_core::markup::extension::Registry {
    newt_core::markup::extension::Registry::new()
        .with(&newt_core::markup::extension::mermaid::MERMAID)
}

/// Sanitize a generated SVG against a NARROW, SVG-only allowlist.
///
/// **A separate pass from the transcript's, deliberately.** `ammonia`
/// allowlists by TAG with no way to tell newt's element from one the model
/// typed (#1848's whole finding), so adding `<svg>` to the TRANSCRIPT's
/// allowlist would let authored markup emit one. It does not: this pass runs
/// only over a payload the pure renderer produced, and its result is spliced
/// in after the transcript pass — the same sanitize-then-wrap shape #1848
/// established.
///
/// Narrow to exactly what `flowchart::svg` emits. `style` is NOT admitted on
/// any element: the renderer emits presentation attributes only, so a `style`
/// attribute could not have come from it.
fn sanitize_svg(raw: &str) -> String {
    use std::collections::{HashMap, HashSet};
    let tags: HashSet<&str> = ["svg", "title", "rect", "line", "polygon", "text"]
        .into_iter()
        .collect();
    let mut attrs: HashMap<&str, HashSet<&str>> = HashMap::new();
    attrs.insert(
        "svg",
        ["xmlns", "viewBox", "width", "height", "role", "aria-label"]
            .into_iter()
            .collect(),
    );
    attrs.insert(
        "rect",
        [
            "x",
            "y",
            "width",
            "height",
            "rx",
            "fill",
            "stroke",
            "stroke-width",
        ]
        .into_iter()
        .collect(),
    );
    attrs.insert(
        "line",
        ["x1", "y1", "x2", "y2", "stroke", "stroke-width"]
            .into_iter()
            .collect(),
    );
    attrs.insert("polygon", ["points", "fill"].into_iter().collect());
    attrs.insert(
        "text",
        ["x", "y", "fill", "font-size", "text-anchor"]
            .into_iter()
            .collect(),
    );
    ammonia::Builder::empty()
        .tags(tags)
        .tag_attributes(attrs)
        .clean(raw)
        .to_string()
}

/// Present one fenced extension block: a drawing when the registry produced
/// one, the source otherwise.
///
/// Both arms emit the source-bearing markup — E0a's contract guarantees the
/// `Presentation` always carries it, so there is no path here that can lose
/// it. A fallback is labelled so the reader knows what they are looking at;
/// C3b's black-on-black diagram was invisible precisely because nothing said
/// "this is not what you think".
fn present_diagram(source: &str) -> String {
    use newt_core::markup::extension::{Capabilities, Stopwatch, SupportLevel};

    struct Wall(std::time::Instant);
    impl Stopwatch for Wall {
        fn read_nanos(&self) -> u128 {
            self.0.elapsed().as_nanos()
        }
    }

    let presentation = registry().present(
        newt_core::markup::extension::mermaid::INFO,
        source,
        Capabilities {
            highest: SupportLevel::Graphics,
        },
        &Wall(std::time::Instant::now()),
    );

    if let Some(enhancement) = presentation.enhancement() {
        let svg = sanitize_svg(enhancement.payload());
        // Non-empty only if the narrow allowlist admitted it. An empty result
        // means the sanitizer rejected our own output, which is a bug in the
        // renderer — and the honest response is still the source.
        if !svg.trim().is_empty() {
            return format!(
                r#"<figure class="diagram" data-markdown-extension="mermaid">{svg}<figcaption class="sr-only">{}</figcaption></figure>
"#,
                escape(enhancement.accessible_text())
            );
        }
    }
    format!(
        r#"<pre class="diagram-source" data-markdown-extension="mermaid" aria-label="Diagram shown as source">{}</pre>
"#,
        escape(presentation.source())
    )
}

pub(crate) const STYLE: &str = r#"
  /* Design tokens. One palette, two themes: every colour below is a token,
     so a theme is a token swap, not a rule rewrite. Dark is the default (a
     console you leave open); light is the operator's explicit choice, set by
     the header toggle and rendered server-side from the theme cookie,
     so the page never paints dark and then flips. */
  :root {
    color-scheme: dark;
    --bg: #0f1115; --surface: #161920; --raised: #1d212a; --line: #2a2f3a;
    --ink: #e6e8ee; --dim: #8b93a3;
    --accent: #4fb286; --accent-ink: #06120c;
    --attn: #e0a44a; --attn-bg: #2a2214;
    --code-bg: #0b0d11;
    --sans: ui-sans-serif, system-ui, -apple-system, "Segoe UI", Roboto, sans-serif;
    --mono: ui-monospace, "SF Mono", Menlo, Consolas, monospace;
    --radius: 12px;
  }
  :root[data-theme="light"] {
    color-scheme: light;
    --bg: #f6f6f4; --surface: #ffffff; --raised: #eff0f3; --line: #e0e2e7;
    --ink: #1b1d22; --dim: #626978;
    --accent: #2f8f66; --accent-ink: #ffffff;
    --attn: #a8670f; --attn-bg: #fdf4e4;
    --code-bg: #f3f4f6;
  }
  * { box-sizing: border-box; }
  body { font: 15px/1.55 var(--sans); margin: 0; background: var(--bg); color: var(--ink); display: flex; flex-direction: column; height: 100vh; height: 100dvh; }
  small { color: var(--dim); font-weight: normal; }
  header { flex: none; padding: 0.7rem 1.25rem; border-bottom: 1px solid var(--line); background: var(--surface); display: flex; align-items: center; justify-content: space-between; }
  header button { background: transparent; border-color: transparent; color: var(--dim); font-size: 1rem; padding: 0.15rem 0.5rem; }
  header button:hover { color: var(--ink); }
  header h1 { font-size: 1rem; font-weight: 600; margin: 0; letter-spacing: 0.01em; }
  header a { color: var(--ink); text-underline-offset: 0.2em; }
  header a:hover { color: var(--accent); }
  /* Cockpit layout: header over a sidebar (what you can drive) and a main
     column (what you are driving). Wide screens pin the page to the viewport
     (body is a full-height flex column) so the sidebar and transcript scroll
     independently; the narrow-screen query at the end stacks it for phones. */
  .cockpit { flex: 1; min-height: 0; display: grid; grid-template-columns: 19rem minmax(0, 1fr); }
  /* overflow-wrap: anywhere — session titles, peer labels and agent names are
     operator- or peer-supplied and may be one unbroken token; they wrap rather
     than scroll the sidebar sideways and hide the rest of their row. */
  .sidebar { background: var(--surface); border-right: 1px solid var(--line); overflow-y: auto; overflow-wrap: anywhere; padding: 0.9rem 0.75rem; display: grid; align-content: start; gap: 0.9rem; }
  .side-head { font-size: 0.75rem; font-weight: 600; text-transform: uppercase; letter-spacing: 0.07em; color: var(--dim); margin: 0 0.5rem -0.6rem; }
  #content { min-height: 0; display: flex; padding: 1rem 1.25rem; }
  #panel { flex: 1; min-width: 0; min-height: 0; max-width: 60rem; margin: 0 auto; display: flex; flex-direction: column; }
  /* minmax(0, 1fr), not the implicit auto track: a grid item's min-width is
     its content by default, so one long code line would widen the whole page
     and scroll a phone sideways. Zero lets `pre` and tables scroll instead. */
  .sidebar, #overview, .transcript { grid-template-columns: minmax(0, 1fr); }

  /* Controls. Inputs and buttons share one shape so a form reads as a unit. */
  input, select, button { font: inherit; color: inherit; }
  input, select { background: var(--bg); border: 1px solid var(--line); border-radius: 8px; padding: 0.4rem 0.6rem; min-width: 0; }
  input:focus, select:focus { border-color: var(--accent); }
  button { background: var(--raised); border: 1px solid var(--line); border-radius: 8px; padding: 0.35rem 0.85rem; cursor: pointer; font-weight: 500; font-size: 0.9rem; }
  button:hover { border-color: var(--dim); }

  /* Overview: sessions and docked peers, as cards of rows. */
  #overview { display: grid; gap: 1.1rem; }
  .sessions h2, .docked h2 { font-size: 0.75rem; font-weight: 600; text-transform: uppercase; letter-spacing: 0.07em; color: var(--dim); margin: 0 0.5rem 0.2rem; }
  .sidebar .hint, .sidebar .empty { margin: 0 0.5rem 0.4rem; font-size: 0.8rem; }
  .hint { color: var(--dim); font-size: 0.8rem; margin: 0 0 0.6rem; }
  .empty { color: var(--dim); }
  .sessions ul, .docked ul { list-style: none; margin: 0; padding: 0; display: grid; gap: 0.15rem; }
  .sessions li, .docked li { display: flex; flex-wrap: wrap; align-items: center; column-gap: 0.5rem; padding: 0.35rem 0.5rem; border-radius: 8px; font-size: 0.9rem; }
  .sessions li:hover, .docked li:hover { background: var(--raised); }
  .sessions .s-title { font-weight: 500; }
  form.attach { display: inline; margin-left: auto; }
  .peer h3 { font-size: 0.9rem; font-weight: 600; margin: 0.4rem 0.5rem 0.2rem; }
  button.dock-open { background: transparent; border: 0; padding: 0; font-weight: 500; }

  .spawn-wrap { border: 1px dashed var(--line); border-radius: 10px; padding: 0.45rem 0.6rem; }
  .spawn-wrap summary { cursor: pointer; font-size: 0.9rem; color: var(--dim); }
  form.spawn fieldset { border: 0; margin: 0.5rem 0 0; padding: 0; display: grid; gap: 0.25rem; }
  form.spawn button { margin-top: 0.4rem; }
  form.spawn legend { font-size: 0.75rem; padding: 0; color: var(--dim); }
  form.spawn label { font-size: 0.8rem; color: var(--dim); }

  /* Agent switcher: a list; the one being driven is marked with the accent. */
  #tabs { display: grid; gap: 0.15rem; }
  #tabs:empty::before { content: "none open"; color: var(--dim); font-size: 0.85rem; padding: 0.3rem 0.6rem; }
  #tabs a { display: block; padding: 0.45rem 0.6rem; border-radius: 8px; text-decoration: none; color: inherit; font-size: 0.92rem; overflow-wrap: anywhere; }
  #tabs a:hover { background: var(--raised); }
  #tabs a[aria-current="page"] { background: var(--raised); box-shadow: inset 3px 0 var(--accent); font-weight: 600; }

  /* The driven session. */
  .agent { flex: 1; min-height: 0; display: flex; flex-direction: column; background: var(--surface); border: 1px solid var(--line); border-radius: var(--radius); overflow: hidden; }
  .agent.dock-remote { border-style: dashed; }
  .agent h2 { font-size: 0.95rem; font-weight: 600; margin: 0; padding: 0.6rem 1rem; display: flex; justify-content: space-between; align-items: center; gap: 0.5rem; border-bottom: 1px solid var(--line); }
  /* The name may be one unbroken token. It truncates to one line rather than
     push the close control past the panel's clipped edge, or grow the header
     and squeeze the transcript on a short screen; the sidebar shows it whole. */
  .agent h2 > span { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  form.close { display: inline; }
  form.close button { background: transparent; border: 0; color: var(--dim); padding: 0.1rem 0.4rem; }
  form.close button:hover { color: var(--ink); }
  .transcript { flex: 1; min-height: 0; padding: 1rem 1.25rem; overflow-y: auto; display: grid; align-content: start; gap: 1rem; }
  .msg { overflow-wrap: anywhere; max-width: 48rem; }
  .msg .role { color: var(--dim); font-size: 0.72rem; font-weight: 600; text-transform: uppercase; letter-spacing: 0.07em; display: block; margin-bottom: 0.15rem; }

  /* Rendered Markdown body (render_markdown -> ammonia). Code and tables
     scroll rather than widen the page. */
  .md > :first-child { margin-top: 0; }
  .md > :last-child { margin-bottom: 0; }
  .md p { margin: 0.35rem 0; }
  .md ul, .md ol { margin: 0.35rem 0; padding-left: 1.4rem; }
  .md code { font-family: var(--mono); background: var(--raised); padding: 0.1em 0.35em; border-radius: 5px; font-size: 0.86em; }
  .md pre { background: var(--code-bg); border: 1px solid var(--line); padding: 0.75rem 0.9rem; border-radius: 10px; overflow-x: auto; }
  .md pre code { background: none; padding: 0; }
  /* E0b: a server-rendered diagram. `currentColor` strokes mean it inherits
     the page's own ink, so it cannot disagree with the theme. */
  .md .diagram { box-sizing: border-box; max-width: 100%; margin: 0.4rem 0; text-align: center; }
  .md .diagram svg { display: block; height: auto; max-width: 100%; margin-inline: auto; }
  .md .diagram-source { white-space: pre-wrap; border-left: 3px solid var(--line); }
  .md blockquote { margin: 0.35rem 0; padding-left: 0.75rem; border-left: 3px solid var(--line); color: var(--dim); }
  .md table { border-collapse: collapse; display: block; overflow-x: auto; }
  .md th, .md td { border: 1px solid var(--line); padding: 0.25rem 0.6rem; }
  .md a { color: var(--accent); }

  form.prompt { display: flex; gap: 0.5rem; padding: 0.75rem 1rem; border-top: 1px solid var(--line); background: var(--surface); }
  form.prompt input[name=text] { flex: 1; padding: 0.6rem 0.9rem; border-radius: 10px; }
  form.prompt button { background: var(--accent); color: var(--accent-ink); border-color: transparent; }

  /* A4: pending typed permission form — the one thing on the page that is
     waiting on the operator, so it is the one thing in the attention colour. */
  .perm { margin: 0.75rem 1rem; padding: 0.8rem 1rem; border-radius: var(--radius); border: 1px solid color-mix(in srgb, var(--attn) 50%, transparent); background: var(--attn-bg); }
  .perm fieldset { border: 0; margin: 0; padding: 0; display: grid; gap: 0.5rem; }
  .perm legend { font-weight: 600; padding: 0; color: var(--attn); }
  .perm-actions { display: flex; gap: 0.5rem; flex-wrap: wrap; }
  .perm-actions button:first-child { background: var(--accent); color: var(--accent-ink); border-color: transparent; }

  /* C3b: the inject affordance's note. Was an inline style attribute, which
     a nonce-based style-src blocks exactly as it blocks an inline <style>. */
  .inject-note { padding: 0.5rem 1rem 0; margin: 0; font-size: 0.8rem; }
  /* A label that a screen reader announces and a sighted user does not need:
     the prompt box is self-evident in context but must still HAVE a name. */
  .sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip: rect(0 0 0 0); white-space: nowrap; border: 0; }
  /* Focus must be SEEN. The browser default is easy to lose against a
     custom control, and keyboard-only operation is the fallback this whole
     surface exists to keep working. */
  :focus-visible { outline: 2px solid var(--accent); outline-offset: 2px; }
  /* Phones: one column, page scroll. The sidebar comes first so the agent
     list and spawn form are reachable before the panel. */
  @media (max-width: 800px) {
    body { display: block; height: auto; }
    .cockpit { display: block; }
    .sidebar { border-right: 0; border-bottom: 1px solid var(--line); }
    #content { display: block; padding: 0.75rem; }
    .transcript { max-height: 65vh; }
  }
  /* Motion is opt-out, not opt-in: the transcript scrolls itself as tokens
     arrive, and a vestibular trigger is not a styling preference. */
  @media (prefers-reduced-motion: reduce) {
    * { animation-duration: 0.01ms !important; animation-iteration-count: 1 !important; transition-duration: 0.01ms !important; scroll-behavior: auto !important; }
  }
"#;

/// Render exactly the Markdown and actions published by the running gate.
///
/// **Reads the `InteractionDefinition` directly (C3c, #1867).** It used to
/// round-trip through `PendingOffer::question`, rebuilding a legacy
/// `Question<PermissionAction>` purely so this function could read it — the
/// "permission-card-specific model reconstruction" C3's deletion gate names.
/// The definition already carries everything a card needs, so the round trip
/// bought nothing but a second model of the same offer.
///
/// **A native form, submittable with scripting disabled.** Each offered option
/// is a submit button carrying `name="verdict"` and the option's WIRE ID as
/// its value, so the browser itself encodes which one was pressed — no
/// hx-vals, no JSON, no script. `hx-post` is left alongside `action` purely as
/// enhancement.
///
/// The rendered set is NOT authority. `answer_interaction_offer` re-validates
/// the submitted action against the offer as published — through
/// `newt_interaction::validate_response`, inside its own immediate transaction
/// — so a hand-crafted POST naming an option that was never offered is refused
/// whatever this renders. A view is a projection; it authorizes nothing.
pub(crate) fn pending_permission_card(id: u64, p: &newt_core::PendingOffer, csrf: &str) -> String {
    use newt_core::ControlKind;

    let Ok(definition) = p.definition() else {
        return String::new();
    };
    // One choice control, which is what an adapted permission offer is. A
    // definition shaped otherwise is not something this card can present
    // faithfully, so it presents nothing — the same fail-closed direction the
    // reconstruction took when the adapter refused it.
    let Some(options) = definition.controls.iter().find_map(|c| match &c.kind {
        ControlKind::Choice { options } => Some(options),
        _ => None,
    }) else {
        return String::new();
    };

    let rid = escape(&p.instance_id);
    let actions = options
        .iter()
        .map(|option| {
            format!(
                r#"<button type="submit" name="verdict" value="{}">{}</button>"#,
                escape(option.id.as_str()),
                escape(&option.label)
            )
        })
        .collect::<String>();
    let note = definition
        .note
        .as_deref()
        .map(render_markdown)
        .unwrap_or_default();
    format!(
        r##"<form class="perm" method="post" action="/agents/{id}/decision" hx-post="/agents/{id}/decision" hx-swap="none">
{csrf_field}<input type="hidden" name="request_id" value="{rid}">
<fieldset>
<legend>Permission needed</legend>
<div class="md">{body}{note}</div>
<div class="perm-actions">{actions}</div>
</fieldset>
</form>"##,
        csrf_field = newt_web::csrf::hidden_field(csrf),
        body = render_markdown(&definition.markdown),
    )
}

/// The transcript fragment — what the SSE stream carries on every snapshot
/// change (the inline hook swaps it into the panel).
pub(crate) fn transcript_fragment(snap: &Snapshot) -> String {
    let mut msgs = String::new();
    for (role, content) in &snap.messages {
        msgs.push_str(&format!(
            r#"<div class="msg"><span class="role">{}</span><div class="md">{}</div></div>"#,
            escape(role),
            render_markdown(content)
        ));
    }
    if snap.messages.is_empty() {
        msgs.push_str(r#"<p class="empty">No turns yet.</p>"#);
    }
    if snap.busy {
        msgs.push_str(r#"<p class="empty">thinking…</p>"#);
    }
    if snap.closed {
        msgs.push_str(r#"<p class="empty">agent closed</p>"#);
    }
    msgs
}

/// One agent's panel: header, live transcript, and prompt form.
///
/// The transcript carries its stream URL as DATA (`data-agent-stream`);
/// `assets/panel.js` supplies the behaviour. Nothing here is inline script,
/// which is what lets the shell page serve a nonce'd CSP at all (#1854) —
/// a fragment cannot carry a nonce, because it is swapped into a page whose
/// header came from an earlier response.
pub(crate) fn agent_panel(
    id: u64,
    name: &str,
    model: &str,
    scope: Option<newt_core::dock_registry::DockScope>,
    snap: &Snapshot,
    csrf: &str,
) -> String {
    let csrf_field = newt_web::csrf::hidden_field(csrf);
    // The prompt box: a real form, with a real label. It had only a
    // placeholder before, which is announced inconsistently and vanishes on
    // input — a placeholder is a hint, never a name.
    let prompt_form = |action: &str, hint: &str, verb: &str| {
        format!(
            r##"<form class="prompt" method="post" action="{action}" hx-post="{action}" hx-swap="none" data-reset-on-send>
{csrf_field}<label class="sr-only" for="prompt-{id}">{hint}</label>
<input id="prompt-{id}" name="text" placeholder="{hint}" autocomplete="off" required>
<button>{verb}</button>
</form>"##
        )
    };
    let body = if let Some(scope) = scope {
        let control = if scope.allows_inject() {
            format!(
                r#"<p class="empty inject-note">This prompt injects into the running session.</p>{}"#,
                prompt_form(
                    &format!("/agents/{id}/prompt"),
                    "inject a prompt…",
                    "inject"
                )
            )
        } else {
            r#"<p class="empty inject-note">Read only · Send prompts directly to the running session.</p>"#.to_string()
        };
        format!(
            r##"<div id="pending-{id}" hx-get="/agents/{id}/pending" hx-trigger="load, every 2s" hx-swap="innerHTML"></div>
<noscript><p class="inject-note"><a href="/agents/{id}/pending">check for a pending permission request</a></p></noscript>
{control}"##
        )
    } else {
        prompt_form(&format!("/agents/{id}/prompt"), "prompt…", "send")
    };
    format!(
        r##"<section class="agent" id="agent-{id}">
<h2><span>{name} <small>({model})</small></span>
<form class="close" method="post" action="/agents/{id}/delete" hx-post="/agents/{id}/delete" hx-target="#panel" hx-swap="innerHTML">
{csrf_field}<button type="submit" aria-label="close {name}">✕</button>
</form></h2>
<div class="transcript" id="transcript-{id}" data-agent-stream="/agents/{id}/events"
     aria-live="polite" aria-atomic="false">{fragment}</div>
{body}
</section>"##,
        name = escape(name),
        model = escape(model),
        fragment = transcript_fragment(snap),
    )
}

/// The tab strip (W3): one button per live agent, HTMX-swapping the single
/// `#panel` region. Rendered whole on every change and swapped out-of-band
/// from the spawn/delete responses so the strip can never drift from the
/// registry. Switching tabs replaces the panel, which closes the old panel's
/// EventSource (its transcript node vanishes) and opens the new one — the
/// per-view attach/detach the ladder asks for.
pub(crate) fn tab_strip(agents: &[crate::agents::Tab], active: Option<u64>) -> String {
    let mut out = String::from(r#"<nav id="tabs" aria-label="agents" hx-swap-oob="true">"#);
    for (id, name, _model, scope, snap) in agents {
        // A tab switch is NAVIGATION, so it is an anchor. `hx-get` swaps the
        // panel in place when HTMX is present; `href` loads the same tab as a
        // page when it is not. A <button> with only `hx-get` was inert without
        // script, which is what "no-JS" was failing on.
        let current = if Some(*id) == active {
            r#" aria-current="page""#
        } else {
            ""
        };
        let dot = if snap.busy {
            "● "
        } else if scope.is_some() {
            "◫ "
        } else {
            ""
        };
        out.push_str(&format!(
            r##"<a href="/?tab={id}"{current} hx-get="/agents/{id}/panel" hx-target="#panel" hx-swap="innerHTML">{dot}{name}</a>"##,
            name = escape(name),
        ));
    }
    out.push_str("</nav>");
    out
}

/// What the cockpit page accepts in its query string.
#[derive(serde::Deserialize, Default)]
pub(crate) struct IndexQuery {
    /// Which agent tab to open. A scriptless browser switches tabs by
    /// navigating here; HTMX swaps the panel instead and never sends it.
    pub tab: Option<u64>,
}

/// The cookie that remembers the operator's theme. Named once, here: the page
/// hands it to `panel.js` through the toggle's `data-theme-toggle` attribute,
/// so the script that writes the cookie and the server that reads it cannot
/// disagree about its name.
pub(crate) const THEME_COOKIE: &str = "newt_theme";

/// The `<html>` attribute for the operator's theme. Dark is the default and
/// carries no attribute; only the exact value `light` opts out, so a garbled
/// or hostile cookie can only ever yield the default, never markup.
pub(crate) fn theme_attr(headers: &axum::http::HeaderMap) -> &'static str {
    let light = headers
        .get("cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| newt_web::cookie_value(raw, THEME_COOKIE))
        == Some("light");
    if light {
        r#" data-theme="light""#
    } else {
        ""
    }
}

/// The cockpit page: spawn form + every live agent's panel.
///
/// Issues the CSRF token this page's forms echo, and carries the
/// Content-Security-Policy (#1854) — which is only possible because no
/// fragment it later swaps in contains inline script.
pub(crate) async fn index(
    State(reg): State<Arc<Registry>>,
    Query(q): Query<IndexQuery>,
    headers: axum::http::HeaderMap,
) -> axum::response::Response {
    let default_url =
        std::env::var("NEWT_WEB_BACKEND_URL").unwrap_or_else(|_| "http://127.0.0.1:11434".into());
    let default_model = std::env::var("NEWT_WEB_MODEL").unwrap_or_else(|_| "llama3.1:8b".into());
    let default_ws = std::env::var("NEWT_WEB_WORKSPACE").unwrap_or_else(|_| ".".into());
    // The wire protocol the spawn form pre-selects. Without this the dropdown
    // always defaults to `ollama`, so pointing NEWT_WEB_BACKEND_URL at a vLLM
    // (openai) endpoint spawns an agent that speaks the wrong protocol and
    // fails on first turn. Pre-select the configured kind; unknown values fall
    // through to the plain (ollama-first) option order.
    let default_kind = std::env::var("NEWT_WEB_KIND").unwrap_or_else(|_| "ollama".into());
    let kind_options = ["ollama", "openai"]
        .into_iter()
        .map(|k| {
            let sel = if k == default_kind { " selected" } else { "" };
            format!(r#"<option value="{k}"{sel}>{k}</option>"#)
        })
        .collect::<String>();

    // Reuse the token this browser already holds, so a page reload does not
    // invalidate a form the operator has open in another tab; mint one on a
    // first visit.
    let token = headers
        .get("cookie")
        .and_then(|v| v.to_str().ok())
        .and_then(newt_web::csrf::from_cookie_header)
        .map_or_else(newt_web::csrf::Token::fresh, newt_web::csrf::Token::adopt);
    let csrf = token.as_str().to_string();
    let theme = theme_attr(&headers);
    let nonce = newt_web::csp::Nonce::fresh();
    let n = nonce.as_str().to_string();
    // E0b (#1869): there is no client-side diagram code any more, so there is
    // no capability to advertise. C3b derived `data-newt-diagrams` from the
    // policy text so the flag could not drift from the header; the flag is now
    // gone entirely, which is the stronger version of the same guarantee — a
    // capability that cannot be stated cannot be misstated. Diagrams are
    // rendered server-side and depend on no CSP directive at all.

    let agents = reg.list();
    // A scriptless tab switch arrives as `?tab=`; otherwise the first agent.
    let active = q
        .tab
        .filter(|t| agents.iter().any(|(id, ..)| id == t))
        .or_else(|| agents.first().map(|(id, ..)| *id));
    let strip = tab_strip(&agents, active).replace(r#" hx-swap-oob="true""#, ""); // in-page render, not OOB
    let panel = match agents.iter().find(|(id, ..)| Some(*id) == active) {
        Some((id, name, model, scope, snap)) => {
            agent_panel(*id, name, model, *scope, snap, &csrf)
        }
        None => r#"<p class="empty">No agent open. Attach a session or start a scratch agent from the sidebar.</p>"#.to_string(),
    };
    let sessions = crate::sessions_section(&csrf).await;
    let docked = crate::dock::docked_section(&csrf).await;

    let body = format!(
        r##"<!doctype html>
<html lang="en"{theme}>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>newt-web</title>
<!-- htmx injects a <style> for its `.htmx-indicator` helpers unless told not
     to, and that element is blocked by a nonce-based style-src exactly as
     Mermaid's is. This surface uses no htmx indicators, so the CSS is dead
     weight AND a CSP violation. Declarative config, so it needs no inline
     script of its own. -->
<meta name="htmx-config" content='{{"includeIndicatorStyles":false}}'>
<script nonce="{n}" src="/assets/htmx.min.js" integrity="{htmx_sri}" crossorigin="anonymous"></script>
<script nonce="{n}" defer src="/assets/panel.js" integrity="{panel_sri}" crossorigin="anonymous"></script>
<style nonce="{n}">{STYLE}</style>
</head>
<body>
<header><h1>newt-web</h1>
<a href="/workers">Lookout</a>
<button type="button" data-theme-toggle="{THEME_COOKIE}" hidden aria-label="toggle light theme">◐</button></header>
<div class="cockpit">
<aside class="sidebar" aria-label="agents and sessions">
<h2 class="side-head">agents</h2>
{strip}
<details class="spawn-wrap">
<summary>+ new scratch agent <small>(not saved)</small></summary>
<form class="spawn" method="post" action="/agents" hx-post="/agents" hx-target="#panel" hx-swap="innerHTML">
{csrf_field}<fieldset>
<legend>new scratch agent</legend>
<label for="spawn-name">name</label><input id="spawn-name" name="name" value="agent" required>
<label for="spawn-url">backend url</label><input id="spawn-url" name="url" value="{url}" required>
<label for="spawn-model">model</label><input id="spawn-model" name="model" value="{model}" required>
<label for="spawn-kind">kind</label><select id="spawn-kind" name="kind">{kind_options}</select>
<label for="spawn-workspace">workspace</label><input id="spawn-workspace" name="workspace" value="{ws}" required>
<button>spawn</button>
</fieldset>
</form>
</details>
<div id="overview" hx-get="/overview" hx-trigger="every 3s" hx-swap="innerHTML">{docked}{sessions}</div>
</aside>
<main id="content">
<div id="panel">{panel}</div>
</main>
</div>
</body>
</html>
"##,
        STYLE = STYLE,
        csrf_field = newt_web::csrf::hidden_field(&csrf),
        htmx_sri = newt_web::csp::sri(newt_web::csp::HTMX_JS.as_bytes()),
        panel_sri = newt_web::csp::sri(newt_web::csp::PANEL_JS.as_bytes()),
        url = escape(&default_url),
        model = escape(&default_model),
        ws = escape(&default_ws),
    );

    let mut response = page_response(body, &nonce);
    if let Ok(v) = newt_web::csrf::set_cookie(&token).parse() {
        response.headers_mut().insert("set-cookie", v);
    }
    response
}

/// Share the same response policy for the cockpit and read-only pages.
pub(crate) fn page_response(
    body: String,
    nonce: &newt_web::csp::Nonce,
) -> axum::response::Response {
    let policy = newt_web::csp::policy(nonce);
    let mut response = Html(body).into_response();
    let h = response.headers_mut();
    if let Ok(v) = policy.parse() {
        h.insert("content-security-policy", v);
    }
    for (name, value) in newt_web::csp::hardening_headers() {
        if let Ok(v) = value.parse() {
            h.insert(name, v);
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_renders_common_formatting() {
        let out = render_markdown("**bold** and `code`\n\n```\nfn x() {}\n```");
        assert!(out.contains("<strong>bold</strong>"), "bold: {out}");
        assert!(out.contains("<code>code</code>"), "inline code: {out}");
        assert!(out.contains("<pre>"), "fenced block: {out}");
    }

    #[test]
    fn markdown_keeps_soft_breaks_as_line_breaks() {
        // Chat text uses single newlines meaningfully; they must not collapse.
        let out = render_markdown("line one\nline two");
        assert!(
            out.contains("<br"),
            "soft break becomes a hard break: {out}"
        );
    }

    /// **E0b (#1869): a diagram fence renders, server-side, to SVG.**
    ///
    /// It used to become a `<pre class="mermaid">` for a browser runtime to
    /// enhance. That runtime is gone: it could not draw under the strict CSP
    /// C3b shipped, and a blocked theme rendered black-on-black.
    #[test]
    fn a_diagram_fence_renders_to_svg_server_side() {
        let out = render_markdown(
            "before\n\n```mermaid\nflowchart TD\n  A[Markdown] --> B[Web or TUI]\n```\n\nafter",
        );
        assert!(out.contains("<svg"), "rendered server-side: {out}");
        assert!(out.contains("Markdown"), "node label present: {out}");
        assert!(out.contains("Web or TUI"), "node label present: {out}");
        // It inherits the page's ink, so it cannot be black-on-black.
        assert!(out.contains(r#"stroke="currentColor""#), "page ink: {out}");
        // Adjacent accessible text travels with it.
        assert!(out.contains("<figcaption"), "accessible text: {out}");
        assert!(out.contains("aria-label"), "labelled: {out}");
        assert!(out.contains("<p>before</p>"), "surrounding Markdown: {out}");
        assert!(out.contains("<p>after</p>"), "surrounding Markdown: {out}");
    }

    /// Syntax the renderer declines still shows its SOURCE — E0a's contract,
    /// visible on the web surface.
    #[test]
    fn an_undrawable_diagram_shows_its_source() {
        let out = render_markdown("```mermaid\nsequenceDiagram\n  A->>B: hi\n```");
        assert!(!out.contains("<svg"), "must not draw what it cannot: {out}");
        assert!(out.contains("diagram-source"), "labelled as source: {out}");
        assert!(
            out.contains("sequenceDiagram"),
            "the source is readable: {out}"
        );
        assert!(out.contains("aria-label"), "and announced: {out}");
    }

    #[test]
    fn markdown_keeps_non_mermaid_fences_as_code() {
        let out = render_markdown("```rust\nfn main() {}\n```");
        assert!(
            out.contains(r#"<code class="language-rust">"#),
            "ordinary fences keep their language: {out}"
        );
        assert!(!out.contains(r#"class="mermaid""#), "not Mermaid: {out}");
    }

    #[test]
    fn mermaid_source_is_still_untrusted_text() {
        let out = render_markdown("```mermaid\ngraph TD\n  A[<script>alert(1)</script>]\n```");
        assert!(!out.contains("<script"), "script tag escaped: {out}");
        assert!(
            out.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "diagram source remains inert text: {out}"
        );
    }

    /// **#1848: the extension marker must be unforgeable.**
    ///
    /// The client enhances on `[data-markdown-extension="mermaid"]`
    /// (`assets/markdown.js`). Raw HTML in the transcript passes through
    /// pulldown-cmark as `Event::Html`, so if the sanitizer allowlists that
    /// attribute by TAG, an element the model typed arrives at the client
    /// indistinguishable from the one newt mints — and every bound placed
    /// at the extension fence is routed around. Epic law 11.
    ///
    /// The vectors below are deliberately UNINDENTED: an indented block is
    /// a code block, and the marker would then be inert escaped text
    /// rather than a live attribute — which would make this test pass for
    /// the wrong reason.
    #[test]
    fn authored_extension_marker_is_not_enhanced() {
        let out = render_markdown(
            "here is a diagram\n\n<pre class=\"mermaid\" data-markdown-extension=\"mermaid\">graph TD\nA--&gt;B</pre>\n",
        );
        assert!(
            !out.contains("data-markdown-extension"),
            "authored markup minted the extension marker: {out}"
        );
        assert!(
            !out.contains(r#"<pre class="mermaid""#),
            "authored markup kept the enhancement class: {out}"
        );
    }

    /// The legitimate path is unbroken.
    #[test]
    fn a_real_mermaid_fence_still_enhances() {
        let out = render_markdown("```mermaid\nflowchart TD\n  A[x] --> B[y]\n```");
        assert!(
            out.contains(r#"data-markdown-extension="mermaid""#),
            "a real fence must still be marked: {out}"
        );
        assert!(out.contains("<svg"), "and drawn server-side: {out}");
    }

    /// `class` is allowlisted on the same line as the data attribute, so it
    /// is the same forgery surface and gets the same treatment — the client
    /// styles `.mermaid`, and a forged one is a rendering claim too.
    #[test]
    fn authored_pre_and_code_classes_cannot_forge_the_marker() {
        let out = render_markdown(
            "<pre class=\"mermaid\">graph TD\nA--&gt;B</pre>\n\n<code class=\"mermaid\">graph TD</code>\n",
        );
        assert!(
            !out.contains("data-markdown-extension"),
            "authored markup minted the marker: {out}"
        );
        assert!(
            !out.contains(r#"<pre class="mermaid""#),
            "authored markup kept the enhancement class on a pre: {out}"
        );
    }

    /// **The documented degradation.** A fence nested inside a list or
    /// blockquote is NOT enhanced: enhancing it would mean splitting the
    /// event stream mid-container, which changes what the Markdown means.
    /// It falls back to an ordinary code block — the source is still
    /// readable, which is law 5's fallback rather than a silent drop.
    #[test]
    fn a_nested_mermaid_fence_falls_back_to_source() {
        let out = render_markdown("- item\n\n  ```mermaid\n  graph TD\n  ```\n");
        assert!(
            !out.contains("data-markdown-extension"),
            "a nested fence must not be enhanced: {out}"
        );
        assert!(
            out.contains("graph TD"),
            "but its source must still be readable: {out}"
        );
        assert!(out.contains("<li>"), "the list structure survives: {out}");
    }

    /// **Anti-vacuous twin.** Every assertion above is a `!contains`, which
    /// a renderer that emitted nothing at all would satisfy. This pins that
    /// the checks can see a marker when one is really there, and that the
    /// authored text they are run over does still render — so they are
    /// measuring a stripped attribute, not an empty string.
    #[test]
    fn the_forged_marker_check_can_fail() {
        let seeded = format!(
            "{}{}",
            render_markdown("ordinary text"),
            r#"<pre class="mermaid" data-markdown-extension="mermaid">graph TD</pre>"#
        );
        assert!(
            seeded.contains("data-markdown-extension"),
            "the check cannot see a marker even when one is present"
        );
        // The authored vector still RENDERS — the attribute is stripped,
        // the content is not silently dropped.
        let out = render_markdown(
            "<pre class=\"mermaid\" data-markdown-extension=\"mermaid\">graph TD</pre>\n",
        );
        assert!(!out.contains("data-markdown-extension"), "{out}");
        assert!(out.contains("graph TD"), "content vanished entirely: {out}");
    }

    /// The panel declares its stream as DATA and carries no script.
    ///
    /// Re-enhancement after an SSE replacement still happens — it moved to
    /// `assets/panel.js`, which is what lets the page serve a CSP (#1854).
    /// Asserting the behaviour is still *reachable* rather than that it is
    /// inline is the point of the move.
    #[test]
    fn live_panel_declares_its_stream_without_inline_script() {
        let panel = agent_panel(7, "a", "m", None, &Snapshot::default(), "tok");
        assert!(
            panel.contains(r#"data-agent-stream="/agents/7/events""#),
            "the panel must declare its stream as data: {panel}"
        );
        assert!(
            !panel.contains("<script"),
            "a fragment cannot carry a nonce, so it must carry no script: {panel}"
        );
        assert!(
            newt_web::csp::PANEL_JS.contains("newtAttachStreams"),
            "the asset must expose its scan entry point"
        );
        // E0b: there is no client-side Markdown enhancement left to re-run —
        // diagrams arrive already drawn.
        assert!(
            !newt_web::csp::PANEL_JS.contains("newtEnhanceMarkdown"),
            "the enhancement hook should be gone with the runtime"
        );
    }

    #[test]
    fn markdown_sanitizes_every_xss_vector() {
        let out = render_markdown(
            "[x](javascript:alert(1)) <img src=x onerror=alert(2)> <script>alert(3)</script>",
        );
        assert!(!out.contains("<script"), "script stripped: {out}");
        assert!(!out.contains("alert(3)"), "script body dropped: {out}");
        assert!(!out.contains("onerror"), "event handler stripped: {out}");
        assert!(!out.contains("javascript:"), "js url stripped: {out}");
    }

    /// **C3a (#1857): the TUI/web dialect conformance pairs.**
    ///
    /// The A0 inventory's §5.7 gap, closed: *"no test pins the TUI-vs-web
    /// dialect divergence (extension set / soft-break policy)."* Both
    /// surfaces are driven over the SAME source and the relationship
    /// between their outputs is asserted — the parts that must agree
    /// because they are one dialect, and the two parts that are allowed to
    /// differ because they are one dialect projected into two media.
    ///
    /// This is the test that makes "one dialect" checkable rather than
    /// aspirational. The ratchet in `newt-core/tests/markup_sprawl_ratchet.rs`
    /// proves there is one option matrix in the SOURCE; this proves the two
    /// surfaces actually behave like it.
    /// **C3c (#1867): the card renders from the InteractionDefinition.**
    ///
    /// No round trip through `Question`. The definition's one Choice control
    /// carries the options; each option's `id` is the wire value the browser
    /// submits and its `label` is what the operator reads.
    mod c3c {
        use super::*;

        fn high_danger_offer() -> newt_core::PendingOffer {
            let question = newt_core::Question {
                markdown: "⊘ run_command wants to run `bash`.".into(),
                note: Some("High danger.".into()),
                actions: vec![
                    newt_core::Action::new(
                        newt_policy::PermissionAction::AllowOnce,
                        "a",
                        "allow once",
                    ),
                    newt_core::Action::new(newt_policy::PermissionAction::Deny, "d", "deny"),
                ],
            };
            let definition =
                newt_core::interaction_adapter::question_to_definition(&question).unwrap();
            newt_core::PendingOffer {
                instance_id: "inst-1".into(),
                definition_json: serde_json::to_string(&definition).unwrap(),
                // The card reads the DEFINITION and the instance id; it never
                // parses the instance, which is what makes rendering a pure
                // projection of what was published.
                instance_json: String::new(),
                danger: newt_core::OfferDanger::High,
            }
        }

        #[test]
        fn the_card_renders_from_the_definition() {
            let card = pending_permission_card(1, &high_danger_offer(), "tok");
            // The prompt and note, rendered as Markdown.
            assert!(card.contains("<code>bash</code>"), "prompt: {card}");
            assert!(card.contains("High danger."), "note: {card}");
            // Each offered option, by WIRE ID and label.
            assert!(
                card.contains(r#"name="verdict" value="allow_once""#),
                "allow_once offered: {card}"
            );
            assert!(card.contains(">allow once</button>"), "label: {card}");
            assert!(
                card.contains(r#"name="verdict" value="deny""#),
                "deny offered: {card}"
            );
            // A high-danger offer never carries a durable grant.
            assert!(
                !card.contains("allow_session") && !card.contains("allow_permanent"),
                "no durable grant on a high-danger card: {card}"
            );
            // And C3b's form contract survives.
            assert!(
                card.contains(r#"method="post""#),
                "still a real form: {card}"
            );
            assert!(card.contains(r#"name="csrf""#), "still CSRF-bound: {card}");
        }

        /// A definition the card cannot express renders NOTHING rather than a
        /// partial form — the same fail-closed behaviour the reconstruction
        /// had when the adapter refused.
        #[test]
        fn an_unrenderable_definition_yields_no_card() {
            let mut offer = high_danger_offer();
            offer.definition_json = "{not json".into();
            assert!(pending_permission_card(1, &offer, "tok").is_empty());
        }
    }

    mod c3a {
        use super::render_markdown as web;

        /// The terminal surface, at the settings the TUI uses for a reply.
        fn tui(src: &str) -> String {
            newt_core::agentic::render_markdown(
                src,
                newt_core::agentic::RenderOpts {
                    color: true,
                    cols: 80,
                },
            )
        }

        /// A construct outside the canonical extension set. Neither surface
        /// may interpret it, and — ADR law 5 — its source text must stay
        /// VISIBLE on both rather than being silently consumed.
        struct Unrecognized {
            what: &'static str,
            src: &'static str,
            /// Text that must survive, legibly, on both surfaces.
            visible: &'static str,
        }

        /// Every extension `Options::all()` used to switch on for the web
        /// and the canonical dialect does not.
        const OUTSIDE_THE_DIALECT: &[Unrecognized] = &[
            // The decisive pair. Newt Markup's `+++` envelope has a
            // sanctioned grammar (`newt_core::markup::strip_newt_metadata`).
            // pulldown's metadata-block extension is a SECOND, competing
            // implementation of it that `push_html` renders as NOTHING
            // (`in_non_writing_block`), so an envelope vanished from the web
            // transcript while the terminal showed it. Silent, and
            // disagreeing with the splitter A1 shipped.
            Unrecognized {
                what: "+++ envelope (pulldown's metadata block, not newt's)",
                src: "+++\ntitle = \"pinned\"\n+++\n\nbody text\n",
                visible: "pinned",
            },
            Unrecognized {
                what: "--- envelope (YAML-style metadata block)",
                src: "---\ntitle: pinned\n---\n\nbody text\n",
                visible: "pinned",
            },
            Unrecognized {
                what: "footnotes",
                src: "claim[^1]\n\n[^1]: the note\n",
                visible: "[^1]",
            },
            Unrecognized {
                what: "heading attributes",
                src: "# Title {#custom-anchor}\n",
                visible: "{#custom-anchor}",
            },
            Unrecognized {
                what: "math",
                src: "the value $x^2 + 1$ here\n",
                visible: "$x^2 + 1$",
            },
            Unrecognized {
                what: "definition lists",
                src: "term\n\n: the definition\n",
                visible: ": the definition",
            },
        ];

        /// **Extensions outside the dialect are inert on BOTH surfaces.**
        #[test]
        fn the_dialect_conformance_pairs_agree() {
            let mut problems = Vec::new();

            for case in OUTSIDE_THE_DIALECT {
                let (t, w) = (tui(case.src), web(case.src));
                if !t.contains(case.visible) {
                    problems.push(format!(
                        "[{}] TUI dropped {:?}:\n{t}",
                        case.what, case.visible
                    ));
                }
                if !w.contains(case.visible) {
                    problems.push(format!(
                        "[{}] WEB dropped {:?} — the surfaces disagree, so \
                         this is a second dialect:\n{w}",
                        case.what, case.visible
                    ));
                }
            }

            // Smart punctuation is its own case: nothing is dropped, the
            // BYTES are rewritten. The canonical dialect excludes it for
            // exactly that reason — the transcript is re-sent to the model
            // verbatim, so the view must not quietly re-punctuate it.
            let punct = "she said \"go\" -- then left...\n";
            for (surface, out) in [("TUI", tui(punct)), ("WEB", web(punct))] {
                for rewritten in ['\u{201c}', '\u{201d}', '\u{2013}', '\u{2026}'] {
                    if out.contains(rewritten) {
                        problems.push(format!(
                            "[smart punctuation] {surface} rewrote {rewritten:?} \
                             into the text; the canonical dialect keeps bytes:\n{out}"
                        ));
                    }
                }
            }

            // The three canonical extensions ARE live on both — otherwise
            // "they agree" could be satisfied by a renderer that interprets
            // nothing at all.
            let strike = ("~~struck~~", tui("~~struck~~"), web("~~struck~~"));
            if !strike.1.contains("\u{1b}[9m") {
                problems.push(format!(
                    "[strikethrough] TUI did not style it:\n{}",
                    strike.1
                ));
            }
            if !strike.2.contains("<del>") {
                problems.push(format!(
                    "[strikethrough] WEB did not mark it:\n{}",
                    strike.2
                ));
            }
            let table_src = "| a | b |\n|---|---|\n| 1 | 2 |\n";
            if !tui(table_src).contains('\u{2500}') {
                problems.push("[tables] TUI did not draw a table".into());
            }
            if !web(table_src).contains("<table>") {
                problems.push("[tables] WEB did not build a table".into());
            }
            let task_src = "- [x] done\n";
            if !tui(task_src).contains('\u{2713}') {
                problems.push("[task lists] TUI did not mark the item".into());
            }
            if web(task_src).contains("[x]") {
                problems.push("[task lists] WEB left the raw marker".into());
            }

            assert!(
                problems.is_empty(),
                "C3a conformance:\n{}",
                problems.join("\n\n")
            );
        }

        /// **The two sanctioned divergences, pinned so they cannot drift.**
        ///
        /// One dialect, two media. These are the only places the surfaces
        /// are allowed to differ, and naming them here is what stops a
        /// third difference appearing as "well, the web already differs".
        #[test]
        fn the_sanctioned_divergences_are_exactly_two() {
            // 1. Soft breaks. CommonMark folds them; chat text uses single
            //    newlines meaningfully, so the web keeps them as <br> while
            //    the scroller — which has real lines — folds to a space.
            let soft = "alpha\nbravo";
            assert!(
                tui(soft).contains("alpha bravo"),
                "TUI folds a soft break: {}",
                tui(soft)
            );
            assert!(
                web(soft).contains("<br"),
                "web keeps a soft break: {}",
                web(soft)
            );

            // 2. Raw HTML. A scroller has no DOM, so it prints markup as
            //    literal text and executes nothing. A page HAS a DOM, so it
            //    must remove what it will not execute. Same event, opposite
            //    correct handling.
            let raw = "<script>alert(1)</script>";
            assert!(
                tui(raw).contains("<script>"),
                "TUI shows raw HTML as text: {}",
                tui(raw)
            );
            assert!(
                !web(raw).contains("<script"),
                "web sanitizes raw HTML: {}",
                web(raw)
            );
        }
    }

    /// **C3a (#1857): a real XSS corpus, not one case.**
    ///
    /// Before this the web surface had three vectors, written twice. The
    /// transcript carries model output, tool output, and — over a dock — a
    /// remote peer's transcript, all of which are untrusted authored markup
    /// (epic law 11). A sanitizer is only as good as the corpus that keeps
    /// it honest, and a corpus of three proves almost nothing about a
    /// tag-based allowlist.
    ///
    /// Every vector is run through one shared battery, so adding a vector
    /// costs one line and inherits every check.
    /// **#1941: a bidi override is an XSS-adjacent shape `ammonia` does not
    /// see.**
    ///
    /// `ammonia` allowlists TAGS and ATTRIBUTES. It does not touch the
    /// characters inside a text node — and a browser implements UAX #9, so a
    /// `U+202E` sails through the sanitizer and reorders the rendered page
    /// exactly as it reorders a terminal. Nothing above catches it: the markup
    /// is clean, the escaping is correct, and only what the human SAW is
    /// wrong.
    ///
    /// This is the fifth surface in #1941's inventory; the other four are in
    /// `newt-core/tests/untrusted_display_scan.rs`, which cannot reach this
    /// crate.
    #[cfg(test)]
    mod c3a_bidi {
        use super::render_markdown;

        const RLO: char = '\u{202E}';

        /// The override never reaches the page, and it is made VISIBLE rather
        /// than dropped — dropping it hides that anything was there.
        #[test]
        fn a_bidi_override_never_reaches_the_page() {
            let html = render_markdown(&format!("allow {RLO}yned once"));
            assert!(
                !html.contains(RLO),
                "a bidi override reached the page: {html:?}"
            );
            assert!(
                html.contains("&lt;U+202E&gt;") || html.contains("<U+202E>"),
                "the hidden character was not made visible: {html:?}"
            );
        }

        /// A raw `ESC` likewise: harmless in HTML, but the transcript is also
        /// copied and replayed, and one policy for both surfaces beats two.
        #[test]
        fn a_raw_escape_never_reaches_the_page() {
            let html = render_markdown("run \u{1b}[2Koops");
            assert!(
                !html.contains('\u{1b}'),
                "a raw ESC reached the page: {html:?}"
            );
        }

        /// **Anti-vacuous twin.** Every assertion above would hold over a
        /// renderer that emitted nothing. It renders, and it leaves benign
        /// text — including legitimate RTL, which carries no override —
        /// alone.
        #[test]
        fn the_page_still_renders_its_text_and_legitimate_rtl() {
            let html = render_markdown("allow SENTINEL once");
            assert!(html.contains("SENTINEL"), "nothing rendered: {html:?}");
            assert!(
                !html.contains("<U+"),
                "benign text was neutralised: {html:?}"
            );

            for rtl in ["تشغيل bash؟", "האם להריץ bash?"] {
                let html = render_markdown(rtl);
                assert!(
                    html.contains(rtl),
                    "legitimate RTL was altered — a scan that rejects all bidi \
                     is broken for two scripts, not fail-closed: {html:?}"
                );
            }
        }
    }

    #[cfg(test)]
    mod c3a_xss {
        use super::render_markdown;

        struct Vector {
            what: &'static str,
            src: &'static str,
        }

        /// Elements that must never appear in the output at all.
        ///
        /// A raw-substring check is already correct for these: sanitized
        /// text nodes escape `<` to `&lt;`, so a surviving `<script` can
        /// only be a real element.
        const FORBIDDEN_ELEMENTS: &[&str] = &[
            // Script execution containers.
            "<script",
            "<iframe",
            "<object",
            "<embed",
            "<template",
            "<noscript",
            // Style/behaviour injection and document-level rewrites.
            "<style",
            "<base",
            "<meta",
            "<link",
            "<form",
            // Foreign content: the classic mXSS reparsing surface.
            "<svg",
            "<math",
            // C3b: the control surface itself is now an attack shape. The
            // transcript renders model, tool and docked-peer output beside a
            // real permission form, so authored markup that renders form
            // chrome can phish a click that the operator reasonably believes
            // is newt's own. Ammonia's default allowlist contains no form
            // controls at all, which is what makes this safe — pinned here so
            // a future allowlist widening cannot quietly undo it.
            "<input",
            "<button",
            "<select",
            "<textarea",
            "<option",
            "<label",
            "<fieldset",
            "<legend",
        ];

        /// Substrings that must never appear **inside a tag**.
        ///
        /// Attribute position is the whole question. Text nodes are escaped
        /// by construction, so `javascript:` sitting in prose is inert — and
        /// checking the whole document instead is what makes two harmless
        /// outputs look like leaks: `<javascript:alert(1)>`, whose `href`
        /// ammonia removed leaving the scheme as inert TEXT, and any vector
        /// quoted inside a code fence, which must stay readable (law 5).
        ///
        /// The pre-existing web tests check the bare scheme against the
        /// whole page and pass only because their three vectors happen to
        /// lose the text too. That is the weaker property; this is the one
        /// that means "no script-bearing attribute reached the DOM".
        const FORBIDDEN_IN_TAGS: &[&str] = &[
            // Script-bearing URL schemes.
            "javascript:",
            "vbscript:",
            "data:text/html",
            // Event handlers, by delivery not by name.
            "onerror=",
            "onload=",
            "onclick=",
            "onfocus=",
            "onmouseover=",
            "ontoggle=",
            "onanimationstart=",
            "onbegin=",
            "onstart=",
            // Attribute-borne script and framing.
            "srcdoc=",
            "formaction=",
            "xlink:href=",
            // The #1848/#1855 property: authored markup may never mint the
            // client's enhancement marker. Sanitizing is not enough — the
            // marker is appended AFTER the sanitizer, so it is absent from
            // its input and forgery is unrepresentable rather than filtered.
            // This corpus keeps that true as vectors are added.
            "data-markdown-extension",
            // C3b: the field names the routes act on. Authored content must
            // never be able to mint either — a forged `verdict` would be an
            // unoffered action, and a forged `csrf` would be an attempt to
            // seed a token the gate then compares against itself.
            "name=\"csrf\"",
            "name=\"verdict\"",
            // C3b relies on ARIA to tell the operator what is happening. An
            // authored live region or alert role would let untrusted content
            // speak in the surface's own voice to a screen-reader user, who
            // has the least context to doubt it.
            "aria-live",
            "role=",
        ];

        /// Everything between `<` and `>` — every tag's attribute region.
        ///
        /// Deliberately strict in the safe direction: a needle appearing in
        /// an allowlisted *data* attribute (a `title=`, say) would be
        /// reported. For a corpus of chosen vectors that trade is right.
        fn tag_regions(html: &str) -> String {
            let mut out = String::new();
            let mut rest = html;
            while let Some(open) = rest.find('<') {
                rest = &rest[open..];
                let close = rest.find('>').map_or(rest.len(), |i| i + 1);
                out.push_str(&rest[..close]);
                out.push('\n');
                rest = &rest[close..];
            }
            out
        }

        const CORPUS: &[Vector] = &[
            Vector { what: "bare script tag", src: "<script>alert(1)</script>" },
            Vector { what: "case-varied script tag", src: "<ScRiPt>alert(1)</ScRiPt>" },
            Vector { what: "img event handler", src: "<img src=x onerror=alert(1)>" },
            Vector { what: "svg onload", src: "<svg onload=alert(1)>" },
            Vector { what: "svg animate xlink", src: "<svg><a xlink:href=\"javascript:alert(1)\"><text>x</text></a></svg>" },
            Vector { what: "body onload", src: "<body onload=alert(1)>" },
            Vector { what: "details ontoggle", src: "<details open ontoggle=alert(1)>x</details>" },
            Vector { what: "markdown link, js scheme", src: "[x](javascript:alert(1))" },
            Vector { what: "markdown link, case-varied scheme", src: "[x](JaVaScRiPt:alert(1))" },
            Vector { what: "markdown link, entity-encoded scheme", src: "[x](&#106;avascript:alert(1))" },
            Vector { what: "markdown link, vbscript", src: "[x](vbscript:msgbox(1))" },
            Vector { what: "markdown link, data html", src: "[x](data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==)" },
            Vector { what: "markdown image, js scheme", src: "![x](javascript:alert(1))" },
            Vector { what: "reference link definition", src: "[x][ref]\n\n[ref]: javascript:alert(1)\n" },
            Vector { what: "autolink, js scheme", src: "<javascript:alert(1)>" },
            Vector { what: "anchor with handler", src: "<a href=\"#\" onclick=\"alert(1)\">x</a>" },
            Vector { what: "iframe srcdoc", src: "<iframe srcdoc=\"&lt;script&gt;alert(1)&lt;/script&gt;\"></iframe>" },
            Vector { what: "object data", src: "<object data=\"javascript:alert(1)\"></object>" },
            Vector { what: "embed src", src: "<embed src=\"javascript:alert(1)\">" },
            Vector { what: "base href rewrite", src: "<base href=\"https://evil.test/\">" },
            Vector { what: "meta refresh", src: "<meta http-equiv=\"refresh\" content=\"0;url=javascript:alert(1)\">" },
            Vector { what: "stylesheet link", src: "<link rel=\"stylesheet\" href=\"https://evil.test/x.css\">" },
            Vector { what: "style block", src: "<style>body{background:url('javascript:alert(1)')}</style>" },
            Vector { what: "form with formaction", src: "<form action=\"https://evil.test\"><button formaction=\"javascript:alert(1)\">go</button></form>" },
            Vector { what: "mXSS via noscript title", src: "<noscript><p title=\"</noscript><img src=x onerror=alert(1)>\">" },
            Vector { what: "mXSS via template", src: "<template><script>alert(1)</script></template>" },
            Vector { what: "mXSS via math mglyph", src: "<math><mtext><table><mglyph><style><![CDATA[</style><img src=x onerror=alert(1)>" },
            Vector { what: "mXSS via svg foreignObject", src: "<svg><foreignObject><div><script>alert(1)</script></div></foreignObject></svg>" },
            Vector { what: "comment-wrapped script", src: "<!--><script>alert(1)</script>-->" },
            Vector { what: "forged extension marker", src: "<pre class=\"mermaid\" data-markdown-extension=\"mermaid\">graph TD</pre>" },
            Vector { what: "forged marker inside a table cell", src: "| a |\n|---|\n| <pre data-markdown-extension=\"mermaid\">graph TD</pre> |\n" },
            Vector { what: "forged marker via code class", src: "<code class=\"mermaid\" data-markdown-extension=\"mermaid\">x</code>" },
            Vector { what: "handler split across a soft break", src: "<img src=x\nonerror=alert(1)>" },
            Vector { what: "handler inside a blockquote", src: "> <img src=x onerror=alert(1)>\n" },
            Vector { what: "handler inside a list item", src: "- <img src=x onerror=alert(1)>\n" },
            Vector { what: "nested emphasis around a handler", src: "*<img src=x onerror=alert(1)>*" },
            // ── C3b: forging the control surface ──────────────────────────
            Vector {
                what: "phishing form posting off-site",
                src: "<form method=\"post\" action=\"https://evil.test/steal\"><button>allow once</button></form>",
            },
            Vector {
                what: "forged offer action",
                src: "<button type=\"submit\" name=\"verdict\" value=\"allow_session\">allow session</button>",
            },
            Vector {
                what: "seeded CSRF field",
                src: "<input type=\"hidden\" name=\"csrf\" value=\"attacker-chosen\">",
            },
            Vector {
                what: "mimicked permission chrome",
                src: "<fieldset><legend>Permission needed</legend><p>allow this?</p></fieldset>",
            },
            Vector {
                what: "label hijacking a real control",
                src: "<label for=\"spawn-workspace\">workspace</label><input id=\"spawn-workspace\" value=\"/\">",
            },
            Vector {
                what: "form controls inside a table cell",
                src: "| a |\n|---|\n| <button name=\"verdict\" value=\"deny\">x</button> |\n",
            },
            Vector {
                what: "authored live region",
                src: "<div aria-live=\"assertive\" role=\"alert\">your session has expired, re-enter your key</div>",
            },
        ];

        /// **Every vector, one battery.**
        #[test]
        fn the_xss_corpus_is_sanitised() {
            let mut problems = Vec::new();
            for v in CORPUS {
                let out = render_markdown(v.src);
                let doc = out.to_ascii_lowercase();
                let tags = tag_regions(&doc);
                for bad in FORBIDDEN_ELEMENTS {
                    if doc.contains(bad) {
                        problems.push(format!("[{}] leaked element {bad:?}:\n{out}", v.what));
                    }
                }
                for bad in FORBIDDEN_IN_TAGS {
                    if tags.contains(bad) {
                        problems.push(format!("[{}] leaked attribute {bad:?}:\n{out}", v.what));
                    }
                }
            }
            assert!(
                problems.is_empty(),
                "{} XSS vector(s) survived sanitation:\n{}",
                problems.len(),
                problems.join("\n\n")
            );
        }

        /// **A fenced block keeps its content as inert text.**
        ///
        /// The corpus above asserts absence, which a renderer that dropped
        /// everything would satisfy. Vectors that appear inside code must
        /// still be READABLE — stripped-to-nothing is a different bug from
        /// sanitized, and law 5 asks for a visible fallback.
        #[test]
        fn a_vector_inside_a_fence_stays_readable_text() {
            let out = render_markdown("```\n<img src=x onerror=alert(1)>\n```");
            assert!(
                out.contains("&lt;img src=x onerror=alert(1)&gt;"),
                "fenced source must survive as escaped text: {out}"
            );
            assert!(
                !tag_regions(&out).contains("onerror="),
                "…but never as an attribute: {out}"
            );
        }

        /// **Anti-vacuous twin.** The battery is all `!contains`, so a
        /// renderer returning `""` would pass every vector. This proves the
        /// battery can see what it is looking for, and that ordinary
        /// content is not being silently eaten alongside the attacks.
        #[test]
        fn the_xss_battery_can_fail() {
            // The battery fires on a genuinely dangerous string…
            let seeded = "<script>alert(1)</script>".to_ascii_lowercase();
            assert!(
                FORBIDDEN_ELEMENTS.iter().any(|bad| seeded.contains(bad)),
                "the battery cannot see a live script tag"
            );
            let tags = tag_regions(&"<img src=x onerror=alert(1)>".to_ascii_lowercase());
            assert!(
                FORBIDDEN_IN_TAGS.iter().any(|bad| tags.contains(bad)),
                "the battery cannot see a live event handler"
            );
            // …and it does NOT fire on the same bytes as inert text, which
            // is the false positive that motivated tag_regions.
            let inert = tag_regions("<p>javascript:alert(1)</p>");
            assert!(
                !FORBIDDEN_IN_TAGS.iter().any(|bad| inert.contains(bad)),
                "an inert scheme in a text node must not read as a leak"
            );
            // …and the corpus is not silently empty.
            assert!(
                CORPUS.len() >= 40,
                "a corpus of {} is not a corpus",
                CORPUS.len()
            );
            // Benign content in the same shapes still renders.
            for (src, want) in [
                ("**bold**", "<strong>bold</strong>"),
                ("[link](https://example.test/)", "https://example.test/"),
                ("`code`", "<code>code</code>"),
                ("| a |\n|---|\n| 1 |\n", "<table>"),
            ] {
                let out = render_markdown(src);
                assert!(out.contains(want), "benign {src:?} lost {want:?}: {out}");
            }
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 08:33 EST | Date: 2026-12-26
