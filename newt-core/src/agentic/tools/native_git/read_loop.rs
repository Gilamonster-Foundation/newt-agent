//! Inspect complete Git inventories without expanding globs or running the script.
mod report;
use super::super::{script_review, shell, worktree::read_only_git};
use super::{literal, PermissionGate};
use brush_parser::ast::{
    Command, CommandPrefixOrSuffixItem as Item, CompoundCommand, CompoundListItem,
    ForClauseCommand, IoFileRedirectKind, IoFileRedirectTarget, IoRedirect, Pipeline,
    SeparatorOperator,
};

pub(in crate::agentic::tools) fn confirm(
    source: &str,
    cwd: &str,
    gate: &mut Option<&mut dyn PermissionGate>,
) -> Result<(), String> {
    if shell::shell_engine() == crate::ShellEngine::SafeSubset {
        return Err("refused: the safe-subset shell cannot run a loop. Run the Git command separately in each directory.".into());
    }
    if gate
        .as_deref_mut()
        .is_some_and(|g| g.confirm_git_read_loop(source, cwd))
    {
        Ok(())
    } else {
        Err(
            "refused: the Git inventory loop needs explicit operator approval. No command ran."
                .into(),
        )
    }
}

#[cfg(test)]
pub(super) fn recognizes(source: &str) -> bool {
    recognizes_in(source, "/workspace")
}

pub(in crate::agentic::tools) fn recognizes_in(source: &str, cwd: &str) -> bool {
    if !source.trim_start().starts_with("for") || !source.contains("git") {
        return false;
    }
    let Some(program) = script_review::program(source) else {
        return false;
    };
    let mut seen = false;
    for item in program.complete_commands.iter().flat_map(|list| &list.0) {
        match direct(item) {
            Some(Command::Compound(CompoundCommand::ForClause(outer), None))
                if reviewable(outer, cwd) =>
            {
                seen = true;
            }
            Some(command)
                if seen && words(command).is_some_and(
                    |args| matches!(args.as_slice(), ["printf", text] if report::format_word(text)),
                ) => {}
            _ => return false,
        }
    }
    seen
}

fn reviewable(for_loop: &ForClauseCommand, cwd: &str) -> bool {
    let Some(values) = &for_loop.values else {
        return false;
    };
    let var = &for_loop.variable_name;
    // Do not assign special shell variables such as PATH or IFS.
    if !variable(var) || values.is_empty() {
        return false;
    }
    let mut local_patterns_only = true;
    for word in values {
        if !matches!(
            word.value.as_str(),
            "." | "*/" | "./*/" | "*" | "./*" | "./.??*" | "./.[!.]*" | ".[!.]*"
        ) && !children_of_cwd(&word.value, cwd)
        {
            if literal(&word.value).is_none_or(|s| s.is_empty()) {
                return false;
            }
            local_patterns_only = false;
        }
    }
    report::recognizes(&for_loop.body.list, var, local_patterns_only)
}

// The absolute spelling of */ must have a literal directory prefix.
// Compare paths without expanding globs, following links or reading the disk.
fn children_of_cwd(pattern: &str, cwd: &str) -> bool {
    use std::path::Path;
    pattern
        .strip_suffix("*/")
        .and_then(literal)
        .is_some_and(|prefix| {
            prefix.ends_with('/')
                && Path::new(&prefix).is_absolute()
                && Path::new(&prefix) == Path::new(cwd)
        })
}

fn query(words: &[&str], var: &str) -> bool {
    matches!(words, ["git", "-C", dir, args @ ..]
        if directory_word(dir, var, DirectoryUse::Path) && (read_only_git(args) || inventory(args)))
}

fn variable(name: &str) -> bool {
    name.starts_with(|ch: char| ch.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn inventory(args: &[&str]) -> bool {
    matches!(
        args,
        ["worktree", "list", "--porcelain"]
            | ["worktree", "prune", "--dry-run"]
            | ["worktree", "prune", "--dry-run", "--verbose"]
            | ["worktree", "prune", "--verbose", "--dry-run"]
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirectoryUse {
    Path,
    GitEntry,
    Heading,
}

// Brush keeps the quoted parameter separate from literal text. A .git
// suffix can sit on either side of the closing quote. Only the loop
// variable may expand. Headings may also display its basename.
fn directory_word(source: &str, dir: &str, usage: DirectoryUse) -> bool {
    use brush_parser::word::{self, Parameter::Named, ParameterExpr as Expr, WordPiece as Piece};
    let Ok(parts) = word::parse(source, &brush_parser::ParserOptions::default()) else {
        return false;
    };
    let [quoted, outside @ ..] = parts.as_slice() else {
        return false;
    };
    let Piece::DoubleQuotedSequence(inside) = &quoted.piece else {
        return false;
    };
    let is_dir = |piece: &Piece| match piece {
        Piece::ParameterExpansion(Expr::Parameter {
            parameter: Named(name),
            indirect: false,
        }) => name == dir,
        Piece::ParameterExpansion(Expr::RemoveSmallestSuffixPattern {
            parameter: Named(name),
            indirect: false,
            pattern: Some(pattern),
        }) => name == dir && pattern == "/",
        Piece::ParameterExpansion(Expr::RemoveSmallestPrefixPattern {
            parameter: Named(name),
            indirect: false,
            pattern: Some(pattern),
        }) => usage == DirectoryUse::Heading && name == dir && pattern == "./",
        _ => false,
    };
    if usage == DirectoryUse::Heading {
        return outside.is_empty()
            && inside.iter().all(|p| match &p.piece {
                Piece::Text(_) => true,
                Piece::CommandSubstitution(body) => directory_basename(body, dir),
                piece => is_dir(piece),
            });
    }
    let [first, suffix @ ..] = inside.as_slice() else {
        return false;
    };
    is_dir(&first.piece)
        && match (usage, suffix, outside) {
            (DirectoryUse::Path, [], []) => true,
            (DirectoryUse::GitEntry, [entry], []) | (DirectoryUse::GitEntry, [], [entry]) => {
                matches!(&entry.piece, Piece::Text(s) if s == ".git" || s == "/.git")
            }
            _ => false,
        }
}

// Reuse the script inspector's single-command check. A basename used for
// display cannot feed Git, take another operand, or launch a second command.
fn directory_basename(body: &str, dir: &str) -> bool {
    let Some(program) = script_review::program(body) else {
        return false;
    };
    script_review::single_command(&program)
        .and_then(words)
        .is_some_and(|args| {
            matches!(args.as_slice(), ["basename", path] | ["basename", "--", path]
            if directory_word(path, dir, DirectoryUse::Path))
        })
}

// A single assignment may strip the slash supplied by */. Do not admit a
// command with an assignment prefix, or assignments to other shell variables.
fn trims_directory(item: &CompoundListItem, var: &str) -> bool {
    let Some(Command::Simple(command)) = direct(item) else {
        return false;
    };
    let Some(prefix) = &command.prefix else {
        return false;
    };
    let trim = format!("${{{var}%/}}");
    command.word_or_name.is_none()
        && command.suffix.is_none()
        && matches!(prefix.0.as_slice(), [Item::AssignmentWord(_, word)]
            if word.value == format!("{var}={trim}") || word.value == format!("{var}=\"{trim}\""))
}

fn direct(item: &CompoundListItem) -> Option<&Command> {
    let CompoundListItem(list, SeparatorOperator::Sequence) = item else {
        return None;
    };
    if !list.additional.is_empty() {
        return None;
    }
    single(&list.first)
}

fn single(pipe: &Pipeline) -> Option<&Command> {
    let [command] = pipe.seq.as_slice() else {
        return None;
    };
    (!pipe.bang && pipe.timed.is_none()).then_some(command)
}

fn probe_directory<'a>(args: &[&'a str]) -> Option<&'a str> {
    match args {
        ["git", "-C", dir, "rev-parse", "--is-inside-work-tree"] => Some(dir),
        _ => None,
    }
}

fn words(command: &Command) -> Option<Vec<&str>> {
    let Command::Simple(simple) = command else {
        return None;
    };
    if simple.prefix.is_some() {
        return None;
    }
    let mut args = vec![simple.word_or_name.as_ref()?.value.as_str()];
    let mut items = simple.suffix.as_ref().map_or(&[][..], |s| s.0.as_slice());
    while let [Item::Word(word), rest @ ..] = items {
        args.push(&word.value);
        items = rest;
    }
    // Git can suppress diagnostics or capture them with its output. Only
    // the repository probe may also discard stdout.
    use IoFileRedirectKind::{DuplicateOutput, Write};
    use IoFileRedirectTarget::{Duplicate, Filename};
    use IoRedirect::File;
    let allowed = match items {
        [] => true,
        [Item::IoRedirect(File(Some(2), Write, Filename(path)))] => {
            args[0] == "git" && path.value == "/dev/null"
        }
        [Item::IoRedirect(File(Some(2), DuplicateOutput, Duplicate(fd)))] => {
            args[0] == "git" && fd.value == "1" && probe_directory(&args).is_none()
        }
        [Item::IoRedirect(File(None | Some(1), Write, Filename(path))), rest @ ..]
            if probe_directory(&args).is_some() && path.value == "/dev/null" =>
        {
            match rest {
                [] => true,
                [Item::IoRedirect(File(Some(2), DuplicateOutput, Duplicate(fd)))] => {
                    fd.value == "1"
                }
                _ => false,
            }
        }
        _ => false,
    };
    allowed.then_some(args)
}

fn directory_test(args: &[&str], dir: &str) -> bool {
    let (flag, path) = match args {
        ["[", flag, path, "]"] | ["test", flag, path] => (*flag, *path),
        _ => return false,
    };
    (flag == "-d" && directory_word(path, dir, DirectoryUse::Path))
        || (matches!(flag, "-d" | "-f" | "-e") && directory_word(path, dir, DirectoryUse::GitEntry))
}

fn heading(args: &[&str], dir: &str) -> bool {
    let label =
        |value| directory_word(value, dir, DirectoryUse::Heading) || literal(value).is_some();
    match args {
        ["echo", value] => label(value),
        ["printf", format] => {
            literal(format).is_some_and(|s| !s.starts_with('-') && !s.contains('%'))
        }
        ["printf", format, value] => {
            label(value)
                && literal(format).is_some_and(|text| {
                    !text.starts_with('-') && text.matches('%').count() == 1 && text.contains("%s")
                })
        }
        _ => false,
    }
}
