//! Walk Brush's control-flow nodes for both direct queries and reports.
//! Each loop must contain an approved Git data source. The richer report
//! operations require a verified worktree capture on a local glob.
use super::{
    direct, directory_test, directory_word, heading, inventory, literal, probe_directory, query,
    script_review, trims_directory, variable, words, DirectoryUse, Item,
};
use brush_parser::ast::{
    Command, CompoundCommand as Block, CompoundList, Pipeline, SeparatorOperator, SimpleCommand,
};
use brush_parser::word::{self, WordPiece};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Direct,
    Captured,
}

pub(super) fn recognizes(body: &CompoundList, dir: &str, local_patterns_only: bool) -> bool {
    let check = |mode| {
        let mut review = Review {
            dir,
            mode,
            saw_query: false,
        };
        review.statements(body, 0, None) && review.saw_query
    };
    check(Mode::Direct) || (local_patterns_only && check(Mode::Captured))
}

struct Review<'a> {
    dir: &'a str,
    mode: Mode,
    saw_query: bool,
}

impl Review<'_> {
    fn statements(&mut self, list: &CompoundList, depth: usize, counter: Option<&str>) -> bool {
        depth < 12
            && list.0.iter().enumerate().all(|(index, item)| {
                if self.mode == Mode::Direct
                    && depth == 0
                    && index == 0
                    && trims_directory(item, self.dir)
                {
                    return true;
                }
                if let Some(Command::Compound(Block::WhileClause(w), None)) = direct(item) {
                    // Shell arithmetic can evaluate variable contents. Only
                    // increment a counter set to zero just before this loop.
                    let reset = index
                        .checked_sub(1)
                        .and_then(|i| direct(&list.0[i]))
                        .and_then(zero_counter);
                    return self.mode == Mode::Captured
                        && counter.is_none()
                        && reads_fields(&w.0, reset)
                        && self.statements(&w.1.list, depth + 1, reset);
                }
                matches!(item.1, SeparatorOperator::Sequence)
                    && item
                        .0
                        .iter()
                        .all(|(_, pipe)| self.pipeline(pipe, depth + 1, counter))
            })
    }

    // A direct pipeline must start with a checked query. Each later stage
    // consumes stdin only. Check every branch even if it can short-circuit.
    fn pipeline(&mut self, pipe: &Pipeline, depth: usize, counter: Option<&str>) -> bool {
        if pipe.bang || pipe.timed.is_some() {
            return false;
        }
        let Some((first, rest)) = pipe.seq.split_first() else {
            return false;
        };
        if words(first).is_some_and(|args| query(&args, self.dir)) {
            self.saw_query |= self.mode == Mode::Direct;
            return rest
                .iter()
                .all(|cmd| words(cmd).is_some_and(|args| stream_filter(&args)));
        }
        (rest.is_empty() || self.mode == Mode::Captured)
            && pipe.seq.iter().all(|cmd| self.command(cmd, depth, counter))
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
            Command::Simple(s) if self.mode == Mode::Captured && s.prefix.is_some() => {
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
                _ if directory_test(&args, self.dir) => true,
                _ if self.mode == Mode::Direct => {
                    probe_directory(&args)
                        .is_some_and(|dir| directory_word(dir, self.dir, DirectoryUse::Path))
                        || heading(&args, self.dir)
                }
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
                    if inventory(args) && directory_word(path, self.dir, DirectoryUse::Path) {
                        self.saw_query = true;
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

pub(super) fn format_word(word: &str) -> bool {
    literal(word).is_some_and(|s| {
        !s.starts_with('-') && !s.replace("%%", "").replace("%s", "").contains('%')
    })
}

// All filter inputs are stdin. Keep external programs and file operands
// out of the formatting stages, including awk's command and file operators.
fn stream_filter(args: &[&str]) -> bool {
    match args {
        ["grep", pattern] | ["grep", "-c" | "-E" | "-F", pattern] => {
            literal(pattern).is_some_and(|s| !s.starts_with('-'))
        }
        ["wc", "-l"] | ["tr", "-d", "' '"] | ["tr", "'\t'" | "'\\t'", "'/'"] => true,
        // A bounded preview of the first N lines, optionally indented.
        ["sed", "-n", range] => literal(range).is_some_and(|range| {
            let Some(end) = range.strip_prefix("1,").and_then(|s| s.strip_suffix('p')) else {
                return false;
            };
            let number = end.strip_suffix("s/^/    /").unwrap_or(end);
            number.bytes().all(|b| b.is_ascii_digit()) && number.parse::<u16>().is_ok_and(|n| n > 0)
        }),
        _ => false,
    }
}

fn filter(args: &[&str]) -> bool {
    match args {
        ["awk", body] => body
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .is_some_and(|s| {
                !s.starts_with('-')
                    && !s.contains(['\'', '|', '<', '>', '@'])
                    && !s.contains("system")
                    && !s.contains("getline")
            }),
        _ => stream_filter(args),
    }
}
