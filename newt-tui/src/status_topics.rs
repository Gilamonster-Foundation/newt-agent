//! **`/status <topic>` — one read verb with named topics** (#2009 PR3).
//!
//! Nine commands printed nine kinds of read-only state, each with its own
//! top-level verb, its own help line and its own place in the operator's
//! memory. The radical cut folds them into one verb with topics, which is the
//! answer criterion 1 gives for a read: it performs, so it stays a verb — but
//! it does not need nine names.
//!
//! # Why this is a router and not nine moved handlers
//!
//! The handlers live in `chat.rs`, inside the session loop, reading locals
//! that have not been relocated to core yet (§5's precondition gate). Moving
//! them is PR7/PR9/PR10 work with its own relocation step; folding their
//! NAMES needs none of it.
//!
//! So `/status models` rewrites to `/models` and runs the existing arm. That
//! is not a shortcut — it is the property worth having: **one implementation,
//! reached by two doors**, which cannot drift because there is nothing to
//! drift from. A second renderer for `/status models` would be exactly the
//! sprawl `CLAUDE.md` measures in spinners.
//!
//! # Why the retired reads keep printing
//!
//! `/thinking` retired by redirecting and mutating NOTHING, because a
//! half-working mutator shim never gets to die. A read is not that: printing
//! twice harms no one, and §3.3's headless rule is explicit that **reads
//! print; they never open**. `newt solve`, the eval harness and wyvern all
//! read `/version` and `/workspace` off a pipe today.
//!
//! So the rule this module encodes, and that `slash_registry` tests:
//! **a retired MUTATOR must not mutate; a retired READ may still read.** The
//! verbs go on working through the deprecation window and are deleted
//! together in PR14b; what retires now is their claim on the top-level
//! surface and their nine help lines.

/// One topic of `/status`, and the command line it is a name for.
///
/// `routes_to` is the existing command, argument included — data, not a match
/// arm, so adding a topic is a row rather than a branch (`CLAUDE.md`'s three
/// Cs) and so the ONE list here is also what the help text and the refusal
/// enumerate. Three copies of this vocabulary is how it drifts.
pub(crate) struct Topic {
    pub(crate) name: &'static str,
    pub(crate) routes_to: &'static str,
}

/// The status topics. `info` is the default view and is reached by bare
/// `/status` as well as by name.
pub(crate) const TOPICS: &[Topic] = &[
    Topic {
        name: "info",
        routes_to: "info",
    },
    Topic {
        name: "config",
        routes_to: "config show",
    },
    Topic {
        name: "version",
        routes_to: "version",
    },
    Topic {
        name: "workspace",
        routes_to: "workspace",
    },
    Topic {
        name: "loadout",
        routes_to: "loadout",
    },
    Topic {
        name: "byline",
        routes_to: "byline",
    },
    Topic {
        name: "memory",
        routes_to: "memory",
    },
    Topic {
        name: "models",
        routes_to: "models",
    },
    Topic {
        name: "doctor",
        routes_to: "doctor",
    },
];

/// What `route` decided about an operator's line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Route {
    /// A `/status <topic>` line, rewritten to the command it names.
    Topic(String),
    /// `/status <something-else>` — refuse by NAME rather than falling
    /// through to a generic "unknown command", which would send the operator
    /// to `/help` to look for a verb that no longer exists.
    Unknown(String),
    /// Not a `/status <topic>` line; the caller's input stands unchanged.
    /// Bare `/status` lands here deliberately — the default view is the
    /// existing arm, and rewriting it would only add a hop.
    Passthrough,
}

/// Rewrite `/status <topic> [rest]` into the command that topic names.
///
/// The trailing arguments ride along, so `/status memory stats` reaches the
/// same handler `/memory stats` does. A topic is matched whole: `/status
/// modelsx` is unknown, not `models` with a stray suffix.
pub(crate) fn route(input: &str) -> Route {
    let trimmed = input.trim();
    let Some(body) = trimmed.strip_prefix('/') else {
        return Route::Passthrough;
    };
    let body = body.trim_start_matches('/');
    let Some(rest) = body.strip_prefix("status") else {
        return Route::Passthrough;
    };
    // `/statusx` is not `/status` with an argument.
    let rest = match rest.chars().next() {
        None => return Route::Passthrough, // bare `/status`: the default view
        Some(c) if c.is_whitespace() => rest.trim(),
        Some(_) => return Route::Passthrough,
    };
    if rest.is_empty() {
        return Route::Passthrough;
    }
    let (topic, tail) = rest
        .split_once(char::is_whitespace)
        .map_or((rest, ""), |(t, r)| (t, r.trim()));
    match TOPICS.iter().find(|t| t.name == topic) {
        Some(found) => {
            let mut out = format!("/{}", found.routes_to);
            if !tail.is_empty() {
                out.push(' ');
                out.push_str(tail);
            }
            Route::Topic(out)
        }
        None => Route::Unknown(topic.to_string()),
    }
}

/// The pointer a TYPED `/models` gets (#3571), or `None` for any other line.
///
/// `/models` is retired to `/status models`, but `/status models` is this
/// module's rewrite onto the existing `/models` arm, so by the time the arm
/// runs the two lines are identical. The typed spelling is therefore caught
/// BEFORE the rewrite, the way `/workspace` is caught by
/// `workspace_settings::requested`: the retired verb answers with its new
/// home, and the topic runs the one implementation.
pub(crate) fn retired_typed_read(input: &str) -> Option<String> {
    let verb = input.trim().strip_prefix('/')?.split_whitespace().next()?;
    // `/allow` and `/undo-lock` (#3571) work the same way: their arms stay
    // (reached through `settings_door`'s rewrite) and the typed word points.
    matches!(
        verb,
        "models" | "allow" | "undo-lock" | "rounds" | "tool-rounds" | "max-rounds" | "summarizer"
    )
    .then(|| crate::slash_registry::fallthrough_message(verb))
}

/// The `/settings permissions` doors (#3571), rewritten onto the arms that
/// run them. `Some(line)` is the equivalent of what the retired verb was:
///
/// - `/settings permissions allow [tail]` → `/allow [tail]` (an alias of
///   `/permissions [tail]`, which never had a behaviour of its own);
/// - `/settings permissions decisions reopen [n]` → `/undo-lock [n]`.
///
/// It stays a LINE rewrite rather than a `settings_form` field because the
/// reopen needs the session loop's `last_adjudicated`, and a line the loop
/// catches works mid-flow where a modal form cannot.
pub(crate) fn settings_door(input: &str) -> Option<String> {
    let rest = input
        .trim()
        .strip_prefix('/')?
        .strip_prefix("settings")?
        .strip_prefix(char::is_whitespace)?
        .trim_start();
    // `/settings rounds <value>` and `/settings summarizer [args]` (#3571)
    // rewrite onto the `/rounds` and `/summarizer` arms, so the configured
    // baseline and the summarizer config still come from where they do today.
    // A bare `/settings rounds` is left to the settings form.
    for (word, verb, needs_tail) in [
        ("rounds", "rounds", true),
        ("summarizer", "summarizer", false),
    ] {
        if let Some(tail) = whole_word(rest, word) {
            if needs_tail && tail.is_empty() {
                return None;
            }
            return Some(door_line(verb, tail));
        }
    }
    let rest = whole_word_rest(rest, "permissions")?;
    let (verb, tail) = if let Some(tail) = whole_word(rest, "allow") {
        ("allow", tail)
    } else {
        let after = whole_word(rest, "decisions")?.trim_start();
        ("undo-lock", whole_word(after, "reopen")?)
    };
    Some(door_line(verb, tail))
}

fn door_line(verb: &str, tail: &str) -> String {
    if tail.is_empty() {
        format!("/{verb}")
    } else {
        format!("/{verb} {tail}")
    }
}

/// `word` as a whole word at the start of `s`; the remainder, left-trimmed.
/// Unlike `whole_word` it requires something to follow.
fn whole_word_rest<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(word)?;
    rest.strip_prefix(char::is_whitespace).map(str::trim_start)
}

/// `word` at the start of `s`, as a whole word; the trimmed remainder.
fn whole_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(word)?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

/// The refusal for an unrecognized topic, naming every topic that exists.
///
/// Built from `TOPICS` so it cannot list a topic the router does not accept —
/// the failure mode of a hand-written list beside a match.
pub(crate) fn unknown_topic_message(topic: &str) -> String {
    let names: Vec<&str> = TOPICS.iter().map(|t| t.name).collect();
    format!(
        "/status has no `{topic}` topic. Try: {}  (bare /status shows the default view)",
        names.join(" · ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_topic_rewrites_to_the_command_it_names() {
        for topic in TOPICS {
            assert_eq!(
                route(&format!("/status {}", topic.name)),
                Route::Topic(format!("/{}", topic.routes_to)),
                "topic `{}` did not route",
                topic.name
            );
        }
    }

    /// Bare `/status` is the default view, not a rewrite — the existing arm
    /// already renders it, and a hop through the router would only add a way
    /// for the two to disagree.
    #[test]
    fn bare_status_passes_through() {
        assert_eq!(route("/status"), Route::Passthrough);
        assert_eq!(route("  /status  "), Route::Passthrough);
        assert_eq!(route("//status"), Route::Passthrough);
    }

    /// Arguments ride along, so a topic is a NAME for a command rather than a
    /// narrower version of it.
    #[test]
    fn trailing_arguments_reach_the_handler() {
        assert_eq!(
            route("/status memory stats"),
            Route::Topic("/memory stats".to_string())
        );
        assert_eq!(
            route("/status models capabilities"),
            Route::Topic("/models capabilities".to_string())
        );
        // ...including onto a topic that already carries one.
        assert_eq!(
            route("/status config"),
            Route::Topic("/config show".to_string())
        );
    }

    /// An unknown topic is refused BY NAME. Falling through would reach the
    /// generic "unknown command" and send the operator to `/help` to hunt for
    /// a verb this very PR retired.
    #[test]
    fn an_unknown_topic_is_named_and_the_real_ones_are_listed() {
        assert_eq!(
            route("/status frobnicate"),
            Route::Unknown("frobnicate".to_string())
        );
        let msg = unknown_topic_message("frobnicate");
        assert!(msg.contains("frobnicate"), "{msg}");
        for topic in TOPICS {
            assert!(msg.contains(topic.name), "{msg} omits {}", topic.name);
        }
    }

    /// #3571: typed `/models` (bare or `capabilities`) answers with its new
    /// home, while `/status models` still routes to the one implementation.
    #[test]
    fn typed_models_is_a_pointer_and_the_topic_still_routes() {
        for line in ["/models", "/models capabilities", "  /models  "] {
            let msg = retired_typed_read(line).expect(line);
            assert!(msg.contains("/status models"), "{msg}");
            assert!(!msg.contains("unknown command"), "{msg}");
        }
        for line in ["/status models", "/model", "/modelsx", "models", "/status"] {
            assert_eq!(retired_typed_read(line), None, "{line}");
        }
        assert_eq!(
            route("/status models capabilities"),
            Route::Topic("/models capabilities".to_string())
        );
    }

    /// #3571: `/allow` and `/undo-lock` answer with their new home when typed,
    /// and the `/settings permissions` doors reach the same arms.
    #[test]
    fn allow_and_undo_lock_point_and_their_settings_doors_rewrite() {
        for (line, home) in [
            ("/allow", "/settings permissions allow"),
            ("/allow audit 5", "/settings permissions allow"),
            ("/undo-lock 2", "/settings permissions decisions reopen"),
        ] {
            let msg = retired_typed_read(line).expect(line);
            assert!(msg.contains(home), "{msg}");
        }
        for (line, want) in [
            ("/settings permissions allow", Some("/allow")),
            (
                "/settings permissions allow audit 5",
                Some("/allow audit 5"),
            ),
            (
                "/settings permissions decisions reopen 2",
                Some("/undo-lock 2"),
            ),
            (
                "/settings  permissions  decisions  reopen",
                Some("/undo-lock"),
            ),
            ("/settings permissions", None),
            ("/settings permissions allowed", None),
            ("/settings permissions decisions", None),
            ("/settings permissions decisions reopened 2", None),
            ("/settings posture strict", None),
            ("/permissions allow", None),
        ] {
            assert_eq!(settings_door(line).as_deref(), want, "{line}");
        }
    }

    /// #3571: `/rounds` (and its aliases) and `/summarizer` point when typed;
    /// their `/settings` doors rewrite onto the arms that do the work.
    #[test]
    fn rounds_and_summarizer_point_and_their_settings_doors_rewrite() {
        for (line, home) in [
            ("/rounds", "/settings rounds"),
            ("/rounds 50", "/settings rounds"),
            ("/tool-rounds double", "/settings rounds"),
            ("/max-rounds unlimited", "/settings rounds"),
            ("/summarizer", "/settings summarizer"),
            ("/summarizer timeout 30", "/settings summarizer"),
        ] {
            let msg = retired_typed_read(line).expect(line);
            assert!(msg.contains(home), "{line}: {msg}");
        }
        for (line, want) in [
            ("/settings rounds 50", Some("/rounds 50")),
            ("/settings rounds double", Some("/rounds double")),
            ("/settings rounds unlimited", Some("/rounds unlimited")),
            ("/settings rounds config", Some("/rounds config")),
            ("/settings rounds", None),
            ("/settings roundsx 5", None),
            ("/settings summarizer", Some("/summarizer")),
            (
                "/settings summarizer timeout 30",
                Some("/summarizer timeout 30"),
            ),
            ("/settings summarizerx", None),
        ] {
            assert_eq!(settings_door(line).as_deref(), want, "{line}");
        }
    }

    /// Whole-word matching, in both directions.
    #[test]
    fn near_misses_are_not_topics() {
        assert_eq!(route("/statusx"), Route::Passthrough);
        assert_eq!(route("/statusx models"), Route::Passthrough);
        assert_eq!(
            route("/status modelsx"),
            Route::Unknown("modelsx".to_string())
        );
        assert_eq!(route("/version"), Route::Passthrough);
        assert_eq!(route("hello /status models"), Route::Passthrough);
    }

    /// **Every topic names a REGISTERED command, and every retired read is
    /// reachable as a topic.** The join, both ways.
    ///
    /// A topic that routes to an unregistered verb is a dead door; a retired
    /// read with no topic is a command the cut removed from the help without
    /// giving it a new name. Both are silent failures — the router would go
    /// on compiling, and the operator would find out.
    #[test]
    fn the_topics_and_the_retired_reads_are_the_same_set() {
        for topic in TOPICS {
            let verb = topic
                .routes_to
                .split_whitespace()
                .next()
                .expect("a topic routes somewhere");
            assert!(
                crate::slash_registry::lookup(verb).is_some(),
                "topic `{}` routes to `/{verb}`, which is not registered",
                topic.name
            );
        }

        // ...and the other direction, over the rows that declare `/status` as
        // their destination.
        for command in crate::slash_registry::COMMANDS {
            let crate::slash_registry::Surface::Retired(dest) = command.surface else {
                continue;
            };
            let Some(topic) = dest.strip_prefix("/status ") else {
                continue;
            };
            assert!(
                TOPICS.iter().any(|t| t.name == topic),
                "`/{}` retires to `/status {topic}`, which is not a topic",
                command.name
            );
        }
    }

    /// Anti-vacuous twin: the loop above proves nothing if no row retires to
    /// `/status`.
    ///
    /// **7 → 6: `/models` was never a real retirement.** Its row pointed at
    /// `/status models`, which is this module's rewrite BACK to `/models` —
    /// the live implementation. Un-retiring it (the `/models` discoverability
    /// fix) drops the count by one without weakening this guard: what it
    /// exists to prove is that rows DO retire into `/status`.
    ///
    /// **6 → 5: Step 27.13 restores `/workspace` as the operator editor.**
    /// `/status workspace` remains a read: chat intercepts the editor request
    /// before this router rewrites the status topic to its existing read arm.
    /// The five other retired rows must remain, alongside that distinction.
    #[test]
    fn something_actually_retired_into_status() {
        let count = crate::slash_registry::COMMANDS
            .iter()
            .filter(|c| {
                matches!(c.surface, crate::slash_registry::Surface::Retired(d)
                    if d.starts_with("/status "))
            })
            .count();
        assert!(
            count >= 5,
            "only {count} rows retired into /status; the fold is eight topics"
        );
        let workspace = crate::slash_registry::lookup("workspace").unwrap();
        assert_eq!(workspace.surface, crate::slash_registry::Surface::Slash);
        assert_eq!(
            workspace.disposition,
            crate::slash_registry::Disposition::Panel
        );
        assert!(crate::workspace_settings::requested("/workspace"));
        assert!(!crate::workspace_settings::requested("/status workspace"));
        assert_eq!(
            route("/status workspace"),
            Route::Topic("/workspace".to_string())
        );
    }

    /// Anti-drift: the table is the only list, so nothing here may name a
    /// topic that routes nowhere.
    #[test]
    fn no_topic_routes_to_an_empty_command() {
        for topic in TOPICS {
            assert!(!topic.name.is_empty());
            assert!(!topic.routes_to.is_empty(), "{} routes nowhere", topic.name);
        }
        assert_eq!(TOPICS.len(), 9);
        assert_eq!(route("/status doctor"), Route::Topic("/doctor".to_string()));
    }
}

// Model: GPT-6 | Harness: Codex | Operator: S Hartsock | Time: 15:02 EST | Date: 2026-12-17
