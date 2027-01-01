use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// #719: default line window for `read_file`'s **model-facing** payload. The
/// on-screen display is capped separately; this bounds what enters the model's
/// context, so one read of a 15k-line file (e.g. `newt-tui/src/lib.rs`) can no
/// longer saturate a small local model's window and abandon the task.
const DEFAULT_READ_LIMIT: usize = 2_000;

/// The pager and the member hook must agree on omitted and zero counts.
pub(super) fn read_limit(limit: Option<usize>) -> usize {
    limit.filter(|&l| l > 0).unwrap_or(DEFAULT_READ_LIMIT)
}

/// #726: default token budget for any tool's **model-facing** payload, mirroring
/// Codex's `exec_command.max_output_tokens` (default 10k). One shared budget
/// caps BOTH `read_file` (via [`paginate_read`]'s char backstop) and
/// `run_command` (via [`cap_model_output`] around the shell envelope), so a
/// verbose command can no longer flood the window — the same failure mode #719
/// closed for `read_file`. Overridable by `[tools] max_output_tokens` in config;
/// see [`set_max_output_tokens`].
pub(super) const DEFAULT_MAX_OUTPUT_TOKENS: usize = 10_000;
const DEFAULT_OUTPUT_HEAD_TOKENS: usize = 1_500;

/// Conservative chars/token used to SIZE the output cap (distinct from the 4
/// chars/token *estimate*). Dense tool output — hex dumps, base64, minified
/// JSON, columnar data — tokenizes far denser than the prose-derived 4 c/t
/// heuristic (observed ~3.3 c/t on Terminal-Bench `run_command` output), so a
/// "10k-token" cap sized at 4 c/t (40k chars) really admits ~12k+ real tokens
/// and can overrun a served window on its own. Sizing the cap at a conservative
/// 3 c/t (30k chars for a 10k budget) keeps a single capped result at/under its
/// token budget even for dense content — making a single-oversized-result
/// context overflow unrepresentable rather than something the loop must recover
/// from after the fact. Overridable by `[tools] output_cap_chars_per_token`.
pub(super) const DEFAULT_OUTPUT_CAP_CHARS_PER_TOKEN: usize = 3;

/// Process-wide model-facing output budget, in tokens. Defaults to
/// [`DEFAULT_MAX_OUTPUT_TOKENS`]; the resolved `[tools] max_output_tokens`
/// config value is pushed here at the runtime-application entry
/// (`Config::apply_runtime_settings`) so the tool loop never re-reads config
/// from disk. This is
/// the v1 (three-Cs "working code first") seam: a const default with the config
/// override wired at the entry, rather than threading a new `usize` through
/// `ChatCtx` + `execute_tool` + every call site (≈60, mostly tests). Follow-up:
/// thread it per-session like `tool_output_lines` once warranted.
static MAX_OUTPUT_TOKENS: AtomicUsize = AtomicUsize::new(DEFAULT_MAX_OUTPUT_TOKENS);
static OUTPUT_HEAD_TOKENS: AtomicUsize = AtomicUsize::new(DEFAULT_OUTPUT_HEAD_TOKENS);
static OUTPUT_CAP_CHARS_PER_TOKEN: AtomicUsize =
    AtomicUsize::new(DEFAULT_OUTPUT_CAP_CHARS_PER_TOKEN);

/// Set the process-wide model-facing output budget (tokens). Called from
/// `Config::apply_runtime_settings` with the resolved `[tools]
/// `max_output_tokens`. `0` means "no cap" — see [`cap_model_output`] /
/// [`paginate_read`].
pub fn set_max_output_tokens(max_tokens: usize) {
    MAX_OUTPUT_TOKENS.store(max_tokens, Ordering::Relaxed);
}

/// Set the head allocation for oversized `run_command` output. The tail gets
/// the remaining budget. `0` means pure-tail; values greater than the max output
/// budget are clamped by [`cap_model_output`].
pub fn set_output_head_tokens(head_tokens: usize) {
    OUTPUT_HEAD_TOKENS.store(head_tokens, Ordering::Relaxed);
}

/// The active model-facing output budget (tokens). [`DEFAULT_MAX_OUTPUT_TOKENS`]
/// until [`set_max_output_tokens`] overrides it.
pub(super) fn max_output_tokens() -> usize {
    MAX_OUTPUT_TOKENS.load(Ordering::Relaxed)
}

pub(super) fn output_head_tokens() -> usize {
    OUTPUT_HEAD_TOKENS.load(Ordering::Relaxed)
}

/// Set the conservative chars/token used to size the output cap. Called from
/// `Config::apply_runtime_settings` with `[tools]
/// `output_cap_chars_per_token`. Clamped to a minimum of 1 by
/// [`crate::tokens::TokenEstimation::new`] at the use site.
pub fn set_output_cap_chars_per_token(chars_per_token: usize) {
    OUTPUT_CAP_CHARS_PER_TOKEN.store(chars_per_token, Ordering::Relaxed);
}

/// The active conservative chars/token for cap sizing.
/// [`DEFAULT_OUTPUT_CAP_CHARS_PER_TOKEN`] until overridden.
pub(super) fn output_cap_chars_per_token() -> usize {
    OUTPUT_CAP_CHARS_PER_TOKEN.load(Ordering::Relaxed)
}

/// The [`crate::tokens::TokenEstimation`] used to SIZE the cap — the conservative
/// [`output_cap_chars_per_token`] ratio, NOT the 4 c/t context estimate. The
/// single owner of the cap ratio: `cap_model_output`, `paginate_read`, AND the
/// `run_command` spill gate all size from this, so the spill decision ("will the
/// cap truncate this?") can never diverge from what the cap actually does.
pub(super) fn cap_estimator() -> crate::tokens::TokenEstimation {
    crate::tokens::TokenEstimation::new(output_cap_chars_per_token())
}

/// Should a `run_command` result's FULL output be spilled (redacted → recoverable
/// via `memory_fetch` with `{"address":"spill:<id>"}`) before the model-facing head/tail cap?
///
/// Pure so it can be unit-tested with an explicit `max_tokens` (the caller reads
/// the process-global). Spilling is only meaningful when `tool_offload` is on and
/// there is a budget (`max_tokens != 0`). Two independent triggers:
/// - **over model budget** — sized with [`cap_estimator`], the SAME conservative
///   ratio the cap uses, so anything the cap will truncate is spilled first (they
///   can never diverge and silently drop the elided middle).
/// - **over spill budget** — the raw output already exceeds
///   [`crate::agentic::content_spill::TOOL_RESULT_SPILL_CAP`] chars.
pub(super) fn should_spill_full_output(
    out_bytes: usize,
    out_chars: usize,
    max_tokens: usize,
    tool_offload: bool,
) -> bool {
    if max_tokens == 0 || !tool_offload {
        return false;
    }
    let over_model_budget = cap_estimator().tokens_for_chars(out_bytes) > max_tokens;
    let over_spill_budget = out_chars > crate::agentic::content_spill::TOOL_RESULT_SPILL_CAP;
    over_model_budget || over_spill_budget
}

/// #726/#945: cap a tool's **model-facing** output to `max_tokens`' worth of
/// chars, estimated with the default chars/token heuristic
/// ([`crate::tokens::TokenEstimation`], 4 chars/token — the same constant the
/// context estimator uses). Oversized output is rendered as head+tail rather
/// than head-only so command summaries and failures at the end survive. A small
/// output (or `max_tokens == 0`, meaning no cap) passes through verbatim. Pure
/// (no fs / no global) — unit-tested directly.
pub(super) fn cap_model_output(text: &str, max_tokens: usize) -> String {
    cap_model_output_with_handle(text, max_tokens, output_head_tokens(), None)
}

pub(super) fn cap_model_output_with_handle(
    text: &str,
    max_tokens: usize,
    head_tokens: usize,
    spill_id: Option<&str>,
) -> String {
    let hint = spill_id.map(crate::agentic::content_spill::tool_output_retrieval_hint);
    cap_with_hint(text, max_tokens, head_tokens, hint.as_deref())
}

fn cap_with_hint(text: &str, max_tokens: usize, head_tokens: usize, hint: Option<&str>) -> String {
    // Size the cap with the CONSERVATIVE ratio, not the 4 c/t context estimate:
    // dense output tokenizes denser, so a cap sized at 4 c/t admits more real
    // tokens than its budget. Using the conservative ratio for BOTH the
    // over-budget test and the char budget caps dense content sooner and tighter.
    let est = cap_estimator();
    if max_tokens == 0 || est.tokens_for_chars(text.len()) <= max_tokens {
        // A caller-selected view can be small while its retained source is
        // larger. An existing handle must remain discoverable in either case.
        return match hint {
            Some(hint) => format!("{text}\n\n{hint}"),
            None => text.to_string(),
        };
    }
    let max_chars = est.chars_for_tokens(max_tokens);
    let head_tokens = head_tokens.min(max_tokens);
    let head_chars = est.chars_for_tokens(head_tokens).min(max_chars);
    let tail_chars = max_chars.saturating_sub(head_chars);
    let total_chars = text.chars().count();
    let shown_chars = head_chars.saturating_add(tail_chars).min(total_chars);
    let elided = total_chars.saturating_sub(shown_chars);
    let head = take_chars(text, head_chars);
    let tail = take_tail_chars(text, tail_chars);
    let marker = match hint {
        Some(hint) => format!("[… {elided} chars elided (head+tail shown). {hint} …]"),
        None => format!(
            "[… {elided} chars elided (head+tail shown; ~{max_tokens} token budget). \
             Narrow the command or use a more specific grep/filter if needed …]"
        ),
    };
    format!("{head}\n\n{marker}\n\n{tail}")
}

fn take_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn take_tail_chars(text: &str, max_chars: usize) -> String {
    let mut chars: Vec<char> = text.chars().rev().take(max_chars).collect();
    chars.reverse();
    chars.into_iter().collect()
}

/// Process-lifetime random key for the pagination MAC. Two UUID v4 values give
/// 32 bytes of OS randomness without adding a new dependency (uuid v4 is already
/// a dep and uses getrandom internally). The model never sees this key; it only
/// ever sees the 32-hex truncated tag in the footer.
fn page_mac_key() -> &'static [u8; 32] {
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    KEY.get_or_init(|| {
        let a = uuid::Uuid::new_v4();
        let b = uuid::Uuid::new_v4();
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(a.as_bytes());
        key[16..].copy_from_slice(b.as_bytes());
        key
    })
}

/// The MAC input encoding's version. Bump this if the field order, framing,
/// or hash ever changes — a key is process-lifetime anyway (no tag survives
/// a restart), so this exists to make the encoding self-describing and
/// intentional, not to support cross-version verification.
const PAGE_MAC_VERSION: u8 = 0x01;

/// Compute the 32-hex MAC tag that authenticates a single pagination footer.
///
/// A keyed-BLAKE3 MAC over a documented, versioned, length-prefixed field
/// encoding — an authentication tag, not a content identity: it proves the
/// footer was minted by THIS process for exactly these inputs, under a
/// process-lifetime secret key the model never sees. It is not a
/// content-addressable id (those are public and reproducible by anyone;
/// this tag is reproducible only by code holding the key).
///
/// Encoding (all integers little-endian `u64`): version byte, then for each
/// variable-length field a length prefix followed by its bytes — no
/// separator byte is needed once lengths are explicit, unlike a fixed
/// delimiter, which a value containing that delimiter could exploit to
/// shift field boundaries.
fn page_mac_tag(
    path: &str,
    first_line: usize,
    char_offset_in: usize,
    body: &[u8],
    next_offset: usize,
    next_char_offset: usize,
) -> String {
    let mut h = blake3::Hasher::new_keyed(page_mac_key());
    h.update(&[PAGE_MAC_VERSION]);
    h.update(&(path.len() as u64).to_le_bytes());
    h.update(path.as_bytes());
    h.update(&(first_line as u64).to_le_bytes());
    h.update(&(char_offset_in as u64).to_le_bytes());
    h.update(&(body.len() as u64).to_le_bytes());
    h.update(body);
    h.update(&(next_offset as u64).to_le_bytes());
    h.update(&(next_char_offset as u64).to_le_bytes());
    let digest = h.finalize();
    digest.as_bytes()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Verify whether `tag` is the correct MAC for the given footer parameters.
/// Called by `prune.rs`; the key lives here, so verification is here too.
///
/// What this proves: `tag` could only have been minted by this process for
/// exactly this `(path, first_line, char_offset_in, body, next_offset,
/// next_char_offset)` tuple. What it does NOT prove: that the footer
/// belongs to the CURRENT `read_file` call rather than being a byte-for-byte
/// copy of an earlier real footer that ended up in the file's own source
/// content (e.g. a paginated page saved back to the same path and later
/// read WHOLE) — a replay reproduces every input this check sees, so it
/// verifies too. That specific replay is caught at the whole-file
/// passthrough call site in [`paginate_read_from`], which treats a
/// verifying tag on the content's OWN final line as reason to disambiguate
/// explicitly rather than as proof of current-call origin.
pub(crate) fn verify_page_tag(
    path: &str,
    first_line: usize,
    char_offset_in: usize,
    body: &str,
    next_offset: usize,
    next_char_offset: usize,
    tag: &str,
) -> bool {
    page_mac_tag(
        path,
        first_line,
        char_offset_in,
        body.as_bytes(),
        next_offset,
        next_char_offset,
    ) == tag
}

/// Window + cap a file's contents for `read_file`'s model-facing payload (#719,
/// #726). Returns lines `[offset, offset+limit)` (1-based `offset`, default 1;
/// `limit` default [`DEFAULT_READ_LIMIT`]), with the char backstop derived from
/// the shared token budget (`max_output_tokens` × chars/token — #726, replacing
/// #719's hardcoded 100k so both tools share one budget). A footer points at the
/// next window so the model paginates instead of drowning. A whole-file read
/// that fits both caps is returned verbatim (exact bytes). `max_output_tokens ==
/// 0` disables the char backstop (only the line window applies). Pure (no fs) —
/// unit-tested directly. Test-only: every production call site now threads an
/// explicit `char_offset` through [`paginate_read_from`] directly.
#[cfg(test)]
pub(super) fn paginate_read(
    contents: &str,
    offset: Option<usize>,
    limit: Option<usize>,
    max_output_tokens: usize,
) -> String {
    paginate_read_from("", contents, offset, limit, max_output_tokens, None)
}

/// [`paginate_read`] with an optional `char_offset`: the character position
/// WITHIN the `offset` line to resume from. `offset` still picks the LINE;
/// `char_offset` narrows to a character position inside that one line. This
/// is how a single line longer than the char budget stays paginated under
/// the cap instead of either being cut with no exact resume point (the
/// pre-#2553 bug) or emitted whole, unbounded (round 1's bug, #2563: unbounded
/// with offload off, and an infinite re-spill loop with offload on, since the
/// whole-line page re-exceeds the spill cap every time). `char_offset` is
/// deliberately NOT part of `read_file`'s public schema (see
/// `tools/catalog.rs`) — the model learns it only from a page's own footer,
/// which is the one place it is ever correct to use.
///
/// `path` is included in the footer's MAC tag so `prune.rs` can verify that the
/// footer originated from this process's own producer and was not synthesised
/// from source content that happens to match the footer grammar.
pub(crate) fn paginate_read_from(
    path: &str,
    contents: &str,
    offset: Option<usize>,
    limit: Option<usize>,
    max_output_tokens: usize,
    char_offset: Option<usize>,
) -> String {
    let max_chars = if max_output_tokens == 0 {
        usize::MAX
    } else {
        // Conservative cap sizing (see `cap_estimator`): dense files (data,
        // base64, minified) tokenize denser than 4 c/t, so the char backstop
        // uses the conservative ratio to keep the model-facing payload under
        // its token budget.
        cap_estimator().chars_for_tokens(max_output_tokens)
    };
    let total = contents.lines().count();
    let start = offset.filter(|&o| o > 0).unwrap_or(1); // 1-based
    let limit = read_limit(limit);
    let char_offset = char_offset.unwrap_or(0);
    // Common case: a whole-file read that fits both caps → return verbatim.
    if char_offset == 0 && start == 1 && limit >= total && contents.len() <= max_chars {
        // #2638 review round 6 (P2): a genuine paginated page (body + its
        // real, MAC-verifying footer) saved back to THIS path and then read
        // WHOLE reproduces every MAC input, so the tag verifies even though
        // the bracketed line is now real source, not this call's metadata
        // (`verify_page_tag`'s doc comment names this exact replay). Append
        // a plain disambiguating line — NOT a footer (no `FOOTER_MARKER`
        // text, so `prune.rs` never strips it) — so the page stays source
        // and the summary counts every line, including the bracketed one.
        if crate::prune::final_line_is_a_verified_pagination_footer(contents, path, 1, 0) {
            return format!("{contents}{REPLAY_DISAMBIGUATOR}");
        }
        return contents.to_string();
    }
    let start0 = start - 1;
    if start0 >= total {
        return format!("(offset {start} is past end of file — {total} lines total)");
    }
    let mut lines = contents.lines().skip(start0);
    let first_line_full = lines.next().expect("start0 < total, checked above");
    let first_line_chars = first_line_full.chars().count();
    // An out-of-range char_offset on the LAST line clamps to "" with no
    // footer (nothing after it to name), which is ambiguous to the model:
    // empty content, or a failure? Say so explicitly, mirroring the
    // "offset past end of file" message above.
    if char_offset > 0 && char_offset >= first_line_chars && start0 + 1 == total {
        return format!(
            "(char_offset {char_offset} is past the end of line {start}, which has \
             {first_line_chars} chars; call read_file with offset={} to continue)",
            start + 1
        );
    }
    // char_offset resumes mid-way through the `start` line only; every other
    // line in the window is taken in full.
    let first_line_body: String = if char_offset > 0 {
        first_line_full.chars().skip(char_offset).collect()
    } else {
        first_line_full.to_string()
    };
    let rest: Vec<&str> = lines.take(limit.saturating_sub(1)).collect();
    let end = start0 + 1 + rest.len(); // 1-based last line shown == end
    let mut body = first_line_body;
    for line in &rest {
        body.push('\n');
        body.push_str(line);
    }
    let char_capped = body.len() > max_chars;
    // The last line shown WHOLE, when the char cap cut on a line boundary.
    let mut whole_through = None;
    // Set when the cut lands mid-way through the `start` line itself, with no
    // earlier newline to land on: (line number, char position to resume from).
    let mut mid_line = None;
    if char_capped {
        let mut cut = max_chars;
        while cut > 0 && !body.is_char_boundary(cut) {
            cut -= 1;
        }
        // Cut on the last whole line when there is one, so the footer can name
        // the exact line to resume from. A single line longer than the cap
        // (minified, base64, one huge log line) has no earlier boundary in
        // `body` — the cut lands inside the `start` line's own content, which
        // can only happen before any `rest` line's newline. Resume with
        // `char_offset` at the exact cut point instead of either losing the
        // remainder (pre-#2553) or emitting the whole line unbounded (#2563).
        match body[..cut].rfind('\n') {
            Some(newline) => {
                body.truncate(newline);
                // `split` counts a kept blank last line, matching the footer
                // check in `prune` (#1761).
                whole_through = Some(start0 + body.split('\n').count());
            }
            None => {
                let emitted_chars = body[..cut].chars().count();
                let next_char_offset = char_offset + emitted_chars;
                body.truncate(cut);
                if next_char_offset >= first_line_chars {
                    // Cut landed exactly at the line's end (needs `rest`
                    // NON-empty — there is more file after this line for the
                    // footer to point at; when `rest` is empty the file is
                    // exhausted and there is nothing to resume). The whole
                    // `start` line WAS shown, so the last whole line shown is
                    // `start` itself (`start0 + 1`), not `start0` — using
                    // `start0` pointed the footer one line too early, back at
                    // this same line, looping forever when its length is an
                    // exact multiple of the cap.
                    whole_through = Some(start0 + 1);
                } else {
                    mid_line = Some((start, next_char_offset));
                }
            }
        }
    }
    let footer = if let Some((line, next_char_offset)) = mid_line {
        let tag = page_mac_tag(
            path,
            start,
            char_offset,
            body.as_bytes(),
            line,
            next_char_offset,
        );
        Some(format!(
            "payload truncated to {max_chars} chars (~{max_output_tokens} tokens); line {line} \
             continues: call read_file with offset={line} char_offset={next_char_offset} to \
             continue page={tag}"
        ))
    } else if let Some(last) = whole_through {
        let next = last + 1;
        let tag = page_mac_tag(path, start, char_offset, body.as_bytes(), next, 0);
        Some(format!(
            "payload truncated to {max_chars} chars (~{max_output_tokens} tokens) at line \
             {last} of {total}; call read_file with offset={next} to continue page={tag}"
        ))
    } else if end < total {
        let next = end + 1;
        let tag = page_mac_tag(path, start, char_offset, body.as_bytes(), next, 0);
        Some(format!(
            "showing lines {start}-{end} of {total}; \
             call read_file with offset={next} to continue page={tag}"
        ))
    } else {
        None
    };
    match footer {
        Some(f) => format!("{body}\n\n[{f}]"),
        // A final-range read (to EOF, no truncation) carries no footer of its
        // own — but the SAME replay the whole-file branch above guards
        // against applies here too: a genuine earlier page saved back to
        // this path and read from its real starting coordinates reproduces
        // every MAC input (#2638 review round 6, finding 2). Use the call's
        // actual incoming coordinates, not the whole-file 1/0 (finding 2's
        // "any unframed return" also covers this one).
        None => {
            if crate::prune::final_line_is_a_verified_pagination_footer(
                &body,
                path,
                start,
                char_offset,
            ) {
                format!("{body}{REPLAY_DISAMBIGUATOR}")
            } else {
                body
            }
        }
    }
}

/// Appended (never as a bracketed footer: no `FOOTER_MARKER`-shaped text,
/// so `prune.rs` never strips it as pagination metadata) when a page's own
/// final line verifies as a copy of an earlier, genuine pagination footer
/// for the same path — disambiguating "this is now real source" from "this
/// is live resume metadata" (#2638 review round 6).
pub(crate) const REPLAY_DISAMBIGUATOR: &str =
    "\n[end of file: the bracketed line above is part of the file]";

/// #1761: what one `read_file` page may cost. Today's size always bounds it;
/// when the loop knows the input budget still free in the request, `room`
/// bounds it too, priced the way the pre-send gate prices the request.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PageBudget {
    pub(crate) tool_offload: bool,
    pub(crate) room: Option<ReadRoom>,
}

/// Input budget left for one more tool result, in the gate's estimate tokens
/// (already calibrated down), and the estimator the gate prices with.
/// `reserve` is what the loop's next send can add; every page is charged it
/// (#1761).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReadRoom {
    pub(crate) tokens: usize,
    /// The room the next step has: the budget less the irreducible part,
    /// without this round's results. A read refused for want of room can be
    /// retried there only if this, less the reserve, holds a useful page.
    pub(crate) next_step: usize,
    pub(crate) reserve: usize,
    /// Room for a result that leaves the request whole: no compaction runs
    /// before the next send, so no marker comes. `0` when that is not known.
    pub(crate) whole: usize,
    pub(crate) estimation: crate::tokens::TokenEstimation,
}

impl From<bool> for PageBudget {
    fn from(tool_offload: bool) -> Self {
        Self {
            tool_offload,
            room: None,
        }
    }
}

/// Chars a tool message adds around its content (`{"role":"tool","content":…}`
/// plus a call id on the OpenAI wires).
const TOOL_MESSAGE_CHARS: usize = 128;

/// Below this many output-cap tokens a page is not worth serving: its footer
/// would outweigh its content (#1761).
const MIN_PAGE_TOKENS: usize = 64;

impl ReadRoom {
    /// The most a result may cost: the room less the reserve, or the room
    /// with no compaction, whichever is larger.
    pub(crate) fn limit(&self) -> usize {
        self.tokens.saturating_sub(self.reserve).max(self.whole)
    }

    /// #1761. CSS and MIME data can take twice the per-character price of
    /// earlier prose. Reserve that margin before even the first page. Pass the
    /// same full room to the command preview, which applies the margin itself.
    pub(crate) fn for_turn(self, windowed: bool, reply_room: &mut Option<Self>) -> Self {
        if !windowed {
            return self;
        }
        *reply_room = Some(self);
        let target = (self.limit() / 2).max(Self::notice_bound(self.estimation));
        Self {
            whole: self.whole.min(target),
            tokens: self.tokens.min(self.reserve.saturating_add(target)),
            ..self
        }
    }

    /// What `text` costs the gate as one tool message.
    pub(crate) fn cost(&self, text: &str) -> usize {
        let json = serde_json::Value::from(text).to_string().chars().count();
        self.estimation.tokens_for_chars(json + TOOL_MESSAGE_CHARS)
    }
}

impl PageBudget {
    /// Today's page size, in output-cap tokens (`0` = uncapped).
    pub(crate) fn tokens(self) -> usize {
        read_page_tokens(self.tool_offload)
    }

    /// Does `text` fit the room with the loop's reserve held back? A page is
    /// cut to this, so the next send fits with everything the loop can add.
    pub(crate) fn fits(self, text: &str) -> bool {
        self.room.is_none_or(|room| room.cost(text) <= room.limit())
    }

    /// The notice returned instead of a page when the room cannot hold a
    /// useful one. It has no footer, so it is never taken as served source.
    /// It says whether reading again in the next step can work: only when
    /// this round's other results are what used the room.
    fn too_small(self, path: &str) -> String {
        let Some(room) = self.room else {
            return String::new();
        };
        let left = room.limit();
        let next_step = room.next_step.saturating_sub(room.reserve);
        let floor = "x".repeat(cap_estimator().chars_for_tokens(MIN_PAGE_TOKENS));
        notice(path, left, next_step >= room.cost(&floor))
    }

    /// #4007: the notice for a second no-room read of one path in a row. It
    /// never says "read again": that wording, said twice, makes a loop.
    pub(super) fn no_retry_notice(self, path: &str) -> String {
        self.room
            .map_or_else(String::new, |room| notice(path, room.limit(), false))
    }
}

/// The most of a path a notice shows, so its cost has a bound a read earlier
/// in the round can leave room for.
const NOTICE_PATH_CHARS: usize = 120;

/// The notice text. `retry`: the next step has room for a useful page.
fn notice(path: &str, left: usize, retry: bool) -> String {
    let skip = path.chars().count().saturating_sub(NOTICE_PATH_CHARS);
    let path = if skip == 0 {
        path.to_string()
    } else {
        format!("…{}", path.chars().skip(skip + 1).collect::<String>())
    };
    if retry {
        format!(
            "read_file did not read {path}: this step has ~{left} tokens of input budget \
             left. Read {path} again in your next step."
        )
    } else {
        format!(
            "read_file did not read {path}: this model's input budget has ~{left} tokens \
             left for a tool result, too few for a useful page, and reading again will not \
             change that. Answer with what you have."
        )
    }
}

impl ReadRoom {
    /// The most a notice can cost, at any path and either wording.
    pub(crate) fn notice_bound(estimation: crate::tokens::TokenEstimation) -> usize {
        let room = Self {
            tokens: 0,
            next_step: 0,
            reserve: 0,
            whole: 0,
            estimation,
        };
        let path = "x".repeat(NOTICE_PATH_CHARS);
        [true, false]
            .map(|retry| room.cost(&notice(&path, usize::MAX, retry)))
            .into_iter()
            .max()
            .unwrap_or_default()
    }
}

/// The page `read_file` returns. With content offload on, a page over the
/// spill cap is replaced by a teaser + `spill:` handle — the model asked for
/// text and got a handle to redeem — so the page is held under that cap and
/// ends with the `offset=` to continue from instead.
pub(super) fn read_file_page(
    path: &str,
    contents: &str,
    offset: Option<usize>,
    limit: Option<usize>,
    char_offset: Option<usize>,
    budget: impl Into<PageBudget>,
) -> String {
    fit_read_page(path, contents, offset, limit, char_offset, budget.into()).unwrap_or_else(|n| n)
}

/// [`read_file_page`], or `Err(notice)` when the room left in the request
/// cannot hold a page that makes progress (#1761). Today's page is returned
/// byte for byte when it fits the room less the loop's reserve; otherwise it
/// is cut shorter until the gate's own price of it does. Every page served
/// leaves the reserve free, so the next send fits. Below a useful page the
/// notice is returned, unless today's page costs no more than the notice.
pub(super) fn fit_read_page(
    path: &str,
    contents: &str,
    offset: Option<usize>,
    limit: Option<usize>,
    char_offset: Option<usize>,
    budget: PageBudget,
) -> Result<String, String> {
    let mut tokens = budget.tokens();
    let today = paginate_read_from(path, contents, offset, limit, tokens, char_offset);
    let (false, Some(room)) = (budget.fits(&today), budget.room) else {
        return Ok(today);
    };
    if tokens == 0 {
        tokens = cap_estimator().tokens_for_chars(today.chars().count());
    }
    let target = room.limit();
    let mut cost = room.cost(&today);
    loop {
        if tokens <= MIN_PAGE_TOKENS {
            // A file smaller than its notice is served: a notice in its
            // place would cost the request more than main's read.
            let notice = budget.too_small(path);
            return if room.cost(&today) <= room.cost(&notice) {
                Ok(today)
            } else {
                Err(notice)
            };
        }
        // Scale by the overshoot, and always step down so the loop ends.
        let scaled = (tokens as u128 * target as u128 / cost.max(1) as u128) as usize;
        tokens = scaled.clamp(MIN_PAGE_TOKENS, tokens - 1);
        let page = paginate_read_from(path, contents, offset, limit, tokens, char_offset);
        cost = room.cost(&page);
        if cost <= target {
            return Ok(page);
        }
    }
}

/// #1761. Preserve the original result for the operator and the ledger. Only
/// the model-facing copy may be paged here, after the tool ran exactly once.
/// A short command result is cheaper to pass through than to replace by a hint.
pub(crate) fn fit_turn_result(
    name: &str,
    result: String,
    room: Option<ReadRoom>,
    store: Option<&dyn crate::SpillStore>,
) -> String {
    let (Some(room), Some(store)) = (room, store) else {
        return result;
    };
    if !matches!(
        name,
        "run_command" | "write_file" | "edit_file" | "grep" | "find" | "list_dir"
    ) {
        return result;
    }
    let target = room.limit() / 2;
    if room.cost(&result) <= target.max(ReadRoom::notice_bound(room.estimation)) {
        return result;
    }
    let (handle, redacted) =
        crate::agentic::content_spill::store_redacted_full(&result, Some(name.into()), store);
    let Some(handle) = handle else {
        return redacted;
    };
    let hint = format!("Use read_file with path=\"spill:{handle}\" to page the redacted result.");
    let mut tokens = target.saturating_sub(room.cost(&hint)).max(1);
    loop {
        let page = cap_with_hint(&redacted, tokens, tokens / 2, Some(&hint));
        if tokens == 1 || room.cost(&page) <= target {
            return page;
        }
        tokens = (tokens / 2).max(1);
    }
}

/// Shared source/map budget; offloaded reads stay below the spill threshold.
pub(super) fn read_page_tokens(tool_offload: bool) -> usize {
    if !tool_offload {
        return max_output_tokens();
    }
    // paginate_read's continuation footer rides on top of its char cap.
    const FOOTER_HEADROOM: usize = 512;
    let unspillable = cap_estimator()
        .tokens_for_chars(crate::agentic::content_spill::TOOL_RESULT_SPILL_CAP - FOOTER_HEADROOM);
    match max_output_tokens() {
        0 => unspillable,
        budget => budget.min(unspillable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(tokens: usize) -> PageBudget {
        PageBudget {
            tool_offload: false,
            room: Some(ReadRoom {
                tokens,
                next_step: tokens,
                reserve: 0,
                whole: 0,
                estimation: crate::tokens::TokenEstimation::default(),
            }),
        }
    }

    fn numbered(lines: usize) -> String {
        (1..=lines)
            .map(|n| format!("L{n:04} the quick brown fox\n"))
            .collect()
    }

    /// #1761: with room to spare a page is byte-identical to today's, with
    /// offload off and on.
    #[test]
    fn a_page_with_room_to_spare_is_todays_page() {
        let body = numbered(5_000);
        for tool_offload in [false, true] {
            let spare = PageBudget {
                tool_offload,
                ..room(usize::MAX)
            };
            assert_eq!(
                fit_read_page("big.txt", &body, None, None, None, spare),
                Ok(read_file_page(
                    "big.txt",
                    &body,
                    None,
                    None,
                    None,
                    tool_offload
                )),
            );
        }
    }

    /// #1761: a tight room gets a shorter page that the gate's own price fits,
    /// and its footer moves the read forward.
    #[test]
    fn a_tight_room_gets_a_shorter_page_that_fits_and_continues() {
        let body = numbered(5_000);
        let budget = room(500);
        let page = fit_read_page("big.txt", &body, None, None, None, budget).unwrap();
        assert!(budget.room.unwrap().cost(&page) <= 500);
        assert!(page.starts_with("L0001 "), "{page}");
        assert!(page.contains("call read_file with offset="), "{page}");
    }

    /// #1761. A preview can only stand in for a committed result. The verified
    /// session address must recover its redacted bytes, including the middle.
    #[test]
    fn windowed_results_keep_their_verified_output_in_this_turn_only() {
        let store = crate::SessionSpillStore::new([1; 16]);
        let other = crate::SessionSpillStore::new([2; 16]);
        let memory =
            |store| crate::StoreMemorySource::from_stores(None, None).with_spill_store(store);
        let room = room(1200).room.unwrap();
        let body = format!("BEGIN{}MIDDLE{}END", "x".repeat(4500), "y".repeat(4500));
        for name in [
            "run_command",
            "write_file",
            "edit_file",
            "grep",
            "find",
            "list_dir",
        ] {
            let preview = fit_turn_result(name, body.clone(), Some(room), Some(&store));
            assert!(preview.starts_with("BEGIN") && preview.ends_with("END"));
            assert!(!preview.contains("MIDDLE"));
            assert!(room.cost(&preview) <= room.limit() / 2);
            let address = preview
                .split('"')
                .find(|part| part.starts_with("spill:"))
                .unwrap();
            let read = crate::agentic::memory_fetch::resolve_memory_address;
            assert_eq!(read(address, &memory(&store)).unwrap(), body);
            assert!(read(address, &memory(&other)).is_err());
        }
        assert_eq!(
            fit_turn_result("prompt_read", body.clone(), Some(room), Some(&store)),
            body
        );
        assert_eq!(
            fit_turn_result("run_command", body.clone(), Some(room), None),
            body
        );
        assert_eq!(
            fit_turn_result("run_command", body.clone(), None, Some(&store)),
            body
        );
    }

    /// #1761. Dense CSS in an archived page took nearly twice its estimated
    /// tokens. A narrowed page should leave the other half of the room free.
    #[test]
    fn a_narrowed_read_keeps_room_for_dense_text() {
        let css = ".c23 { margin: 2px; padding: 3px; color: #c8038c; }\r\n".repeat(5_000);
        let mut budget = room(800);
        let mut reply = None;
        budget.room = budget.room.map(|r| r.for_turn(true, &mut reply));
        let full = reply.unwrap();
        assert_eq!(full.limit(), 800);
        for body in [&css[..1_980], css.as_str()] {
            let page = fit_read_page("page.mhtml", body, None, None, None, budget).unwrap();
            assert!(page.starts_with(".c23"));
            assert!(page.contains("call read_file with offset="));
            assert!(full.cost(&page) <= 400);
        }
        let mut none = None;
        assert_eq!(full.for_turn(false, &mut none).limit(), 800);
        assert!(none.is_none());
    }

    /// #1761: every page is charged the loop's reserve. When no useful page
    /// fits with it, the read is refused with the notice, even if today's page
    /// would fit the room alone: the loop's additions would push that send over.
    #[test]
    fn every_page_leaves_the_reserve_free() {
        let small = numbered(20);
        let whole = read_file_page("small.txt", &small, None, None, None, false);
        let tight = PageBudget {
            room: Some(ReadRoom {
                reserve: 950,
                ..room(1_000).room.unwrap()
            }),
            ..room(0)
        };
        assert!(tight.room.unwrap().cost(&whole) <= 1_000);
        assert!(fit_read_page("small.txt", &small, None, None, None, tight).is_err());

        let big = numbered(5_000);
        let cut = PageBudget {
            room: Some(ReadRoom {
                reserve: 400,
                ..room(1_000).room.unwrap()
            }),
            ..room(0)
        };
        let page = fit_read_page("big.txt", &big, None, None, None, cut).unwrap();
        assert!(
            cut.room.unwrap().cost(&page) <= 600,
            "a cut page leaves the reserve free"
        );
        assert!(page.contains("call read_file with offset="), "{page}");

        // Today's page fits the room but not the reserve: it is cut, so the
        // loop's additions cannot push the next send over (9216 on Windows).
        let today = read_file_page("big.txt", &big, None, None, None, false);
        let edge = room(0).room.unwrap().cost(&today) + 10;
        let edge = PageBudget {
            room: Some(ReadRoom {
                reserve: 400,
                ..room(edge).room.unwrap()
            }),
            ..room(0)
        };
        assert!(!edge.fits(&today));
        let page = fit_read_page("big.txt", &big, None, None, None, edge).unwrap();
        assert!(
            edge.fits(&page),
            "today's page must be cut to leave the reserve free"
        );
    }

    /// #1761 review: the notice says whether the next step can read it. When
    /// this round's other results used the room it comes back next step;
    /// when even an empty round has no room, reading again never fits.
    #[test]
    fn the_notice_says_whether_the_next_step_can_read_it() {
        let body = numbered(5_000);
        let round_used = PageBudget {
            room: Some(ReadRoom {
                next_step: 2_040,
                ..room(40).room.unwrap()
            }),
            ..room(0)
        };
        let notice = fit_read_page("big.txt", &body, None, None, None, round_used).unwrap_err();
        assert!(
            notice.contains("Read big.txt again in your next step"),
            "{notice}"
        );

        let never = fit_read_page("big.txt", &body, None, None, None, room(40)).unwrap_err();
        assert!(
            never.contains("reading again will not change that"),
            "{never}"
        );
        assert!(!never.contains("again in your next step"), "{never}");
    }

    /// #1761: the reserve is what the next send can carry. A first round with
    /// nothing compaction could replace reserves nothing, so a page is not cut
    /// for a marker that cannot come. Older messages bring the marker in, and
    /// a call still owed a result in this round leaves room for its notice.
    #[test]
    fn the_reserve_counts_only_what_the_next_send_can_carry() {
        use crate::agentic::send_budget::{committed_request_tokens, tool_result_room};
        let est = crate::tokens::TokenEstimation::default();
        let user = serde_json::json!({"role": "user", "content": "read two files"});
        let call = |n: usize| {
            serde_json::json!({"role": "assistant", "content": "",
            "tool_calls": vec![serde_json::json!({"function": {"name": "read_file"}}); n]})
        };
        let result = serde_json::json!({"role": "tool", "content": "page"});
        let room = |messages: &[serde_json::Value]| {
            let committed = committed_request_tokens(messages, None, est);
            (
                committed,
                tool_result_room(Some(100_000), committed, 0, None, 1.0, est).unwrap(),
            )
        };

        let (first, first_room) = room(&[user.clone(), call(1)]);
        assert!(!first.droppable && first.pending == 0);
        assert_eq!(first_room.reserve, 0, "nothing for compaction to replace");

        let (later, later_room) = room(&[user.clone(), call(1), result.clone(), call(1)]);
        assert!(later.droppable);
        assert!(
            later_room.reserve > 0,
            "an older round brings the marker in"
        );

        let (two, two_room) = room(&[user.clone(), call(2)]);
        assert_eq!(two.pending, 1);
        assert_eq!(
            first_room.tokens - two_room.tokens,
            ReadRoom::notice_bound(est) + (two.tokens - first.tokens),
            "the second call's notice is held back"
        );
        let (last, _) = room(&[user, call(2), result]);
        assert_eq!(last.pending, 0, "the other call has its result");
    }

    /// #1761. The previous summary uses the user role for transport. A
    /// fresh page shares its budget with one replacement marker. Counting
    /// both summaries left zero room in small windows after compaction.
    #[test]
    fn a_compacted_turn_still_has_room_for_the_next_page() {
        use crate::agentic::send_budget::{committed_request_tokens, tool_result_room};
        use serde_json::json;
        let est = crate::tokens::TokenEstimation::default();
        let mut history = vec![
            json!({"role":"system", "content":crate::agentic::prompt_read::ACTIVE_PROMPT_PREFIX}),
            json!({"role":"user", "content":"Convert the document."}),
            json!({"role":"assistant", "content":"Reading the previous page."}),
            json!({"role":"assistant", "tool_calls":[{"function":{"name":"read_file"}}]}),
        ];
        let room = |history: &[serde_json::Value], budget| {
            let committed = committed_request_tokens(history, None, est);
            tool_result_room(Some(budget), committed, 0, None, 1.0, est).unwrap()
        };
        let initial = room(&history, 3276);
        assert!(initial.reserve > 0);
        let budget = 3276 - initial.tokens + initial.reserve + 450;
        let before = room(&history, budget);
        history.insert(
            2,
            json!({"role":"user", "content":crate::agentic::compress::largest_fallback_marker()}),
        );
        let after = room(&history, budget);
        let page = fit_read_page(
            "document.html",
            &numbered(500),
            None,
            None,
            None,
            PageBudget {
                room: Some(after.for_turn(true, &mut None)),
                tool_offload: false,
            },
        )
        .expect("the next page fits beside a single replacement marker");
        assert!(page.contains("call read_file with offset="));
        assert_eq!(before.limit(), after.limit());

        // A post-compaction hint is also sent on the user role. The loop
        // may replace it, subject to a separate admission check.
        let hint = json!({"role":"user","content":format!("{} {}",crate::agentic::CONTINUATION_PREFIX,"guide ".repeat(200))});
        history.insert(4, hint.clone());
        assert_eq!(before.limit(), room(&history, budget).limit());

        // Responses uses the same newest operator message as Chat.
        let responses = |items: &[serde_json::Value]| {
            crate::agentic::send_budget::committed_responses_tokens(
                None,
                items,
                items.len(),
                None,
                est,
            )
        };
        let actual = history[1].clone();
        let current = responses(std::slice::from_ref(&actual));
        let hinted = responses(&[actual, hint]);
        assert_eq!(current.tokens, hinted.tokens);
        assert!(hinted.droppable);

        // A new operator message after compaction still counts in full.
        history.insert(
            3,
            json!({"role":"user", "content":"operator text ".repeat(400)}),
        );
        assert_eq!(room(&history, budget).limit(), 0);
    }

    /// #1761 review: when the compaction trigger's own figures show the
    /// request will not be compacted, no marker can come, so a result may use
    /// the room the whole request has left. When the count trigger could fire,
    /// the marker stays reserved.
    #[test]
    fn a_request_that_will_not_be_compacted_needs_no_marker_reserve() {
        use crate::agentic::send_budget::{committed_request_tokens, tool_result_room, TriggerFit};
        let est = crate::tokens::TokenEstimation::default();
        let messages = [
            serde_json::json!({"role": "user", "content": "read big.txt"}),
            serde_json::json!({"role": "assistant", "content": "", "tool_calls": [{}]}),
            serde_json::json!({"role": "tool", "content": "wrote out.md"}),
            serde_json::json!({"role": "assistant", "content": "", "tool_calls": [{}]}),
        ];
        let committed = committed_request_tokens(&messages, None, est);
        assert!(committed.droppable);
        let room =
            |trigger| tool_result_room(Some(1_000), committed, 0, trigger, 1.0, est).unwrap();
        let marked = room(None);
        assert!(marked.reserve > 0, "the marker is reserved");
        let fit = TriggerFit {
            current: 80,
            limit: 1_000,
            messages_left: None,
        };
        let whole = room(Some(fit));
        assert_eq!(whole.limit(), 1_000 - 80 - 8);
        assert!(whole.limit() > marked.limit());
        let counted = room(Some(TriggerFit {
            messages_left: Some(3),
            ..fit
        }));
        assert_eq!(
            counted.limit(),
            marked.limit(),
            "a count trigger keeps the marker"
        );
    }

    /// #1761 review: a file smaller than the notice is served, not replaced
    /// by a larger notice. Main serves it, so a notice there would make the
    /// request bigger than main's and could be refused where main is not.
    #[test]
    fn a_file_smaller_than_the_notice_is_served() {
        let tight = PageBudget {
            room: Some(ReadRoom {
                reserve: 990,
                ..room(1_000).room.unwrap()
            }),
            ..room(0)
        };
        let version = "1.2.3\n";
        let today = read_file_page("VERSION", version, None, None, None, false);
        assert!(
            !tight.fits(&today),
            "the file does not fit with the reserve"
        );
        assert_eq!(
            fit_read_page("VERSION", version, None, None, None, tight),
            Ok(today)
        );
        assert!(fit_read_page("small.txt", &numbered(20), None, None, None, tight).is_err());
    }

    /// #1761 review: a round already past the budget leaves `tokens` at zero.
    /// The next step's room is the budget less the irreducible part, not this
    /// round's results, so the notice must not promise a retry it cannot keep.
    /// Budget 6553, irreducible 6000, 3000 tokens of earlier results this round.
    #[test]
    fn a_round_past_the_budget_does_not_promise_the_next_step() {
        let committed = crate::agentic::send_budget::Committed {
            tokens: 9_000,
            round: 3_000,
            droppable: true,
            pending: 0,
        };
        let room = crate::agentic::send_budget::tool_result_room(
            Some(6_553),
            committed,
            983,
            None,
            1.0,
            crate::tokens::TokenEstimation::default(),
        )
        .unwrap();
        assert_eq!((room.tokens, room.next_step), (0, 553));
        let budget = PageBudget {
            tool_offload: false,
            room: Some(room),
        };
        let notice =
            fit_read_page("big.txt", &numbered(5_000), None, None, None, budget).unwrap_err();
        assert!(
            notice.contains("reading again will not change that"),
            "{notice}"
        );
    }

    /// #1761 condition 3: below a useful page the read returns a notice, never
    /// an empty page or a footer that makes no progress.
    #[test]
    fn a_room_below_a_useful_page_gets_a_notice_not_a_page() {
        let notice =
            fit_read_page("big.txt", &numbered(5_000), None, None, None, room(40)).unwrap_err();
        assert!(
            notice.starts_with("read_file did not read big.txt"),
            "{notice}"
        );
        assert!(
            !notice.contains("offset="),
            "a notice must not read as a page: {notice}"
        );
    }

    #[test]
    fn spill_gate_uses_the_conservative_cap_ratio_not_the_estimate() {
        // Regression (cursor[bot] #1476): the spill gate must size with the SAME
        // conservative estimator as the cap. Output of 3_500 bytes at a
        // 1_000-token budget: the cap TRUNCATES it (3 c/t ⇒ ~1_167 > 1_000), so
        // it MUST be spilled. The old 4 c/t default under-counted (875 ≤ 1_000)
        // and skipped the spill, silently dropping the elided middle.
        let out_bytes = 3_500;
        let out_chars = 3_500; // ASCII ⇒ bytes == chars, and < TOOL_RESULT_SPILL_CAP
        assert!(
            out_chars < crate::agentic::content_spill::TOOL_RESULT_SPILL_CAP,
            "isolate over_model_budget: stay under the raw spill cap"
        );
        // The fix: conservative gate spills (over model budget).
        assert!(should_spill_full_output(out_bytes, out_chars, 1_000, true));
        // Guard the exact defect: the 4 c/t default would NOT have (the bug).
        assert!(crate::tokens::TokenEstimation::default().tokens_for_chars(out_bytes) <= 1_000);
        // And the conservative cap ratio DOES exceed the budget (so the cap cuts).
        assert!(cap_estimator().tokens_for_chars(out_bytes) > 1_000);
    }

    #[test]
    fn spill_gate_off_when_no_offload_or_no_budget() {
        // Even a huge output does not spill when offload is off or budget is 0.
        assert!(!should_spill_full_output(
            1_000_000, 1_000_000, 10_000, false
        ));
        assert!(!should_spill_full_output(1_000_000, 1_000_000, 0, true));
    }

    #[test]
    fn spill_gate_fires_on_raw_size_even_when_under_token_budget() {
        // The raw-size trigger is independent of the token budget: output past
        // TOOL_RESULT_SPILL_CAP spills even with a generous budget.
        let big = crate::agentic::content_spill::TOOL_RESULT_SPILL_CAP + 1;
        assert!(should_spill_full_output(big, big, usize::MAX, true));
    }

    #[test]
    fn a_line_longer_than_the_page_budget_is_never_lost_across_pagination() {
        // Regression (#2553 review finding 2 AND #2563 round 2): a single line
        // longer than the char budget must stay reachable AND every page must
        // stay under the char cap. Round 1 fixed the reachability by emitting
        // the whole oversized line unbounded (a NEW bug, #2563: unbounded with
        // offload off, an infinite re-spill loop with offload on). The real
        // fix pages the oversized line too, via `char_offset` — the character
        // position within the named line to resume from — so following each
        // footer exactly (offset, and char_offset when present) reconstructs
        // every byte with no gap, no duplicate, and no page over budget.
        let long_line = "x".repeat(40_000);
        let original = format!("short one\n{long_line}\nshort two\nshort three\n");

        let budget_tokens = 5_000; // small budget forces the long line to be capped
        let max_chars = cap_estimator().chars_for_tokens(budget_tokens);
        let mut reconstructed = String::new();
        let mut offset = None;
        let mut char_offset = None;
        for _ in 0..20 {
            let page = paginate_read_from("", &original, offset, None, budget_tokens, char_offset);
            let (body, footer) = match page.rfind("\n\n[") {
                Some(marker_start) => (&page[..marker_start], Some(&page[marker_start..])),
                None => (page.as_str(), None),
            };
            assert!(
                page.len() <= max_chars + 300,
                "every page must stay under the char budget (~{max_chars} chars): {} bytes",
                page.len()
            );
            let mut next_offset = None;
            let mut next_char_offset = None;
            if let Some(footer) = footer {
                for tok in footer.split_whitespace() {
                    if let Some(v) = tok.strip_prefix("offset=") {
                        next_offset = v
                            .trim_end_matches(|c: char| !c.is_ascii_digit())
                            .parse()
                            .ok();
                    } else if let Some(v) = tok.strip_prefix("char_offset=") {
                        next_char_offset = v
                            .trim_end_matches(|c: char| !c.is_ascii_digit())
                            .parse()
                            .ok();
                    }
                }
            }
            // A page continuing MID-LINE (char_offset set) is glued directly
            // onto the previous page's body — it is the SAME line, not a new
            // one — everything else gets a newline separator.
            if char_offset.is_none() && !reconstructed.is_empty() {
                reconstructed.push('\n');
            }
            reconstructed.push_str(body);
            match next_offset {
                Some(n) => {
                    offset = Some(n);
                    char_offset = next_char_offset;
                }
                None => break,
            }
        }

        assert_eq!(
            reconstructed,
            original.trim_end_matches('\n'),
            "every byte of the original file must appear exactly once, in order"
        );
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:56 EST | Date: 2026-12-27
