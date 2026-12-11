//! `/devops runbook setup` (#3547): choosing which MCP tools the runbook
//! engine may use, as a numbered list a lean or piped session can drive.
//!
//! Everything here is pure: the caller reads the line, makes the test call and
//! writes the config. A tool's name and a server's `readOnlyHint` are only
//! hints for the default shown to the operator; the operator's answer is the
//! only thing that becomes a level.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::agentic::{classify_mcp_effect, McpEffect};
use crate::config::{sends_outward, ToolLevel};

/// One tool the operator can switch on, with the default the wizard proposes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    /// What the harness proposes: `None` is Off.
    pub suggested: Option<ToolLevel>,
    /// What the operator has chosen so far.
    pub level: Option<ToolLevel>,
}

/// The proposed level for a tool, from hints only. A tool that sends outward
/// is Ask first at most. A name that reads like a lookup is Read unless the
/// server says it is not read-only. Everything unclear or write-like is Off, so
/// a new write tool is never on by default. Metrics queries and incident
/// lookups (`query_metric`, `list_incidents`, `get_incident`) are reads by
/// their verbs; `update_incident` and `create_incident` are Off until the
/// operator turns them on deliberately.
#[must_use]
pub fn suggest(tool: &str, read_only_hint: Option<bool>) -> Option<ToolLevel> {
    if sends_outward(tool) {
        Some(ToolLevel::Ask)
    } else if read_only_hint == Some(false) || writes_by_word(tool) {
        None
    } else if classify_mcp_effect(tool) == McpEffect::Read || reads_by_word(tool) {
        Some(ToolLevel::Read)
    } else {
        None
    }
}

/// Read-looking words that may follow a product prefix (`gdrive_get_file`,
/// `p4_diff_rev`). Data: extend the slice (the three Cs).
const READ_WORDS: &[&str] = &[
    "get",
    "list",
    "read",
    "search",
    "find",
    "fetch",
    "describe",
    "query",
    "show",
    "lookup",
    "view",
    "count",
    "stat",
    "head",
    "peek",
    "inspect",
    "diff",
    "history",
    "health",
    "summarize",
];

/// Words that make a name write-like even beside a read word (`get_and_purge`).
/// A name with any of these is never proposed as Read.
const WRITE_WORDS: &[&str] = &[
    "create",
    "update",
    "delete",
    "remove",
    "set",
    "add",
    "write",
    "edit",
    "upload",
    "move",
    "copy",
    "rename",
    "run",
    "exec",
    "execute",
    "drop",
    "purge",
    "kill",
    "restart",
    "reset",
    "revert",
    "submit",
    "shelve",
    "resolve",
    "merge",
    "push",
    "close",
    "accept",
    "decline",
    "flag",
    "mark",
    "change",
    "assign",
    "cancel",
    "approve",
    "save",
    "replace",
    "clear",
    "enable",
    "disable",
    "install",
    "uninstall",
    "deploy",
    "login",
    "logout",
    "authenticate",
];

/// Any write word in the name.
fn writes_by_word(tool: &str) -> bool {
    crate::config::name_words(tool)
        .iter()
        .any(|w| WRITE_WORDS.contains(&w.as_str()))
}

/// A name that plainly writes: `writes_by_word` and not `sends_outward` (a
/// sending tool never reaches read at all). Used to mark such a tool in the
/// runbook wizard and to require the deliberate `read!` (#3642).
#[must_use]
pub fn looks_like_it_writes(tool: &str) -> bool {
    writes_by_word(tool) && !sends_outward(tool)
}

/// A read word anywhere in the name (callers rule out write words first).
fn reads_by_word(tool: &str) -> bool {
    crate::config::name_words(tool)
        .iter()
        .any(|w| READ_WORDS.contains(&w.as_str()))
}

/// The tools in `defs` (an advertised tool list), each with its proposed level.
/// A tool already configured starts at its configured level.
#[must_use]
pub fn candidates(defs: &[Value], configured: &BTreeMap<String, ToolLevel>) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = defs
        .iter()
        .filter_map(|def| {
            let function = def.get("function").unwrap_or(def);
            let name = function.get("name")?.as_str()?;
            let hint = function
                .pointer("/annotations/readOnlyHint")
                .or_else(|| def.pointer("/annotations/readOnlyHint"))
                .and_then(Value::as_bool);
            let suggested = suggest(name, hint);
            Some(Candidate {
                name: name.to_owned(),
                suggested,
                level: configured.get(name).copied().or(suggested),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn label(level: Option<ToolLevel>) -> &'static str {
    match level {
        Some(ToolLevel::Read) => "read",
        Some(ToolLevel::Ask) => "ask",
        None => "off",
    }
}

/// The numbered list shown to the operator.
#[must_use]
pub fn render(list: &[Candidate]) -> String {
    let mut text = String::from("Tools the model may use while building a runbook:\n");
    for (i, c) in list.iter().enumerate() {
        let mark = if looks_like_it_writes(&c.name) {
            "  (looks like it writes)"
        } else {
            ""
        };
        text.push_str(&format!(
            "  {:>3}  [{}] {}{mark}{}\n",
            i + 1,
            label(c.level),
            c.name,
            if c.level == c.suggested {
                ""
            } else {
                "  (changed)"
            }
        ));
    }
    text.push_str(
        "Change with `N=read`, `N=ask` or `N=off` (several allowed), `test N` to try one \
         tool, Enter to save, `q` to cancel. Tools that send outward stay at ask; `N=read!` \
         sets a tool that looks like it writes to read.\n",
    );
    text
}

/// Move a tool to the next (or previous) level in off, read, ask order. A tool
/// that sends outward skips read, so no key press can put it above ask first.
/// A tool that looks like it writes (#3642) skips read too: it reaches read
/// only on purpose, by the grid's `r` key or `N=read!` in the text wizard.
pub fn cycle(item: &mut Candidate, forward: bool) {
    let mut order = vec![None, Some(ToolLevel::Read), Some(ToolLevel::Ask)];
    if sends_outward(&item.name) || looks_like_it_writes(&item.name) {
        order.remove(1);
    }
    let at = order.iter().position(|l| *l == item.level).unwrap_or(0);
    let next = if forward {
        (at + 1) % order.len()
    } else {
        (at + order.len() - 1) % order.len()
    };
    item.level = order[next];
}

/// The word shown for a level.
#[must_use]
pub fn level_word(level: Option<ToolLevel>) -> &'static str {
    label(level)
}

/// What the operator typed.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    Save,
    Cancel,
    /// Try tool number `n` (one-based) with one harmless call.
    Test(usize),
    /// Levels changed; carries a note to show.
    Changed(String),
}

/// Apply one line of input to `list`.
pub fn answer(list: &mut [Candidate], line: &str) -> Result<Answer, String> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(Answer::Save);
    }
    if line.eq_ignore_ascii_case("q") {
        return Ok(Answer::Cancel);
    }
    if let Some(n) = line.strip_prefix("test ") {
        let n: usize = n
            .trim()
            .parse()
            .map_err(|_| "test N needs a number".to_owned())?;
        return if (1..=list.len()).contains(&n) {
            Ok(Answer::Test(n))
        } else {
            Err(format!("there is no tool {n}"))
        };
    }
    let mut notes = Vec::new();
    for token in line.split_whitespace() {
        let (n, level) = token
            .split_once('=')
            .ok_or_else(|| format!("`{token}`: use N=read, N=ask or N=off"))?;
        let n: usize = n
            .parse()
            .map_err(|_| format!("`{token}`: N must be a number"))?;
        let item = list
            .get_mut(n.wrapping_sub(1))
            .ok_or_else(|| format!("there is no tool {n}"))?;
        let deliberate_read = level == "read!";
        let level = match level {
            "read" | "read!" => Some(ToolLevel::Read),
            "ask" => Some(ToolLevel::Ask),
            "off" => None,
            other => return Err(format!("`{other}` is not read, read!, ask or off")),
        };
        if level == Some(ToolLevel::Read) && sends_outward(&item.name) {
            return Err(format!(
                "{} sends outward, so it stays at ask first; every send is confirmed",
                item.name
            ));
        }
        if level == Some(ToolLevel::Read) && !deliberate_read && looks_like_it_writes(&item.name) {
            return Err(format!(
                "{} looks like it writes; type `{n}=read!` to set it to read anyway",
                item.name
            ));
        }
        item.level = level;
        notes.push(format!("{} is now {}", item.name, label(level)));
    }
    Ok(Answer::Changed(notes.join("; ")))
}

/// The levels to save: everything not Off.
#[must_use]
pub fn levels(list: &[Candidate]) -> BTreeMap<String, ToolLevel> {
    list.iter()
        .filter_map(|c| c.level.map(|l| (c.name.clone(), l)))
        .collect()
}

/// What to tell the operator after a test call. An answer is told from a
/// failure by the result's shape: a server reply is a wrapped untrusted
/// envelope whose body is not a tool error, and only a failure is scanned for
/// sign-in markers.
#[must_use]
pub fn test_outcome(result: &str) -> String {
    let sign_in =
        || "needs sign-in: authenticate this server with /mcp, then test again".to_owned();
    let needs_sign_in = |text: &str| {
        let lower = text.to_ascii_lowercase();
        [
            "401",
            "403",
            "unauthor",
            "sign in",
            "sign-in",
            "login",
            "authenticat",
        ]
        .iter()
        .any(|m| lower.contains(m))
    };
    if let Some((_source, body)) = crate::agentic::parse_untrusted(result) {
        return if body.starts_with("tool error:") {
            if needs_sign_in(&body) {
                sign_in()
            } else {
                format!("failed: {}", excerpt(&body))
            }
        } else {
            format!("answered: {}", excerpt(&body))
        };
    }
    if needs_sign_in(result) {
        return sign_in();
    }
    format!("failed: {}", excerpt(result))
}

/// The text with every control character (newlines included) turned into a
/// space, trimmed, at most 160 characters.
fn excerpt(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .chars()
        .take(160)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn def(name: &str, hint: Option<bool>) -> Value {
        let mut f = json!({"name": name, "description": "", "parameters": {}});
        if let Some(h) = hint {
            f["annotations"] = json!({"readOnlyHint": h});
        }
        json!({"type": "function", "function": f})
    }

    /// Real-world tool names across search, metrics, incidents and messaging.
    #[test]
    fn defaults_read_for_lookups_ask_for_messaging_off_for_the_rest() {
        for (name, want) in [
            ("docs__search", Some(ToolLevel::Read)),
            ("wiki__get_page", Some(ToolLevel::Read)),
            ("prom__query_metric", Some(ToolLevel::Read)),
            ("prom__list_metrics", Some(ToolLevel::Read)),
            ("pd__list_incidents", Some(ToolLevel::Read)),
            ("pd__get_incident", Some(ToolLevel::Read)),
            // Product-prefixed names seen on real servers.
            ("MaaS_GDrive__gdrive_get_file", Some(ToolLevel::Read)),
            ("MaaS_P4__p4_diff_rev", Some(ToolLevel::Read)),
            ("MaaS_Confluence__confluence_search", Some(ToolLevel::Read)),
            (
                "MaaS_NVBugs__nvbugs_get_bug_details_v2",
                Some(ToolLevel::Read),
            ),
            ("outlook__outlook_search_messages", Some(ToolLevel::Read)),
            ("teams__teams_list_chats", Some(ToolLevel::Read)),
            ("pa__pa_search_slack", Some(ToolLevel::Read)),
            ("x__health_check", Some(ToolLevel::Read)),
            ("MaaS_NVBugs__nvbugs_create_bug_v2", None),
            ("MaaS_NVBugs__nvbugs_update_bug_v2", None),
            ("outlook__outlook_create_draft", None),
            ("outlook__outlook_accept_event", None),
            ("x__get_and_purge", None),
            ("x__get_and_set", None),
            ("teams__teams_send_chat_message", Some(ToolLevel::Ask)),
            ("slack__send_message", Some(ToolLevel::Ask)),
            ("teams__send_chat_message", Some(ToolLevel::Ask)),
            ("pd__update_incident", None),
            ("pd__create_incident", None),
            ("pd__add_note_to_incident", None),
            ("db__drop_table", None),
            ("mystery", None),
        ] {
            assert_eq!(suggest(name, None), want, "{name}");
        }
    }

    #[test]
    fn a_server_saying_not_read_only_beats_a_read_looking_name() {
        assert_eq!(suggest("docs__get_and_purge", Some(false)), None);
        assert_eq!(suggest("docs__get_page", Some(true)), Some(ToolLevel::Read));
    }

    /// A server's hint alone never turns a write-looking tool on.
    #[test]
    fn a_read_only_hint_does_not_enable_a_write_looking_tool() {
        assert_eq!(suggest("db__drop_table", Some(true)), None);
    }

    #[test]
    fn the_wizard_proposes_changes_and_saves_only_what_is_on() {
        let defs = [
            def("docs__search", None),
            def("slack__send_message", None),
            def("db__drop_table", None),
        ];
        let mut list = candidates(&defs, &BTreeMap::new());
        let rendered = render(&list);
        assert!(rendered.contains("[off] db__drop_table"), "{rendered}");
        assert!(rendered.contains("[read] docs__search"), "{rendered}");
        assert_eq!(levels(&list).len(), 2);

        // Turn the write tool on deliberately, and a messaging tool to read is refused.
        let names: Vec<_> = list.iter().map(|c| c.name.as_str()).collect();
        let drop = names.iter().position(|n| *n == "db__drop_table").unwrap() + 1;
        let send = names
            .iter()
            .position(|n| *n == "slack__send_message")
            .unwrap()
            + 1;
        assert!(matches!(
            answer(&mut list, &format!("{drop}=ask")),
            Ok(Answer::Changed(_))
        ));
        assert!(answer(&mut list, &format!("{send}=read")).is_err());
        assert_eq!(levels(&list)["db__drop_table"], ToolLevel::Ask);
        assert_eq!(levels(&list)["slack__send_message"], ToolLevel::Ask);
        assert_eq!(answer(&mut list, "").unwrap(), Answer::Save);
        assert_eq!(answer(&mut list, "q").unwrap(), Answer::Cancel);
        assert_eq!(answer(&mut list, "test 1").unwrap(), Answer::Test(1));
        assert!(answer(&mut list, "test 9").is_err());
        assert!(answer(&mut list, "banana").is_err());
        assert!(answer(&mut list, "1=write").is_err());
    }

    #[test]
    fn a_configured_level_is_the_starting_point() {
        let defs = [def("docs__search", None)];
        let configured = BTreeMap::from([("docs__search".to_owned(), ToolLevel::Ask)]);
        assert_eq!(
            candidates(&defs, &configured)[0].level,
            Some(ToolLevel::Ask)
        );
    }

    /// An answer is told from a failure by its shape: a wrapped envelope whose
    /// body is not a tool error is an answer, whatever its text says; only a
    /// failure is scanned for sign-in markers.
    #[test]
    fn a_test_call_is_judged_by_the_shape_of_its_result() {
        // A real answer is shown as its body, not as the envelope tag, and a
        // working tool that merely mentions "login" is not a sign-in failure.
        let answered = crate::wrap_untrusted("srv__docs", "3 pages found\nmore");
        let out = test_outcome(&answered);
        assert!(out.starts_with("answered: 3 pages found more"), "{out}");
        assert!(!out.contains("<untrusted-data"), "{out}");

        let howto = crate::wrap_untrusted("srv__docs", "How to login to the portal");
        assert!(test_outcome(&howto).starts_with("answered:"));

        // A plain client error naming a sign-in marker is named as sign-in.
        let denied = test_outcome("error: HTTP 401 Unauthorized");
        assert!(denied.contains("/mcp"), "{denied}");

        // A wrapped tool error is a failure, so it is scanned for sign-in too.
        let tool_err = crate::wrap_untrusted("srv__docs", "tool error: 403 forbidden");
        assert!(test_outcome(&tool_err).contains("/mcp"));

        // Any other failure is reported as a failure with an excerpt.
        let refused = test_outcome("error: connection refused");
        assert!(
            refused.starts_with("failed: error: connection refused"),
            "{refused}"
        );
    }

    /// #3642: a write-looking tool can reach read, but only on purpose.
    #[test]
    fn a_write_like_tool_reaches_read_only_on_purpose() {
        let defs = [
            def("tracker__add_comment", None),
            def("docs__search", None),
            def("slack__send_message", None),
        ];
        let mut list = candidates(&defs, &BTreeMap::new());
        let rendered = render(&list);
        let names: Vec<_> = list.iter().map(|c| c.name.as_str()).collect();
        let add = names
            .iter()
            .position(|n| *n == "tracker__add_comment")
            .unwrap()
            + 1;
        let send = names
            .iter()
            .position(|n| *n == "slack__send_message")
            .unwrap()
            + 1;
        let tracker_row = rendered
            .lines()
            .find(|l| l.contains("tracker__add_comment"))
            .unwrap();
        let search_row = rendered
            .lines()
            .find(|l| l.contains("docs__search"))
            .unwrap();
        assert!(
            tracker_row.contains("(looks like it writes)"),
            "{tracker_row}"
        );
        assert!(!search_row.contains("(looks like it writes)"));
        let err = answer(&mut list, &format!("{add}=read")).unwrap_err();
        assert!(err.contains("=read!"), "{err}");
        assert_eq!(list[add - 1].level, None);
        assert!(matches!(
            answer(&mut list, &format!("{add}=read!")),
            Ok(Answer::Changed(_))
        ));
        assert_eq!(list[add - 1].level, Some(ToolLevel::Read));
        assert!(answer(&mut list, &format!("{send}=read!")).is_err());
        assert_eq!(list[send - 1].level, Some(ToolLevel::Ask));
        assert!(matches!(
            answer(&mut list, &format!("{add}=ask")),
            Ok(Answer::Changed(_))
        ));
        assert_eq!(list[add - 1].level, Some(ToolLevel::Ask));
        let mut t = Candidate {
            name: "tracker__add_comment".into(),
            suggested: None,
            level: None,
        };
        for _ in 0..3 {
            cycle(&mut t, true);
            assert_ne!(t.level, Some(ToolLevel::Read));
        }
        for _ in 0..3 {
            cycle(&mut t, false);
            assert_ne!(t.level, Some(ToolLevel::Read));
        }
    }
}

#[cfg(test)]
mod persist_tests {
    use super::*;

    /// The saved file round-trips through the real config loader, keeps the
    /// rest of the document, and replaces (not merges) the table.
    #[test]
    fn saved_levels_round_trip_and_keep_the_rest_of_the_file() {
        let before = "default_backend = \"x\"\n[runbook.tools]\n\"old__tool\" = \"read\"\n";
        let levels = BTreeMap::from([
            ("docs__search".to_owned(), ToolLevel::Read),
            ("slack__send_message".to_owned(), ToolLevel::Ask),
        ]);
        let text = crate::Config::with_runbook_tools(before, &levels, &BTreeMap::new()).unwrap();
        assert!(text.contains("default_backend"), "{text}");
        assert!(!text.contains("old__tool"), "{text}");
        let cfg: crate::Config = toml::from_str(&text).unwrap();
        let expected: BTreeMap<String, crate::config::ToolEntry> = levels
            .iter()
            .map(|(k, v)| (k.clone(), crate::config::ToolEntry::Level(*v)))
            .collect();
        assert_eq!(cfg.runbook().tools, expected);
        // An empty config gets the table created.
        let fresh = crate::Config::with_runbook_tools("", &levels, &BTreeMap::new()).unwrap();
        assert_eq!(
            toml::from_str::<crate::Config>(&fresh)
                .unwrap()
                .runbook()
                .tools,
            expected
        );
    }
}

#[cfg(test)]
mod cycle_tests {
    use super::*;

    fn item(name: &str, level: Option<ToolLevel>) -> Candidate {
        Candidate {
            name: name.into(),
            suggested: None,
            level,
        }
    }

    #[test]
    fn cycling_walks_off_read_ask_and_a_send_tool_never_reaches_read() {
        let mut t = item("docs__search", None);
        let mut seen = Vec::new();
        for _ in 0..4 {
            cycle(&mut t, true);
            seen.push(t.level);
        }
        assert_eq!(
            seen,
            [
                Some(ToolLevel::Read),
                Some(ToolLevel::Ask),
                None,
                Some(ToolLevel::Read)
            ]
        );
        let mut s = item("slack__send_message", None);
        for forward in [true, true, true, false, false, false] {
            cycle(&mut s, forward);
            assert_ne!(s.level, Some(ToolLevel::Read));
        }
    }
}
