//! `/prompt` · `/vi` · `/emacs` · `/nano` · `/edit-mode` · `/thinking` · `/nudge` ·
//! `/psyche` — the session-setting commands. The editor-family ones set an
//! `NEWT_*` env var a later step in `run_chat` picks up; `/psyche` owns every
//! effort dial (#1665): bare `/psyche` opens the panel (intercepted in
//! `chat.rs` on a rich TTY; here it renders the text status view for the
//! piped/lean path), and `/psyche cognition|tenacity|initiative <level>` are the text
//! setters that mutate the process-globals. The retired top-level
//! `/cognition` + `/tenacity` print a redirect and mutate NOTHING. Moved from
//! the `dispatch_slash` match in `lib.rs`.

use newt_core::agentic::print_newt;

use crate::settings_form::{self, Field};
use crate::{current_prompt_and_preview, prompt_token_help, strip_one_quote_pair};

/// Perform one setting change through the single mutation path (#1981) and
/// return the line it produced.
///
/// Every absorbed verb in this module goes through here, and there is no arm
/// that skips it. `Ok` and `Err` collapse to one string because a caller has
/// nothing different to do with a refusal — the message already says what the
/// field accepts.
fn apply_setting(field: Field, value: &str, via: &str) -> String {
    match settings_form::apply_and_record(field, value, via) {
        Ok(msg) | Err(msg) => msg,
    }
}

/// Handle the session-setting command family. Always returns `Ok(true)` (none
/// of these end the session).
pub(crate) fn dispatch(
    cmd: &str,
    arg1: &str,
    input: &str,
    workspace: &str,
    color: bool,
    verbose: bool,
) -> anyhow::Result<bool> {
    match cmd {
        "prompt" if arg1 == "set" => {
            // Everything after "prompt set " is the literal template — taken
            // from the RAW input so internal/trailing spaces survive, with one
            // layer of surrounding quotes stripped. Applies for the session
            // (via NEWT_PROMPT, which the per-turn prompt build reads first);
            // put it in `[tui] prompt` to persist.
            let template = input
                .trim_start_matches('/')
                .strip_prefix("prompt")
                .and_then(|s| s.trim_start().strip_prefix("set"))
                .map(|s| s.strip_prefix(' ').unwrap_or(s))
                .map(strip_one_quote_pair)
                .unwrap_or("");
            if template.is_empty() {
                print_newt(
                    "usage: /prompt set \"<template>\"  (try /prompt for the token list)",
                    color,
                    verbose,
                );
            } else {
                // #2009 PR5: ABSORBED into `/settings prompt`. The verb keeps
                // its prose — a rendered preview says more than a template
                // echoed back — but no longer owns a write. This arm used to
                // call `set_var` itself, which is exactly the "one mutation
                // path is aspirational rather than true" the `/vi` arm below
                // warns about, and it is why the setting had no receipt.
                apply_setting(Field::Prompt, template, "/prompt set");
                let (_t, preview) = current_prompt_and_preview(workspace);
                print_newt(
                    &format!("prompt set for this session — preview: {preview}"),
                    color,
                    verbose,
                );
                print_newt(
                    "(add to [tui] prompt to persist — use $NAME macros there to avoid TOML escaping)",
                    color,
                    verbose,
                );
            }
        }

        "prompt" if matches!(arg1, "reset" | "default" | "clear") => {
            // Through the same writer, so the release is recorded too. `reset`
            // is a VALUE of the field, not a second act.
            apply_setting(Field::Prompt, "reset", "/prompt reset");
            print_newt(
                "prompt reset to your [tui] prompt / the built-in default.",
                color,
                verbose,
            );
        }

        "prompt" => {
            print_newt(
                "Prompt tokens — `/prompt set \"<template>\"` to change, or `[tui] prompt` to persist:",
                color,
                verbose,
            );
            for line in prompt_token_help() {
                println!("{line}");
            }
            print_newt(
                "In config.toml prefer the $NAME macros — the \\x forms are eaten by TOML \
                 (use a 'literal string' or doubled \\\\).",
                color,
                verbose,
            );
            let (tmpl, preview) = current_prompt_and_preview(workspace);
            print_newt(&format!("current: {tmpl:?}"), color, verbose);
            print_newt(&format!("preview: {preview}"), color, verbose);
        }

        "vi" | "emacs" | "nano" | "edit-mode" => {
            // Switch the line-editor key bindings for the rest of the session.
            // Sets NEWT_EDIT_MODE; the editor rebuild + the is_vi/caret recompute
            // back in `run_chat` (after every slash command) pick it up.
            let want = match cmd {
                "vi" => Some("vi"),
                "emacs" => Some("emacs"),
                "nano" => Some("nano"),
                _ => match arg1.to_lowercase().as_str() {
                    "vi" | "vim" => Some("vi"),
                    "emacs" => Some("emacs"),
                    "nano" => Some("nano"),
                    _ => None,
                },
            };
            // #1981: ABSORBED into `/settings edit-mode`. These verbs still
            // work — operators have muscle memory, and a removed command that
            // says "unknown" is worse than the four verbs were — but they no
            // longer own a mutation of their own. Everything routes through
            // `settings_form::apply`, which is the single site a provenance
            // receipt can attach to (#1965). Leaving the old `set_var` here
            // would make "one mutation path" aspirational rather than true.
            match want {
                Some(m) => {
                    print_newt(
                        &apply_setting(Field::EditMode, m, &format!("/{cmd}")),
                        color,
                        verbose,
                    );
                    print_newt(
                        &settings_form::moved_notice(cmd, Field::EditMode),
                        color,
                        verbose,
                    );
                }
                None => print_newt(
                    "usage: /settings edit-mode <vi|emacs|nano>  (or just /vi, /emacs, /nano)",
                    color,
                    verbose,
                ),
            }
        }

        // #1981: ABSORBED into `/settings nudge`. The verb keeps its prose —
        // "nudges OFF for this session" says more than "action-pressure
        // nudges: off" — but no longer owns a write: `settings_form::apply`
        // performs every one.
        "nudge" => match arg1 {
            "off" => {
                apply_setting(Field::Nudge, "off", "/nudge");
                print_newt(
                    "action-pressure nudges OFF for this session (narration rescue, \
                     workflow repair steering, plan pushes) — factual corrections stay on",
                    color,
                    verbose,
                );
            }
            "on" => {
                apply_setting(Field::Nudge, "on", "/nudge");
                print_newt("action-pressure nudges ON (default)", color, verbose);
            }
            "" | "status" => {
                print_newt(
                    &format!(
                        "action-pressure nudges: {}  (/settings nudge <on|off>)",
                        if settings_form::nudges_off() {
                            "OFF"
                        } else {
                            "on"
                        }
                    ),
                    color,
                    verbose,
                );
            }
            _ => print_newt(
                "usage: /settings nudge <on|off>  (/nudge status shows it)",
                color,
                verbose,
            ),
        },

        // #1665: retired top-levels. Redirect WITHOUT mutating — a habitual
        // `/tenacity relentless` must not half-work through a deprecation shim,
        // or the shim never gets to die.
        "tenacity" | "cognition" => print_newt(&retired_dial_redirect(cmd), color, verbose),

        // #2044: retired the same way, and for the same reason — one door per
        // setting. The reasoning display is a `/settings` field like any
        // other, and a second verb that only ever forwarded to it was a second
        // place for the vocabulary to drift. It already had: this arm matched
        // a literal `"on" | "off"` while the field had grown `fold | stream |
        // off`, so `/thinking fold` was refused for a value the panel took.
        //
        // Redirects WITHOUT mutating, per the retirement discipline above: a
        // habitual `/thinking fold` must not half-work through a shim, or the
        // shim never gets to die.
        "thinking" => print_newt(
            &format!(
                "/thinking folded into /settings — /settings opens the form; \
                 text: /settings thinking <{}>  (nothing changed)",
                Field::Thinking.accepts_hint()
            ),
            color,
            verbose,
        ),

        // /psyche owns the dials (#1665): bare = panel (intercepted in chat.rs
        // on a rich TTY; HERE bare renders the text status for piped/lean),
        // `status` = text view, `cognition`/`tenacity`/`initiative` = text setters,
        // `obsessive` = max the live dials. Subcommand args live past arg1, so
        // re-derive the full remainder from the raw input.
        "psyche" => {
            let rest = input
                .trim_start()
                .trim_start_matches('/')
                .strip_prefix("psyche")
                .unwrap_or("")
                .trim();
            print_newt(&psyche_command(rest), color, verbose);
        }

        other => {
            unreachable!("commands::settings::dispatch routed a non-setting command: {other:?}")
        }
    }
    Ok(true)
}

/// The round-budget side effect is intentionally keyed to the raw operator
/// override, not an automatic persona/config/model-family resolution.
fn explicit_relentless_round_note() -> Option<&'static str> {
    matches!(
        newt_core::tenacity::cli_tenacity(),
        Some(newt_core::Tenacity::Relentless)
    )
    .then_some(
        "explicit relentless tenacity makes the initial tool-round allowance effectively unlimited; an explicit `/rounds` overrides the initial value; progress renewal still applies",
    )
}

/// The `<auto|level…>` usage fragment for a dial, built from its `all()` so a
/// level added to the enum cannot be missing from the help.
fn level_usage<'a>(labels: impl IntoIterator<Item = &'a str>) -> String {
    std::iter::once("auto")
        .chain(labels)
        .collect::<Vec<_>>()
        .join("|")
}

/// Build the `/psyche tenacity` response and, when `arg` names a level,
/// install it as the explicit override (tenacity's only input). Pure for the
/// show/list/error paths; the set path mutates the process-global via
/// `set_cli_tenacity`.
fn tenacity_command(arg: &str) -> String {
    use newt_core::tenacity::{effective_tenacity, Tenacity};
    let usage = format!(
        "(/psyche tenacity <{}>|list)",
        level_usage(Tenacity::all().map(Tenacity::label))
    );
    match arg.trim() {
        "" | "status" | "show" => {
            let t = effective_tenacity();
            let rounds = explicit_relentless_round_note()
                .map(|note| format!("  {note}."))
                .unwrap_or_default();
            format!(
                "tenacity: {} — {}{rounds}  {usage}",
                t.label(),
                t.describe()
            )
        }
        "list" => {
            let mut out = String::from("tenacity levels (normal → relentless):");
            out.push_str("\n  auto       normal, unless set explicitly");
            // Snapshot the active level ONCE, so a concurrent override change
            // cannot slip the "← active" marker off every row.
            let active_level = effective_tenacity();
            for t in Tenacity::all() {
                let active = if t == active_level { " ← active" } else { "" };
                out.push_str(&format!("\n  {:<10} {}{active}", t.label(), t.describe()));
            }
            if let Some(note) = explicit_relentless_round_note() {
                out.push_str(&format!("\n  rounds     {note}."));
            }
            out
        }
        // review-2 #2: clear the override so tenacity is `normal` again.
        "auto" | "inherit" | "reset" => {
            // #1981: the clear AND the #1668 unpin both live in
            // `settings_form::apply` now — releasing the dial is an operator
            // action, and an action that leaves no record is the #1965 defect.
            apply_setting(Field::Tenacity, "auto", "/psyche tenacity");
            format!(
                "tenacity → auto (override cleared) — now {}",
                effective_tenacity().label()
            )
        }
        other => match other.parse::<Tenacity>() {
            Ok(level) => {
                // Only a PARSED level reaches the mutation path — the error
                // arm below mutates nothing and records nothing.
                apply_setting(Field::Tenacity, level.label(), "/psyche tenacity");
                let rounds = if level == Tenacity::Relentless {
                    "; initial tool-round allowance → effectively unlimited (an explicit `/rounds` overrides the initial value; progress renewal still applies)"
                } else {
                    ""
                };
                format!(
                    "tenacity → {} — {}{rounds}",
                    level.label(),
                    level.describe()
                )
            }
            Err(e) => format!("{e}  {usage}"),
        },
    }
}

/// Build the `/psyche initiative` response and, when `arg` names a level,
/// install it as the explicit override (the highest-priority input in
/// [`newt_core::initiative::effective_initiative`]). Pure for the
/// show/list/error paths.
fn initiative_command(arg: &str) -> String {
    use newt_core::initiative::{effective_initiative, Initiative};
    let usage = format!(
        "(/psyche initiative <{}>|list)",
        level_usage(Initiative::all().map(Initiative::label))
    );
    match arg.trim() {
        "" | "status" | "show" => {
            let i = effective_initiative();
            format!("initiative: {} — {}  {usage}", i.label(), i.describe())
        }
        "list" => {
            let mut out = String::from("initiative levels (patient → eager):");
            out.push_str("\n  auto       inherit from the persona / config / model family");
            let active_level = effective_initiative();
            for i in Initiative::all() {
                let active = if i == active_level { " ← active" } else { "" };
                out.push_str(&format!("\n  {:<10} {}{active}", i.label(), i.describe()));
            }
            out
        }
        "auto" | "inherit" | "reset" => {
            apply_setting(Field::Initiative, "auto", "/psyche initiative");
            format!(
                "initiative → auto (override cleared) — now {} (from persona / config / model family)",
                effective_initiative().label()
            )
        }
        other => match other.parse::<Initiative>() {
            Ok(level) => {
                apply_setting(Field::Initiative, level.label(), "/psyche initiative");
                format!("initiative → {} — {}", level.label(), level.describe())
            }
            Err(e) => format!("{e}  {usage}"),
        },
    }
}

/// Build the `/cognition` response and, when `arg` names a level (or `off`/`auto`),
/// install the session override — the highest-priority input in
/// [`newt_core::cognition::resolve_cognition`], layered over the active persona's
/// `cognition:`. Pure for the show/list/error paths; the set paths mutate the
/// process-global via `set_cli_cognition`.
fn cognition_command(arg: &str) -> String {
    use newt_core::cognition::{cli_cognition, CognitionOverride};
    use newt_core::role_profile::Cognition;
    let levels: Vec<&str> = Cognition::all().into_iter().map(Cognition::label).collect();
    let usage = format!("(/psyche cognition <{}>|off|auto|list)", levels.join("|"));
    match arg.trim() {
        "" | "status" | "show" => {
            match cli_cognition() {
                CognitionOverride::Unset => {
                    format!("cognition: auto — follows the active persona's `cognition:` (or off)  {usage}")
                }
                CognitionOverride::Off => {
                    format!("cognition: off — no reasoning controls sent, overriding any persona  {usage}")
                }
                CognitionOverride::Set(c) => format!(
                    "cognition: {} — {}  (session override, beats the persona)  {usage}",
                    c.label(),
                    c.describe()
                ),
            }
        }
        "list" => {
            let active = cli_cognition();
            let mut out = String::from("cognition levels (light → deep):");
            for c in Cognition::all() {
                let mark = if matches!(active, CognitionOverride::Set(a) if a == c) {
                    " ← override"
                } else {
                    ""
                };
                out.push_str(&format!("\n  {:<14} {}{mark}", c.label(), c.describe()));
            }
            out.push_str("\n  off            no reasoning controls (overrides the persona)");
            out.push_str("\n  auto           follow the active persona (default)");
            out
        }
        // #1981: all three set paths go through `settings_form::apply`, which
        // owns the write AND the #1668 posture mark — including `auto`, which
        // UNPINS the axis and is just as much an operator action.
        "off" | "none" => {
            apply_setting(Field::Cognition, "off", "/psyche cognition");
            "cognition → off — no reasoning controls will be sent".to_string()
        }
        "auto" | "reset" | "persona" => {
            apply_setting(Field::Cognition, "auto", "/psyche cognition");
            "cognition → auto — following the active persona".to_string()
        }
        other => match other.parse::<Cognition>() {
            Ok(level) => {
                apply_setting(Field::Cognition, level.label(), "/psyche cognition");
                format!("cognition → {} — {}", level.label(), level.describe())
            }
            Err(e) => format!("{e}  {usage}"),
        },
    }
}

/// The one reading of a typed `/flock shepherd [on|off]` line (#3370, #3569),
/// for the chat loop and the plan approval's discussion field alike. `None`:
/// the line is another command. Otherwise the state to set (`None` when bare),
/// or the usage line that refuses any other argument.
pub(crate) fn parse_shepherding(
    line: &str,
) -> Option<Result<Option<newt_core::config::ShepherdSetting>, String>> {
    use newt_core::config::ShepherdSetting;
    let body = line.trim_start().strip_prefix('/')?.trim_start_matches('/');
    let mut words = body.split_whitespace();
    (words.next()? == "flock" && words.next() == Some("shepherd")).then(|| {
        let args: Vec<String> = words.map(str::to_ascii_lowercase).collect();
        match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            [] => Ok(None),
            ["on"] => Ok(Some(ShepherdSetting::On)),
            ["off"] => Ok(Some(ShepherdSetting::Off)),
            _ => Err(format!(
                "usage: /flock shepherd [on|off] (got `{}`)",
                args.join(" ")
            )),
        }
    })
}

/// `/flock shepherd [on|off]` (#3370), run from the typed `line`: bare, the
/// state and what shepherding is; `on`/`off`, set and the receipt; else the
/// usage.
pub(crate) fn shepherding_command(line: &str) -> String {
    match parse_shepherding(line).unwrap_or_else(|| Err("usage: /flock shepherd [on|off]".into()))
    {
        Ok(None) => format!(
            "shepherding is {} (/flock shepherd on|off).\n{}",
            settings_form::shepherding(),
            newt_core::config::SHEPHERDING_HINT
        ),
        Ok(Some(to)) => settings_form::set_shepherding(to, "/flock shepherd"),
        Err(usage) => usage,
    }
}

/// The retired top-level dials' redirect line (#1665) — pure so the exact
/// wording is pinned by test: it must name the panel AND the text-setter form,
/// and say plainly that nothing changed.
fn retired_dial_redirect(cmd: &str) -> String {
    format!(
        "/{cmd} folded into /psyche — /psyche opens the dial panel; \
         text: /settings {cmd} <level>  (nothing changed)"
    )
}

/// `/psyche` — every effort dial under one command (#1665). `rest` is the raw
/// remainder after "psyche": empty / `status` renders the text posture view
/// (bare `/psyche` only reaches here on the piped/lean path — a rich TTY
/// intercepts it in `chat.rs` and opens the panel), `cognition …` /
/// `tenacity …` / `initiative …` delegate to the text setters, `obsessive`
/// engages the max-effort posture, and `edit` points at the panel's TTY
/// requirement.
fn psyche_command(rest: &str) -> String {
    use newt_core::cognition::{cli_cognition, CognitionOverride};
    use newt_core::initiative::effective_initiative;
    use newt_core::tenacity::effective_tenacity;
    let rest = rest.trim();
    let (sub, arg) = match rest.split_once(char::is_whitespace) {
        Some((s, a)) => (s, a.trim()),
        None => (rest, ""),
    };
    // `/psyche obsessive` — engage the max-effort posture's two dials.
    // Initiative is left alone, by design: the deepest thinking and acting
    // after one round pull against each other.
    // Crew is a startup gate (crew_runner is built once at launch), so it can't
    // be turned on mid-session; say so honestly and point at the launch flag.
    if sub.eq_ignore_ascii_case("obsessive") || sub.eq_ignore_ascii_case("obsessive-relentless") {
        // #1981: the posture still means what `psyche` says it means — the
        // constants are that module's to own — but engaging it is two ordinary
        // setting changes, so it takes the same path, the same #1668 pins and
        // the same record as `/settings cognition meticulous` would.
        let (cog, ten) = (
            newt_core::psyche::OBSESSIVE_COGNITION,
            newt_core::psyche::OBSESSIVE_TENACITY,
        );
        apply_setting(Field::Cognition, cog.label(), "/psyche obsessive");
        apply_setting(Field::Tenacity, ten.label(), "/psyche obsessive");
        return format!(
            "obsessive engaged (live): cognition → {}, tenacity → {}, \
             initial tool-round allowance → effectively unlimited (an explicit \
             `/rounds` overrides the initial value; progress renewal still applies); initiative stays {}.\n\
             crew is a launch gate — relaunch with `newt --obsessive` (or set \
             NEWT_TEAM) to add the crew this session.",
            cog.label(),
            ten.label(),
            effective_initiative().label()
        );
    }
    match sub {
        "cognition" => return cognition_command(arg),
        "tenacity" => return tenacity_command(arg),
        "initiative" => return initiative_command(arg),
        // Reached only where chat.rs did NOT open the panel (piped / lean).
        // Reached only when chat.rs did NOT open the panel: a lean build, a
        // piped session, or a malformed alias (extra arguments) — so the
        // message must never assert the terminal is incapable (review v2:
        // `/psyche edit extra` on a rich TTY landed here and was told its
        // interactive terminal wasn't one).
        "edit" => {
            return if arg.is_empty() {
                "/psyche opens the dial panel on the rich TUI with an \
                 interactive terminal; here, /psyche status shows the text \
                 view and /psyche cognition / tenacity / initiative <level> \
                 change the dials."
                    .to_string()
            } else {
                format!(
                    "usage: /psyche edit takes no arguments (got `{arg}`) — \
                     bare /psyche opens the dial panel"
                )
            }
        }
        "" | "status" | "show" => {}
        other => {
            return format!(
                "unknown /psyche subcommand `{other}` — usage: /psyche \
                 [status|cognition <level>|tenacity <level>|initiative <level>|obsessive]"
            )
        }
    }
    // Show the EFFECTIVE cognition + where it resolves from (review-2 #6): a
    // status view, not just an override inspector.
    let cog = match cli_cognition() {
        CognitionOverride::Off => "off — no reasoning controls (session override)".to_string(),
        CognitionOverride::Set(c) => {
            format!("{} — {} (session override)", c.label(), c.describe())
        }
        CognitionOverride::Unset => match newt_core::cognition::persona_cognition() {
            Some(c) => format!("{} — {} (from the active persona)", c.label(), c.describe()),
            None => "auto — no reasoning controls (no persona sets it)".to_string(),
        },
    };
    let ten = effective_tenacity();
    let init = effective_initiative();
    let init_from = if newt_core::initiative::cli_initiative().is_some() {
        "session override"
    } else if newt_core::initiative::persona_initiative().is_some() {
        "from the active persona"
    } else if newt_core::initiative::model_default_initiative().is_some() {
        "model default"
    } else {
        "config default"
    };
    // Mirror newt-cli's startup gate: the crew runner is built iff NEWT_TEAM is set.
    let crew = if std::env::var("NEWT_TEAM").is_ok() {
        "on"
    } else {
        "off"
    };
    let mut out = String::from("psyche — how hard the agent works (orthogonal dials):");
    out.push_str(&format!("\n  cognition   {cog}"));
    out.push_str(
        "\n              backend-specific reasoning depth             (/psyche cognition)",
    );
    out.push_str(&format!(
        "\n  tenacity    {} — {}",
        ten.label(),
        ten.describe()
    ));
    out.push_str("\n              how long it pursues the task            (/psyche tenacity)");
    if let Some(note) = explicit_relentless_round_note() {
        out.push_str(&format!("\n              {note}."));
    }
    out.push_str(&format!(
        "\n  initiative  {} — {} ({init_from})",
        init.label(),
        init.describe()
    ));
    out.push_str("\n              how much it looks before acting         (/psyche initiative)");
    out.push_str(&format!("\n  crew        {crew}"));
    out.push_str(
        "\n              how many minds work the task                   (NEWT_TEAM / newt crew)",
    );
    out.push_str(&format!("\n  shepherding {}", settings_form::shepherding()));
    out.push_str(
        "\n              a flock of sub-agents carries out the plan    (/flock shepherd on|off)",
    );
    out.push_str(&format!(
        "\nobsessive = cognition {} + tenacity {} + crew on; initiative is left alone.",
        newt_core::psyche::OBSESSIVE_COGNITION.label(),
        newt_core::psyche::OBSESSIVE_TENACITY.label()
    ));
    out.push_str(
        "\n/psyche — open the dial panel (rich TUI build + interactive terminal) · \
         /psyche cognition|tenacity|initiative <level> — text setters.",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::{cognition_command, tenacity_command};
    use crate::settings_form::{self, Field, ValueSpace};

    /// **Every value the field declares must be reachable through the slash
    /// command.** Not "fold and stream are accepted" — that would be a third
    /// copy of the list, and a fourth value would desync it again.
    ///
    /// This is the defect the test exists for, observed live: the dispatcher
    /// matched a literal `"on" | "off"` while `Field::Thinking` had grown to
    /// `fold | stream | off`. `/thinking fold` answered
    /// `usage: /settings thinking <on|off>` for a value the settings panel
    /// accepted, so the two doors onto one setting disagreed about what the
    /// setting was. The arm now delegates to `Field::accepts`, and this walks
    /// the declared vocabulary so a future value cannot ship half-wired.
    #[test]
    fn every_declared_thinking_value_is_reachable_through_the_slash_command() {
        let ValueSpace::Choice(values) = Field::Thinking.value_space() else {
            panic!("thinking is a fixed vocabulary, not a number");
        };
        assert!(
            values.len() >= 3,
            "the three-way vocabulary is the point: {values:?}"
        );
        for (value, _) in &values {
            assert_eq!(
                Field::Thinking.accepts(value).as_deref(),
                Some(*value),
                "`/thinking {value}` must reach the field it is declared on"
            );
        }
        // The alias predates the three-way vocabulary and still means "show me
        // the reasoning", which is now the default rather than a third thing.
        assert_eq!(Field::Thinking.accepts("on").as_deref(), Some("fold"));
        // …and nonsense is still refused, so delegating did not open the door.
        assert_eq!(Field::Thinking.accepts("maybe"), None);
    }

    /// The no-argument usage line names the REAL vocabulary rather than a
    /// frozen literal, so it cannot go stale the way the match arm did.
    #[test]
    fn thinking_usage_is_derived_from_the_declared_values() {
        let hint = Field::Thinking.accepts_hint();
        for want in ["fold", "stream", "off"] {
            assert!(hint.contains(want), "usage omits `{want}`: {hint}");
        }
        assert!(
            !hint.contains("on|off"),
            "the stale two-value literal is back: {hint}"
        );
    }

    #[test]
    fn cognition_status_list_set_off_auto_and_error_are_informative() {
        use newt_core::cognition::{cli_cognition, set_cli_cognition, CognitionOverride};
        use newt_core::role_profile::Cognition;
        let _g = newt_core::test_guard::GlobalSettingsGuard::acquire();
        // Start clean; the guard restores the process-global on drop.
        let restore = cli_cognition();
        set_cli_cognition(CognitionOverride::Unset);

        // Status (unset) explains it follows the persona and shows usage —
        // pointing at the /psyche subcommand form, not the retired top-level.
        let status = cognition_command("");
        assert!(status.starts_with("cognition: auto"), "{status}");
        assert!(status.contains("/psyche cognition"), "{status}");
        // List enumerates every level plus off/auto.
        let list = cognition_command("list");
        for label in ["zen", "rational", "thoughtful", "meticulous", "off", "auto"] {
            assert!(list.contains(label), "list missing {label}: {list}");
        }
        // Setting a level installs the override live.
        let msg = cognition_command("meticulous");
        assert!(msg.contains("meticulous"), "{msg}");
        assert_eq!(
            cli_cognition(),
            CognitionOverride::Set(Cognition::Meticulous)
        );
        // `off` forces the off state; `auto` returns to following the persona.
        cognition_command("off");
        assert_eq!(cli_cognition(), CognitionOverride::Off);
        cognition_command("auto");
        assert_eq!(cli_cognition(), CognitionOverride::Unset);
        // An unknown level explains itself rather than silently doing nothing.
        let err = cognition_command("banana");
        assert!(err.contains("unknown cognition"), "{err}");

        set_cli_cognition(restore);
    }

    /// Invariant 3: `/flock shepherd on|off` writes the session override the
    /// `/settings shepherd` field wrote; bare, it prints the state and the
    /// hint; help lists it; the field row is gone and the seat rows stay.
    #[test]
    fn shepherding_sets_the_session_override_and_replaces_the_settings_field() {
        use newt_core::config::{ShepherdSetting, SHEPHERDING_HINT, SHEPHERD_ENV};
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        super::shepherding_command("/flock shepherd on");
        assert_eq!(std::env::var(SHEPHERD_ENV).as_deref(), Ok("on"));
        assert_eq!(settings_form::shepherding(), ShepherdSetting::On);
        let bare = super::shepherding_command("/flock shepherd");
        assert!(bare.starts_with("shepherding is on"), "{bare}");
        assert!(bare.contains(SHEPHERDING_HINT), "{bare}");
        super::shepherding_command("/flock shepherd OFF");
        assert_eq!(std::env::var(SHEPHERD_ENV).as_deref(), Ok("off"));
        assert_eq!(settings_form::shepherding(), ShepherdSetting::Off);
        assert!(super::shepherding_command("/flock shepherd ask").starts_with("usage:"));
        assert_eq!(std::env::var(SHEPHERD_ENV).as_deref(), Ok("off"));

        assert!(crate::help_lines()
            .iter()
            .any(|line| line.contains("/flock shepherd")));
        let fields: Vec<&str> = Field::ALL.iter().map(|f| f.name()).collect();
        assert!(!fields.contains(&"shepherd"), "{fields:?}");
        assert!(fields.contains(&"shepherd-coder") && fields.contains(&"shepherd-reviewer"));
    }

    /// #3370 review: `/flock shepherd on off` enabled shepherding, because the
    /// dispatcher passed only the first argument. Anything but zero or one
    /// argument, `on` or `off`, is refused and changes nothing.
    #[test]
    fn shepherding_refuses_anything_but_one_on_or_off() {
        use newt_core::config::SHEPHERD_ENV;
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        for line in [
            "/flock shepherd on off",
            "/flock shepherd ask",
            "/flock shepherd maybe",
        ] {
            newt_core::process_env::remove_var(SHEPHERD_ENV);
            assert!(super::shepherding_command(line).starts_with("usage:"));
            assert!(std::env::var(SHEPHERD_ENV).is_err(), "{line}");
            assert!(matches!(super::parse_shepherding(line), Some(Err(_))));
        }
        assert_eq!(
            super::parse_shepherding(" /flock shepherd ON "),
            Some(Ok(Some(newt_core::config::ShepherdSetting::On)))
        );
        assert_eq!(super::parse_shepherding("/flock shepherd"), Some(Ok(None)));
        assert_eq!(super::parse_shepherding("/flock shepherdon"), None);
        // The old word and the other `/flock` verbs are not this command.
        assert_eq!(super::parse_shepherding("/shepherding on"), None);
        assert_eq!(super::parse_shepherding("/flock new"), None);
        assert_eq!(super::parse_shepherding("flock shepherd on"), None);
    }

    /// Invariant 5: `/psyche` shows the shepherding state on one row.
    #[test]
    fn psyche_shows_the_shepherding_state() {
        let _guard = newt_core::test_guard::GlobalSettingsGuard::acquire();
        for state in ["on", "off"] {
            newt_core::process_env::set_var(newt_core::config::SHEPHERD_ENV, state);
            let out = super::psyche_command("");
            let rows: Vec<&str> = out
                .lines()
                .filter(|line| line.trim_start().starts_with("shepherding"))
                .collect();
            assert_eq!(rows, [format!("  shepherding {state}")], "{out}");
        }
    }

    #[test]
    fn psyche_panel_shows_all_the_dials_and_how_to_change_them() {
        let out = super::psyche_command("");
        for k in ["cognition", "tenacity", "initiative", "crew", "obsessive"] {
            assert!(out.contains(k), "psyche panel missing '{k}': {out}");
        }
        assert!(
            out.contains("/psyche cognition")
                && out.contains("/psyche tenacity")
                && out.contains("/psyche initiative"),
            "status view points at the /psyche subcommand setters: {out}"
        );
        assert!(
            !out.contains("/psyche edit"),
            "bare /psyche IS the panel now — the footer must not advertise \
             the old edit subcommand: {out}"
        );
    }

    #[test]
    fn psyche_obsessive_engages_the_max_live_dials_and_notes_crew() {
        use newt_core::cognition::{cli_cognition, set_cli_cognition, CognitionOverride};
        use newt_core::initiative::{cli_initiative, set_cli_initiative, Initiative};
        use newt_core::role_profile::Cognition;
        use newt_core::tenacity::{effective_tenacity, set_cli_tenacity, Tenacity};
        let _g = newt_core::test_guard::GlobalSettingsGuard::acquire();
        // Reset to a non-obsessive baseline so the assertions are meaningful.
        set_cli_cognition(CognitionOverride::Unset);
        set_cli_tenacity(Tenacity::Normal);
        set_cli_initiative(Initiative::Patient);

        let out = super::psyche_command("obsessive");
        // The two dials it owns are actually set.
        assert_eq!(
            cli_cognition(),
            CognitionOverride::Set(Cognition::Meticulous)
        );
        assert_eq!(effective_tenacity(), Tenacity::Relentless);
        // Slice 1b: initiative is left exactly where it was, and the message
        // says so rather than implying the posture still forces edits.
        assert_eq!(cli_initiative(), Some(Initiative::Patient));
        assert!(out.contains("initiative stays patient"), "{out}");
        // The message is honest about crew being a launch gate.
        assert!(out.to_lowercase().contains("crew"), "{out}");
        assert!(out.contains("--obsessive"), "{out}");
        assert!(out.contains("round"), "{out}");
        assert!(out.contains("/rounds"), "{out}");
    }

    #[test]
    fn tenacity_status_and_list_and_error_are_informative() {
        use newt_core::tenacity::{set_cli_tenacity, Tenacity};
        // Hold the global-settings lock and pin a known level: sibling tests
        // mutate the process-global tenacity override, and `list` marks whichever
        // level is *active*. Without the guard this read raced the mutators and
        // the "← active" marker intermittently vanished once the hosted runners
        // upped test parallelism (the CPU-capped self-hosted pods never hit it).
        let _g = newt_core::test_guard::GlobalSettingsGuard::acquire();
        set_cli_tenacity(Tenacity::Normal);
        // Status names the active level and the usage hint (no mutation).
        let status = tenacity_command("");
        assert!(status.starts_with("tenacity: "), "{status}");
        assert!(
            status.contains("/psyche tenacity <auto|normal|relentless>"),
            "{status}"
        );
        // List enumerates every level, marking the active one.
        let list = tenacity_command("list");
        for label in ["normal", "relentless"] {
            assert!(list.contains(label), "list missing {label}: {list}");
        }
        assert!(
            list.contains("← active"),
            "list marks the active level: {list}"
        );
        // An unknown level explains itself rather than silently doing nothing.
        let err = tenacity_command("banana");
        assert!(err.contains("unknown tenacity"), "{err}");
        // A pre-split level names the initiative that replaced it.
        let err = tenacity_command("insistent");
        assert!(err.contains("--initiative decisive"), "{err}");
    }

    #[test]
    fn initiative_status_and_list_and_error_are_informative() {
        use newt_core::initiative::{set_cli_initiative, Initiative};
        let _g = newt_core::test_guard::GlobalSettingsGuard::acquire();
        newt_core::initiative::set_initiative_config(Default::default());
        set_cli_initiative(Initiative::Measured);
        let status = super::initiative_command("");
        assert!(status.starts_with("initiative: measured"), "{status}");
        assert!(
            status.contains("/psyche initiative <auto|patient|measured|decisive|eager>"),
            "{status}"
        );
        let list = super::initiative_command("list");
        for label in ["patient", "measured", "decisive", "eager", "auto"] {
            assert!(list.contains(label), "list missing {label}: {list}");
        }
        assert!(list.contains("after 12 read-only"), "rounds shown: {list}");
        assert!(list.contains("← active"), "{list}");
        let err = super::initiative_command("banana");
        assert!(err.contains("unknown initiative"), "{err}");
    }

    #[test]
    fn explicit_relentless_status_views_explain_the_round_budget() {
        use newt_core::tenacity::{set_cli_tenacity, Tenacity};

        let _g = newt_core::test_guard::GlobalSettingsGuard::acquire();
        set_cli_tenacity(Tenacity::Relentless);

        for out in [
            tenacity_command("status"),
            tenacity_command("list"),
            super::psyche_command("status"),
        ] {
            assert!(out.contains("effectively unlimited"), "{out}");
            assert!(out.contains("/rounds"), "{out}");
        }
    }

    #[test]
    fn psyche_subcommands_route_to_the_dial_setters() {
        // #1665: /psyche cognition|tenacity <level> are the text setters — the
        // same functions the retired top-levels used, reached through /psyche.
        use newt_core::cognition::{cli_cognition, set_cli_cognition, CognitionOverride};
        use newt_core::initiative::{effective_initiative, Initiative};
        use newt_core::role_profile::Cognition;
        use newt_core::tenacity::{effective_tenacity, set_cli_tenacity, Tenacity};
        let _g = newt_core::test_guard::GlobalSettingsGuard::acquire();
        set_cli_cognition(CognitionOverride::Unset);
        set_cli_tenacity(Tenacity::Normal);

        let msg = super::psyche_command("cognition thoughtful");
        assert!(msg.contains("thoughtful"), "{msg}");
        assert_eq!(
            cli_cognition(),
            CognitionOverride::Set(Cognition::Thoughtful)
        );
        let msg = super::psyche_command("tenacity relentless");
        assert!(msg.contains("relentless"), "{msg}");
        assert_eq!(effective_tenacity(), Tenacity::Relentless);
        let msg = super::psyche_command("initiative eager");
        assert!(msg.contains("eager"), "{msg}");
        assert_eq!(effective_initiative(), Initiative::Eager);
        // Bare subcommand = that dial's status view, no mutation.
        let status = super::psyche_command("cognition");
        assert!(status.starts_with("cognition:"), "{status}");
        // `status`/`show`/empty render the posture view; `edit` explains the
        // TTY requirement (only reached where chat.rs did not open the panel).
        for rest in ["", "status", "show"] {
            let out = super::psyche_command(rest);
            assert!(out.contains("psyche — how hard"), "{rest:?}: {out}");
        }
        let edit = super::psyche_command("edit");
        assert!(edit.contains("dial panel"), "{edit}");
        assert!(
            !edit.contains("needs an interactive rich terminal"),
            "review v2: the arm must not assert the terminal is incapable \
             (it also fires for malformed aliases ON a rich TTY): {edit}"
        );
        // Extra arguments are a usage error, not a lecture about terminals.
        let extra = super::psyche_command("edit extra");
        assert!(extra.contains("takes no arguments"), "{extra}");
        // An unknown subcommand explains itself.
        let err = super::psyche_command("banana");
        assert!(err.contains("unknown /psyche subcommand"), "{err}");
    }

    /// #1668: the dial setters mark a posture ACTION on exactly the axis they
    /// set — and the read-only / refused forms mark nothing, which is what
    /// keeps merely LOOKING at the dials out of a conversation's pin. Driven
    /// through the real `/psyche` seam, not a hand-copy of the mark calls.
    #[test]
    fn psyche_setters_mark_exactly_the_axis_they_change() {
        use newt_core::cognition::CognitionOverride;
        use newt_core::initiative::Initiative;
        use newt_core::role_profile::Cognition;
        use newt_core::runtime::drain_preference_actions;
        use newt_core::tenacity::Tenacity;
        let _g = newt_core::test_guard::GlobalSettingsGuard::acquire();
        let _ = drain_preference_actions();

        // Status / list / unknown / error forms: read-only, so no action.
        for rest in [
            "",
            "status",
            "cognition",
            "cognition list",
            "cognition transcending",
            "tenacity",
            "tenacity list",
            "tenacity nonsense",
            "initiative",
            "initiative list",
            "initiative relaxed",
            "banana",
            "edit",
        ] {
            let _ = super::psyche_command(rest);
            assert!(
                drain_preference_actions().is_empty(),
                "`/psyche {rest}` must not pin anything"
            );
        }

        // A level sets exactly its own axis.
        let _ = super::psyche_command("cognition thoughtful");
        let a = drain_preference_actions();
        assert_eq!(
            a.cognition,
            Some(CognitionOverride::Set(Cognition::Thoughtful))
        );
        assert_eq!((a.tenacity, a.backend, a.model), (None, None, None));

        let _ = super::psyche_command("tenacity relentless");
        let a = drain_preference_actions();
        assert_eq!(a.tenacity, Some(Some(Tenacity::Relentless)));
        assert_eq!(a.cognition, None);

        let _ = super::psyche_command("initiative decisive");
        let a = drain_preference_actions();
        assert_eq!(a.initiative, Some(Some(Initiative::Decisive)));
        assert_eq!((a.cognition, a.tenacity), (None, None));

        // `off` and `auto` are actions too — `auto` UNPINS the axis.
        let _ = super::psyche_command("cognition off");
        assert_eq!(
            drain_preference_actions().cognition,
            Some(CognitionOverride::Off)
        );
        let _ = super::psyche_command("cognition auto");
        assert_eq!(
            drain_preference_actions().cognition,
            Some(CognitionOverride::Unset)
        );
        let _ = super::psyche_command("tenacity auto");
        assert_eq!(drain_preference_actions().tenacity, Some(None));

        let _ = super::psyche_command("initiative auto");
        assert_eq!(drain_preference_actions().initiative, Some(None));

        // `obsessive` sets its two dials, so it pins both — and never
        // initiative, which it leaves alone.
        let _ = super::psyche_command("obsessive");
        let a = drain_preference_actions();
        assert!(a.cognition.is_some() && a.tenacity.is_some(), "{a:?}");
        assert_eq!(a.initiative, None, "obsessive does not pin initiative");
        assert_eq!((a.backend, a.model), (None, None), "crew/backend untouched");
    }

    #[test]
    fn the_redirect_line_names_both_the_panel_and_the_text_setter() {
        // #1665 review: the redirect wording was previously unasserted anywhere.
        // #1981 moved the SETTER half to `/settings <dial> <level>` — the panel
        // is still `/psyche`, because a chooser performs and a setter sets. Both
        // affordances must still be named, which is what this asserts.
        for cmd in ["tenacity", "cognition"] {
            let line = super::retired_dial_redirect(cmd);
            assert!(line.contains("folded into /psyche"), "{line}");
            assert!(line.contains("/psyche opens the dial panel"), "{line}");
            assert!(line.contains(&format!("/settings {cmd} <level>")), "{line}");
            assert!(line.contains("(nothing changed)"), "{line}");
        }
    }

    #[test]
    fn retired_top_level_dials_redirect_without_mutating() {
        // #1665: `/tenacity relentless` and `/cognition meticulous` must NOT
        // half-work through the deprecation shim — redirect only, zero writes.
        use newt_core::cognition::{cli_cognition, set_cli_cognition, CognitionOverride};
        use newt_core::tenacity::{cli_tenacity, set_cli_tenacity, Tenacity};
        let _g = newt_core::test_guard::GlobalSettingsGuard::acquire();
        set_cli_cognition(CognitionOverride::Unset);
        set_cli_tenacity(Tenacity::Normal);

        super::dispatch(
            "tenacity",
            "relentless",
            "/tenacity relentless",
            ".",
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            cli_tenacity(),
            Some(Tenacity::Normal),
            "retired /tenacity must not mutate the override"
        );
        super::dispatch(
            "cognition",
            "meticulous",
            "/cognition meticulous",
            ".",
            false,
            false,
        )
        .unwrap();
        assert_eq!(
            cli_cognition(),
            CognitionOverride::Unset,
            "retired /cognition must not mutate the override"
        );
    }

    #[test]
    fn tenacity_command_sets_the_level_live() {
        use newt_core::tenacity::{effective_tenacity, set_cli_tenacity, Tenacity};
        let _g = newt_core::test_guard::GlobalSettingsGuard::acquire();
        let restore = effective_tenacity();
        let msg = tenacity_command("relentless");
        assert!(msg.contains("relentless"), "{msg}");
        assert!(msg.contains("effectively unlimited"), "{msg}");
        assert!(msg.contains("/rounds"), "{msg}");
        assert_eq!(effective_tenacity(), Tenacity::Relentless);
        // review-2 #2: `/tenacity auto` releases the override (was un-undoable).
        let msg = tenacity_command("auto");
        assert!(msg.contains("cleared"), "{msg}");
        assert_eq!(
            newt_core::tenacity::cli_tenacity(),
            None,
            "/tenacity auto clears the session override"
        );
        // `inherit` / `reset` are aliases for the same clear.
        set_cli_tenacity(Tenacity::Relentless);
        tenacity_command("reset");
        assert_eq!(newt_core::tenacity::cli_tenacity(), None);
        // Restore so the process-global doesn't leak into sibling tests.
        set_cli_tenacity(restore);
    }
}
