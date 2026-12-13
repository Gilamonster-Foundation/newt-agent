//! Inspect complete Git inventories without expanding globs or running the script.
mod report;
use super::super::{script_review, shell, worktree::read_only_git};
use super::{literal, PermissionGate};
use brush_parser::ast::{
    AndOr, Command, CommandPrefixOrSuffixItem as Item, CompoundCommand, CompoundList,
    CompoundListItem, IoFileRedirectKind, IoFileRedirectTarget, IoRedirect, Pipeline,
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

pub(in crate::agentic::tools) fn recognizes(source: &str) -> bool {
    if !source.trim_start().starts_with("for") || !source.contains("git") {
        return false;
    }
    let Some(program) = script_review::program(source) else {
        return false;
    };
    if source.contains("$(") && report::recognizes(&program) {
        return true;
    }
    let Some(Command::Compound(CompoundCommand::ForClause(for_loop), None)) =
        script_review::single_command(&program)
    else {
        return false;
    };
    let var = &for_loop.variable_name;
    // Do not assign special shell variables such as PATH or IFS.
    if !variable(var)
        || !for_loop.values.as_ref().is_some_and(|values| {
            !values.is_empty()
                && values.iter().all(|word| {
                    matches!(word.value.as_str(), "*/" | "./*/" | "*" | "./*" | "./.??*")
                        || literal(&word.value).is_some_and(|s| !s.is_empty())
                })
        })
    {
        return false;
    }
    let refs = [format!("${var}"), format!("${{{var}}}")];
    let mut body = for_loop.body.list.0.as_slice();
    if let [first, rest @ ..] = body {
        if trims_directory(first, var) {
            body = rest;
        }
    }
    if let [CompoundListItem(test, SeparatorOperator::Sequence), rest @ ..] = body {
        if let [AndOr::Or(skip)] = test.additional.as_slice() {
            if single(skip).and_then(words).as_deref() == Some(&["continue"][..])
                && repository_probe(&test.first, &refs, true)
            {
                body = rest;
            }
        }
    }
    if let [item] = body {
        if let Some(Command::Compound(CompoundCommand::IfClause(guard), None)) = direct(item) {
            if guard.elses.is_some() || !repository_test(&guard.condition, &refs) {
                return false;
            }
            body = &guard.then.0;
        }
    }
    let git = match body {
        [git] => git,
        [header, git] if heading(header, &refs, var) => git,
        _ => return false,
    };
    let Some(words) = direct(git).and_then(words) else {
        return false;
    };
    matches!(words.as_slice(), ["git", "-C", dir, args @ ..]
        if quoted_directory(dir, &refs)
        && (read_only_git(args) || inventory(args)))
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

fn quoted_directory(word: &str, refs: &[String; 2]) -> bool {
    refs.iter().any(|v| word == format!("\"{v}\""))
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

fn repository_test(condition: &CompoundList, refs: &[String; 2]) -> bool {
    let [CompoundListItem(list, SeparatorOperator::Sequence)] = condition.0.as_slice() else {
        return false;
    };
    repository_probe(&list.first, refs, list.additional.is_empty())
        && list
            .additional
            .iter()
            .all(|p| matches!(p, AndOr::Or(next) if repository_probe(next, refs, false)))
}

fn repository_probe(pipe: &Pipeline, refs: &[String; 2], allow_git: bool) -> bool {
    let Some(args) = single(pipe).and_then(words) else {
        return false;
    };
    if let Some(dir) = probe_directory(&args) {
        return allow_git && quoted_directory(dir, refs);
    }
    matches!(args.as_slice(), ["[", "-d" | "-f" | "-e", path, "]"] | ["test", "-d" | "-f" | "-e", path]
        if refs.iter().any(|v| *path == format!("\"{v}/.git\"")))
}

fn heading(item: &CompoundListItem, refs: &[String; 2], var: &str) -> bool {
    let Some(args) = direct(item).and_then(words) else {
        return false;
    };
    let padding = [' ', '=', '-', ':'];
    if let ["printf", format, dir] = args.as_slice() {
        return quoted_directory(dir, refs)
            && literal(format)
                .is_some_and(|text| text.replace("\\n", " ").trim_matches(padding) == "%s");
    }
    let ["echo", value] = args.as_slice() else {
        return false;
    };
    let Some(text) = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return false;
    };
    let name = text.trim_matches(padding);
    refs.iter().any(|v| v == name) || name == format!("${{{var}%/}}")
}
