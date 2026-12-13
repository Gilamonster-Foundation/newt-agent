//! Worktree reports collect Git output into variables, then feed it to
//! filters and a read loop. Inspect every branch, including substitutions.
//! The worker separately enforces no file writes and no network access.
use super::{direct, inventory, literal, script_review, variable, words, Item};
use brush_parser::ast::{
    Command, CompoundCommand as Block, CompoundList, Program, SeparatorOperator, SimpleCommand,
};
use brush_parser::word::{self, WordPiece};

pub(super) fn recognizes(program: &Program) -> bool {
    let mut seen = false;
    for item in program.complete_commands.iter().flat_map(|list| &list.0) {
        match direct(item) {
            Some(Command::Compound(Block::ForClause(outer), None)) => {
                let name = &outer.variable_name;
                if !variable(name)
                    || !outer.values.as_ref().is_some_and(|values| {
                        !values.is_empty()
                            && values.iter().all(|v| {
                                matches!(
                                    v.value.as_str(),
                                    "." | "./*" | "./.??*" | "*/" | "./*/" | "*"
                                )
                            })
                    })
                {
                    return false;
                }
                let mut report = Report {
                    dir: name,
                    captured: false,
                };
                if !report.statements(&outer.body.list, 0, None) || !report.captured {
                    return false;
                }
                seen = true;
            }
            Some(command)
                if seen
                    && words(command).is_some_and(
                        |args| matches!(args.as_slice(), ["printf", text] if format_word(text)),
                    ) => {}
            _ => return false,
        }
    }
    seen
}

struct Report<'a> {
    dir: &'a str,
    captured: bool,
}

impl Report<'_> {
    fn statements(&mut self, list: &CompoundList, depth: usize, counter: Option<&str>) -> bool {
        depth < 12
            && list.0.iter().enumerate().all(|(index, item)| {
                if let Some(Command::Compound(Block::WhileClause(w), None)) = direct(item) {
                    // Shell arithmetic can evaluate variable contents. Only
                    // increment a counter set to zero just before this loop.
                    let reset = index
                        .checked_sub(1)
                        .and_then(|i| direct(&list.0[i]))
                        .and_then(zero_counter);
                    return counter.is_none()
                        && reads_fields(&w.0, reset)
                        && self.statements(&w.1.list, depth + 1, reset);
                }
                matches!(item.1, SeparatorOperator::Sequence)
                    && item.0.iter().all(|(_, pipe)| {
                        !pipe.bang
                            && pipe.timed.is_none()
                            && pipe
                                .seq
                                .iter()
                                .all(|cmd| self.command(cmd, depth + 1, counter))
                    })
            })
    }

    fn command(&mut self, cmd: &Command, depth: usize, counter: Option<&str>) -> bool {
        match cmd {
            Command::Compound(Block::BraceGroup(group), None) => {
                self.statements(&group.list, depth, counter)
            }
            Command::Compound(Block::IfClause(i), None) => {
                self.statements(&i.condition, depth, counter)
                    && self.statements(&i.then, depth, counter)
                    && i.elses.iter().flatten().all(|e| {
                        e.condition
                            .as_ref()
                            .is_none_or(|condition| self.statements(condition, depth, counter))
                            && self.statements(&e.body, depth, counter)
                    })
            }
            Command::Simple(s) if s.prefix.is_some() => {
                let Some((name, value)) = assignment(s) else {
                    return false;
                };
                s.word_or_name.is_none()
                    && s.suffix.is_none()
                    && variable(name)
                    && if Some(name) == counter {
                        value == format!("$(({name}+1))")
                    } else {
                        data(value) || self.substitution(value)
                    }
            }
            _ => words(cmd).is_some_and(|args| match args.as_slice() {
                ["continue"] => true,
                ["[", "-d" | "-e" | "-f", path, "]"] => *path == format!("\"${}/.git\"", self.dir),
                ["[", "-z" | "-n", value, "]"] => reference(value),
                ["[", left, "-gt" | "-eq" | "!=" | "=", right, "]"] => {
                    reference(left) && literal(right).is_some()
                }
                ["printf", format, rest @ ..] => {
                    format_word(format) && rest.iter().all(|v| data(v) || self.substitution(v))
                }
                _ => filter(&args),
            }),
        }
    }

    // Only a single quoted pipeline, with no extra expansions, assignments,
    // background jobs, or command lists inside the substitution.
    fn substitution(&mut self, value: &str) -> bool {
        let Ok(parts) = word::parse(value, &brush_parser::ParserOptions::default()) else {
            return false;
        };
        let [quoted] = parts.as_slice() else {
            return false;
        };
        let WordPiece::DoubleQuotedSequence(parts) = &quoted.piece else {
            return false;
        };
        let [part] = parts.as_slice() else {
            return false;
        };
        let WordPiece::CommandSubstitution(body) = &part.piece else {
            return false;
        };
        let Some(program) = script_review::program(body) else {
            return false;
        };
        let [list] = program.complete_commands.as_slice() else {
            return false;
        };
        let [item] = list.0.as_slice() else {
            return false;
        };
        let pipe = &item.0.first;
        if !matches!(item.1, SeparatorOperator::Sequence)
            || !item.0.additional.is_empty()
            || pipe.bang
            || pipe.timed.is_some()
        {
            return false;
        }
        pipe.seq.iter().enumerate().all(|(i, cmd)| {
            let Some(args) = words(cmd) else { return false };
            if i > 0 {
                return filter(&args);
            }
            match args.as_slice() {
                ["printf", format, rest @ ..] => {
                    format_word(format) && rest.iter().all(|v| data(v))
                }
                ["git", "-C", path, args @ ..] if reference(path) => {
                    if inventory(args) && *path == format!("\"${}\"", self.dir) {
                        self.captured = true;
                        return true;
                    }
                    report_query(args)
                }
                _ => false,
            }
        })
    }
}

fn assignment(command: &SimpleCommand) -> Option<(&str, &str)> {
    let [Item::AssignmentWord(_, word)] = command.prefix.as_ref()?.0.as_slice() else {
        return None;
    };
    word.value.split_once('=')
}

fn zero_counter(command: &Command) -> Option<&str> {
    let Command::Simple(command) = command else {
        return None;
    };
    let (name, "0") = assignment(command)? else {
        return None;
    };
    (command.word_or_name.is_none() && command.suffix.is_none()).then_some(name)
}

fn reads_fields(condition: &CompoundList, counter: Option<&str>) -> bool {
    let [item] = condition.0.as_slice() else {
        return false;
    };
    let Some(Command::Simple(read)) = direct(item) else {
        return false;
    };
    let Some(args) = &read.suffix else {
        return false;
    };
    matches!(assignment(read), Some(("IFS", "" | r#""$(printf '\t')""#)))
        && read
            .word_or_name
            .as_ref()
            .is_some_and(|name| name.value == "read")
        && matches!(args.0.as_slice(), [Item::Word(flag), Item::Word(_), ..] if flag.value == "-r")
        && args.0.iter().skip(1).all(|item| {
            matches!(item,
            Item::Word(w) if variable(&w.value) && Some(w.value.as_str()) != counter)
        })
}

fn report_query(args: &[&str]) -> bool {
    match args {
        ["log", "-1", "--format='%h %cs %s'" | "--oneline"]
        | ["rev-parse", "--abbrev-ref", "--symbolic-full-name", "'@{upstream}'"] => true,
        ["status", "--porcelain" | "--porcelain=v1" | "--short", rest @ ..] => matches!(
            rest,
            [] | ["--untracked-files=normal" | "--untracked-files=no" | "--untracked-files=all"]
        ),
        ["rev-list", "--left-right", "--count", range] => range
            .strip_prefix("\"$")
            .and_then(|s| s.strip_suffix("...HEAD\""))
            .is_some_and(variable),
        _ => false,
    }
}

fn reference(word: &str) -> bool {
    word.strip_prefix("\"$")
        .and_then(|s| s.strip_suffix('"'))
        .is_some_and(|name| {
            variable(name)
                || name
                    .strip_prefix('{')
                    .and_then(|s| s.strip_suffix('}'))
                    .is_some_and(|inner| {
                        variable(
                            inner
                                .strip_suffix("#./")
                                .or_else(|| inner.strip_suffix("%/"))
                                .unwrap_or(inner),
                        )
                    })
        })
}

fn data(word: &str) -> bool {
    reference(word) || literal(word).is_some()
}

fn format_word(word: &str) -> bool {
    literal(word).is_some_and(|s| {
        !s.starts_with('-') && !s.replace("%%", "").replace("%s", "").contains('%')
    })
}

// All filter inputs are stdin. Keep external programs and file operands
// out of the formatting stages, including awk's command and file operators.
fn filter(args: &[&str]) -> bool {
    match args {
        ["grep", "-c", pattern] => literal(pattern).is_some_and(|s| !s.starts_with('-')),
        ["wc", "-l"] | ["tr", "-d", "' '"] | ["tr", "'\t'" | "'\\t'", "'/'"] => true,
        // A bounded preview of the first N lines, optionally indented.
        ["sed", "-n", range] => literal(range).is_some_and(|range| {
            let Some(end) = range.strip_prefix("1,").and_then(|s| s.strip_suffix('p')) else {
                return false;
            };
            let number = end.strip_suffix("s/^/    /").unwrap_or(end);
            number.bytes().all(|b| b.is_ascii_digit()) && number.parse::<u16>().is_ok_and(|n| n > 0)
        }),
        ["awk", body] => body
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .is_some_and(|s| {
                !s.starts_with('-')
                    && !s.contains(['\'', '|', '<', '>', '@'])
                    && !s.contains("system")
                    && !s.contains("getline")
            }),
        _ => false,
    }
}
