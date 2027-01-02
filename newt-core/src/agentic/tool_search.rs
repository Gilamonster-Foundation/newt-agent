//! The `tool_search` discovery seam (#725) — let the model find a *real* tool
//! by intent instead of fabricating a foreign name and burning a round.
//!
//! This is the structural complement to the alias seam (#716, which catches
//! foreign names *after* the fact) and the phantom-reach telemetry (#717, which
//! measures *which* names get fabricated). Where those react to a guess,
//! `tool_search` lets a model that only half-remembers a capability *look it up*
//! first: given a query it returns matching real tool names + a one-line
//! description (and required params) drawn from the current turn's authorized
//! catalog — so `read_file` / `update_plan` are discoverable by
//! description rather than by lucky recall of an exact name.
//!
//! The catalog may be wider than the provider-wire projection: budget and
//! provider-count clipping can hide schemas without changing authorization.
//! `tool_search` lists those hidden tools. An exact-name query asks the existing
//! exposure controller to load that schema for the next request; it never runs
//! the named operation. Fuzzy and empty queries remain pure discovery.
//!
//! [`execute_tool_search`] is deliberately PURE — it takes the catalog as a
//! `&serde_json::Value` (the same shape [`super::tools::merged_tool_definitions`]
//! produces) plus the query, so it is unit-testable without a live session. The
//! dispatch arm in `tools.rs` builds the catalog for THIS session and does the
//! on-screen print; the matching logic lives here.

/// Model-facing contract for `tool_search`. Coaches a small local LLM that is
/// unsure of a tool's exact name to *look it up* rather than guess a name from
/// another harness.
const TOOL_SEARCH_DESCRIPTION: &str =
    "Search {agent}'s tools available to the current turn by intent/keyword — returns matching real \
     tool names + what they do. Use this when unsure of a tool's exact name \
     instead of guessing. To load a tool missing from your callable list, query its exact name; \
     its schema will be included in the next request if a slot is available. Then call the tool \
     normally. Search never executes the named tool or grants permission.";

/// Max number of ranked matches returned for a query (keeps the payload compact
/// for a small model's window; a too-broad query is told to refine).
const MAX_MATCHES: usize = 12;

/// Query terms that never score: they occur in nearly every description, so a
/// query such as "read a file" matched almost the whole catalog and let noise
/// crowd real matches out of [`MAX_MATCHES`] (#2332). Terms under two
/// characters are dropped as well.
const STOP_TERMS: &[&str] = &["a", "an", "the", "to", "of", "for", "in", "on", "my", "me"];

/// Truncate a one-line description to this many chars (keeps each match to a
/// single readable line).
const DESC_MAX_CHARS: usize = 140;

/// The `tool_search` tool definition. Advertised ALWAYS (a discovery tool must
/// always be present, like `resume_context`) — `tools.rs` pushes it
/// unconditionally in `merged_tool_definitions`.
pub fn tool_search_tool_definition() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": "tool_search",
            "description": crate::build_info::name_the_agent(TOOL_SEARCH_DESCRIPTION),
            "parameters": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Intent or keyword(s) to search the tool catalog by — \
                                        e.g. \"read a file\", \"plan\", \"delegate\". \
                                        An exact tool name also requests its schema for the next request."
                    }
                },
                "required": ["query"]
            }
        }
    })
}

/// One advertised tool, projected out of a catalog entry for matching.
struct ToolRec<'a> {
    name: &'a str,
    desc: &'a str,
    params: Vec<&'a str>,
    required: Vec<&'a str>,
    /// `false` for an authorized tool whose schema is off the wire this turn
    /// (#2331): described, marked, and loadable by an exact-name search.
    loaded: bool,
}

/// Collapse whitespace (incl. embedded newlines from wrapped string literals)
/// into single spaces and truncate to `max` chars, so each match renders on one
/// line. Pure.
fn one_line(s: &str, max: usize) -> String {
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > max {
        let head: String = collapsed.chars().take(max).collect();
        format!("{}…", head.trim_end())
    } else {
        collapsed
    }
}

/// Project a catalog (`[{type,function:{name,description,parameters}}]`) into the
/// matchable [`ToolRec`]s, skipping `tool_search` itself (a discovery tool need
/// not return itself, which would only invite recursion confusion).
fn records(catalog: &serde_json::Value) -> Vec<ToolRec<'_>> {
    let entries = catalog.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let f = &e["function"];
        let Some(name) = f["name"].as_str() else {
            continue;
        };
        if name == "tool_search" {
            continue;
        }
        let desc = f["description"].as_str().unwrap_or("");
        let params: Vec<&str> = f["parameters"]["properties"]
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let required: Vec<&str> = f["parameters"]["required"]
            .as_array()
            .map(|a| a.iter().filter_map(serde_json::Value::as_str).collect())
            .unwrap_or_default();
        out.push(ToolRec {
            name,
            desc,
            params,
            required,
            loaded: true,
        });
    }
    out
}

/// Format one match line: `- name — one-line description [requires: a, b]`.
fn match_line(r: &ToolRec) -> String {
    let desc = one_line(r.desc, DESC_MAX_CHARS);
    let line = if r.required.is_empty() {
        format!("- {} — {desc}", r.name)
    } else {
        format!(
            "- {} — {desc} [requires: {}]",
            r.name,
            r.required.join(", ")
        )
    };
    if r.loaded {
        line
    } else {
        format!("{line} {}", super::tools::exposure::HIDDEN_SEARCH_MARK)
    }
}

/// Search the advertised tool `catalog` by `query` and render a compact, ranked
/// list of matching REAL tool names + what they do. Pure (no fs / no global) —
/// unit-tested directly.
///
/// Matching is case-insensitive over each tool's **name + description + param
/// names**: a query term in the name scores highest, a hit in the description or
/// a param name scores lower, summed across the query's terms. Matches are
/// returned ranked (score desc, then name asc for determinism), capped at
/// [`MAX_MATCHES`].
///
/// Discovery never dead-ends:
/// - an empty query lists every advertised tool with its description, and
/// - a query that matches nothing returns the full list of tool **names**
///   (so the model always gets a real next step, never an empty result).
pub(crate) fn execute_tool_search(query: &str, catalog: &serde_json::Value) -> String {
    search(query, records(catalog))
}

fn search(query: &str, tools: Vec<ToolRec<'_>>) -> String {
    let terms: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 2 && !STOP_TERMS.contains(t))
        .map(str::to_string)
        .collect();

    // Empty / term-less query: list the whole catalog with descriptions. A blank
    // probe is a legitimate "what can you do?" — answer it fully.
    if terms.is_empty() {
        if tools.is_empty() {
            return "No tools are available in the current turn.".to_string();
        }
        let body = tools.iter().map(match_line).collect::<Vec<_>>().join("\n");
        return format!("Available tools in this turn:\n{body}");
    }

    // Score each tool over name (×3) + description (×1) + param names (×1).
    let mut scored: Vec<(i64, &ToolRec)> = Vec::new();
    for r in &tools {
        let name_l = r.name.to_lowercase();
        let desc_l = r.desc.to_lowercase();
        let params_l: Vec<String> = r.params.iter().map(|p| p.to_lowercase()).collect();
        let mut score = 0i64;
        for term in &terms {
            if name_l.contains(term.as_str()) {
                score += 3;
            }
            if desc_l.contains(term.as_str()) {
                score += 1;
            }
            if params_l.iter().any(|p| p.contains(term.as_str())) {
                score += 1;
            }
        }
        if score > 0 {
            scored.push((score, r));
        }
    }

    // No match: return the full NAME list so discovery still succeeds.
    if scored.is_empty() {
        let names = tools.iter().map(|r| r.name).collect::<Vec<_>>().join(", ");
        if names.is_empty() {
            return format!(
                "No tool matched \"{query}\" — no tools are available in the current turn."
            );
        }
        return format!(
            "No tool matched \"{query}\". Available tools: {names}. Retry tool_search with a \
             different keyword, or call one of these directly."
        );
    }

    // Rank: score desc, then name asc (stable, deterministic).
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(b.1.name)));
    let shown: Vec<&ToolRec> = scored.iter().take(MAX_MATCHES).map(|(_, r)| *r).collect();
    let mut out = format!("Tools matching \"{query}\":\n");
    for r in &shown {
        out.push_str(&match_line(r));
        out.push('\n');
    }
    if scored.len() > shown.len() {
        out.push_str(&format!(
            "…and {} more — refine the query.",
            scored.len() - shown.len()
        ));
    }
    out.trim_end().to_string()
}

/// Search `catalog` — the tools this session grants — for a request under
/// `disposition`. Only the tools the disposition admits are searched (#3384),
/// the same set the request advertises; dispatch still refuses the rest. A tool
/// the session does not grant is not in `catalog`, so it never appears.
pub(crate) fn execute_tool_search_for_disposition(
    query: &str,
    catalog: &serde_json::Value,
    disposition: super::PromptDisposition,
    hidden: Option<&super::tools::HiddenTools>,
) -> String {
    fn mark<'a>(mut r: ToolRec<'a>, hidden: Option<&super::tools::HiddenTools>) -> ToolRec<'a> {
        r.loaded = !hidden.is_some_and(|hidden| hidden.is_hidden(r.name));
        r
    }
    // A tool the operator's policy excludes is not in this session's surface
    // at all: discovery never names it, loaded or not (#2932).
    let offered = |r: &ToolRec<'_>| !hidden.is_some_and(|hidden| hidden.is_operator_hidden(r.name));
    if disposition == super::PromptDisposition::Act {
        return search(
            query,
            records(catalog)
                .into_iter()
                .filter(offered)
                .map(|r| mark(r, hidden))
                .collect(),
        );
    }
    // The callable half goes through the disposition filter so the read-only
    // `git` definition, not the full one, is what gets described.
    let visible = super::tools::filter_tools_for_disposition(catalog.clone(), disposition);
    // Only the callable set is searched (#3384): naming a tool the request
    // cannot call sends the model looking for a way to get it.
    let tools: Vec<ToolRec<'_>> = records(&visible)
        .into_iter()
        .filter(offered)
        .map(|r| mark(r, hidden))
        .collect();
    search(query, tools)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic::tools::merged_tool_definitions;
    use crate::agentic::NoMcp;

    /// Include every mode's tools, even the ones a planner must never find.
    /// Passing `true` for mode tools enables only the Auto selector.
    fn full_catalog() -> serde_json::Value {
        let git = Some(&newt_policy::caveats::Scope::All);
        merged_tool_definitions(
            &NoMcp,
            true,
            true,
            true,
            git,
            true,
            true,
            true,
            true,
            crate::agentic::operating_mode::ModeTools {
                auto: true,
                devops: true,
                herdr: true,
                herding: true,
            },
            true,
            true,
            Default::default(),
            crate::agentic::shell_dialect_sentence(false, false),
        )
    }

    #[test]
    fn search_read_includes_read_file() {
        let out = execute_tool_search("read", &full_catalog());
        assert!(out.contains("read_file"), "got: {out}");
    }

    #[test]
    fn search_plan_includes_update_plan() {
        // `update_plan` (the scheduled write tool) is advertised with the gate on.
        let out = execute_tool_search("plan", &full_catalog());
        assert!(out.contains("update_plan"), "got: {out}");
    }

    #[test]
    fn search_description_only_match() {
        let out = execute_tool_search("regex", &full_catalog());
        assert!(
            out.contains("grep"),
            "description-only match should find grep: {out}"
        );
        assert!(!out.contains("No matches"), "{out}");
    }

    #[test]
    fn no_match_returns_full_name_list_not_dead_end() {
        let out = execute_tool_search("zzzznotarealtoolname", &full_catalog());
        // Never empty / a dead end — the full name list is returned so the model
        // can still pick a real tool.
        assert!(out.contains("read_file"), "got: {out}");
        assert!(out.contains("write_file"), "got: {out}");
        assert!(!out.trim().is_empty());
    }

    #[test]
    fn search_is_case_insensitive() {
        let cat = full_catalog();
        let lower = execute_tool_search("read", &cat);
        let upper = execute_tool_search("READ", &cat);
        assert!(upper.contains("read_file"), "got: {upper}");
        // The header echoes the raw query (case preserved), so compare the match
        // bodies (everything after the first line) — they must be identical.
        let body = |s: &str| {
            s.split_once('\n')
                .map(|(_, b)| b.to_string())
                .unwrap_or_default()
        };
        assert_eq!(
            body(&lower),
            body(&upper),
            "matched tools must be identical regardless of query case"
        );
    }

    #[test]
    fn does_not_list_itself() {
        // A discovery tool need not return itself.
        let out = execute_tool_search("search", &full_catalog());
        assert!(
            !out.contains("- tool_search "),
            "tool_search should not appear in its own results: {out}"
        );
    }

    #[test]
    fn empty_query_lists_everything() {
        let out = execute_tool_search("", &full_catalog());
        assert!(out.contains("Available tools in this turn:"), "got: {out}");
        assert!(out.contains("read_file"), "got: {out}");
        assert!(out.contains("write_file"), "got: {out}");
    }

    #[test]
    fn empty_catalog_is_scoped_to_the_current_turn_not_the_session() {
        let out = execute_tool_search("run_command", &serde_json::json!([]));
        assert!(out.contains("current turn"), "got: {out}");
        assert!(!out.contains("this session"), "got: {out}");
    }

    /// #3384: a Plan request searches only the set it advertises. A tool it
    /// cannot call is not named at all, so the planner has nothing to look for
    /// a way around. (This replaces #2332, which named such tools as present
    /// but not callable; the planner took the name as a lead.) Whole catalog:
    /// no name is hand-listed.
    #[test]
    fn plan_search_cannot_return_a_tool_the_plan_predicate_refuses() {
        use super::super::PromptDisposition::Plan;
        let catalog = full_catalog();
        let names: Vec<String> = records(&catalog)
            .iter()
            .map(|r| r.name.to_string())
            .collect();
        let refused: Vec<&String> = names
            .iter()
            .filter(|n| {
                !super::super::tools::tool_allowed(Plan, n)
                    && !super::super::tools::SHOWN_THOUGH_REFUSED_IN_PLAN.contains(&n.as_str())
            })
            .collect();
        assert!(refused.len() > 10, "the corpus must hold refused tools");
        let mut queries: Vec<&str> = vec!["", "zzzznotarealtoolname"];
        queries.extend(names.iter().map(String::as_str));
        for query in queries {
            let out = execute_tool_search_for_disposition(query, &catalog, Plan, None);
            for name in &refused {
                // Whole-word match on the listing's own `- name` bullets.
                assert!(
                    !out.lines()
                        .any(|l| l.trim_start_matches("- ").split_whitespace().next()
                            == Some(name.as_str())),
                    "query {query:?} listed refused `{name}`: {out}"
                );
            }
        }
    }

    #[test]
    fn plan_search_finds_all_three_session_state_tools() {
        use super::super::PromptDisposition::Plan;
        let catalog = full_catalog();
        for name in ["state_get", "state_set", "state_clear"] {
            let out = execute_tool_search_for_disposition(name, &catalog, Plan, None);
            assert!(out.contains(&format!("- {name} —")), "{out}");
        }
    }

    /// #3384: the shell is the one refused tool the planner may find, so a
    /// search for it returns it instead of leaving the planner to look on.
    #[test]
    fn plan_search_finds_the_shell() {
        use super::super::PromptDisposition::Plan;
        let out = execute_tool_search_for_disposition("run_command", &full_catalog(), Plan, None);
        assert!(out.contains("- run_command"), "{out}");
    }

    /// A tool absent from the actual session catalog must not be invented.
    #[test]
    fn explain_search_does_not_invent_an_ungranted_tool() {
        let mut granted = full_catalog();
        granted
            .as_array_mut()
            .unwrap()
            .retain(|def| def["function"]["name"] != "run_command");
        let out = execute_tool_search_for_disposition(
            "run_command",
            &granted,
            super::super::PromptDisposition::Explain,
            None,
        );
        assert!(!out.contains("- run_command"), "got: {out}");
    }

    /// A read search under Explain still leads with the reader and keeps its
    /// schema.
    #[test]
    fn explain_read_search_leads_with_the_callable_reader() {
        let out = execute_tool_search_for_disposition(
            "read a file",
            &full_catalog(),
            super::super::PromptDisposition::Explain,
            None,
        );
        let first = out.lines().nth(1).unwrap_or_default();
        assert!(first.starts_with("- read_file — Read a file"), "got: {out}");
        assert!(first.contains("[requires: path]"), "got: {out}");
    }

    /// Filler terms do not score: "read a file" ranks exactly like "read
    /// file". Without [`STOP_TERMS`], "a" matches nearly every name and
    /// description and reorders the whole result.
    #[test]
    fn filler_terms_do_not_score() {
        let catalog = full_catalog();
        let body = |query: &str| {
            let out = execute_tool_search(query, &catalog);
            out.split_once('\n')
                .map(|(_, b)| b.to_string())
                .unwrap_or_default()
        };
        assert_eq!(body("read a file"), body("read file"));
        assert_eq!(body("search the code"), body("search code"));
    }

    #[test]
    fn match_line_renders_required_params() {
        // read_file requires `path`; its match line should surface that.
        let out = execute_tool_search("read_file", &full_catalog());
        assert!(out.contains("read_file"), "got: {out}");
        assert!(out.contains("requires:"), "required params shown: {out}");
    }

    #[test]
    fn lifecycle_discovery_exposes_build_authority_in_short_description() {
        let out = execute_tool_search("lifecycle", &full_catalog());
        let lifecycle = out
            .lines()
            .find(|line| line.starts_with("- lifecycle —"))
            .unwrap();
        assert!(lifecycle.contains("action=build"), "{lifecycle}");
        assert!(lifecycle.contains("explicit"), "{lifecycle}");
        assert!(lifecycle.contains("offline"), "{lifecycle}");
    }

    #[test]
    fn one_line_collapses_whitespace_and_truncates() {
        let collapsed = one_line("a\n   b\t c", 100);
        assert_eq!(collapsed, "a b c");
        let truncated = one_line(&"x".repeat(200), 10);
        assert!(truncated.chars().count() <= 11, "got: {truncated}"); // 10 + ellipsis
        assert!(truncated.ends_with('…'));
    }
}
