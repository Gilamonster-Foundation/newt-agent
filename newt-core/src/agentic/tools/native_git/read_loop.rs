//! A complete, reviewable Git inventory. The only varying Git argument is
//! the quoted directory. Nothing here expands a glob or evaluates shell text.
use super::super::{script_review::single_command, shell, worktree::read_only_git};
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
    let Some(Command::Compound(CompoundCommand::ForClause(for_loop), None)) =
        single_command(source)
    else {
        return false;
    };
    let var = &for_loop.variable_name;
    // Do not assign special shell variables such as PATH or IFS.
    if !var.starts_with(|ch: char| ch.is_ascii_lowercase())
        || !var
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        || !for_loop.values.as_ref().is_some_and(|values| {
            !values.is_empty()
                && values.iter().all(|word| {
                    matches!(word.value.as_str(), "*/" | "./*/" | "*" | "./*")
                        || literal(&word.value).is_some_and(|s| !s.is_empty())
                })
        })
    {
        return false;
    }
    let refs = [format!("${var}"), format!("${{{var}}}")];
    let mut body = for_loop.body.list.0.as_slice();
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
    let Some(words) = direct(git).and_then(|command| words(command, true)) else {
        return false;
    };
    matches!(words.as_slice(), ["git", "-C", dir, args @ ..]
        if refs.iter().any(|v| *dir == format!("\"{v}\""))
        && (read_only_git(args) || args == ["worktree", "list", "--porcelain"]))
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

fn words(command: &Command, allow_quiet_git: bool) -> Option<Vec<&str>> {
    let Command::Simple(simple) = command else {
        return None;
    };
    if simple.prefix.is_some() {
        return None;
    }
    let mut args = vec![simple.word_or_name.as_ref()?.value.as_str()];
    let mut items = simple.suffix.as_ref()?.0.as_slice();
    if allow_quiet_git {
        if let [rest @ .., Item::IoRedirect(IoRedirect::File(
            Some(2),
            IoFileRedirectKind::Write,
            IoFileRedirectTarget::Filename(path),
        ))] = items
        {
            if path.value == "/dev/null" {
                items = rest;
            }
        }
    }
    for item in items {
        let Item::Word(word) = item else { return None };
        args.push(&word.value);
    }
    Some(args)
}

fn repository_test(condition: &CompoundList, refs: &[String; 2]) -> bool {
    let [CompoundListItem(list, SeparatorOperator::Sequence)] = condition.0.as_slice() else {
        return false;
    };
    let test = |pipe: &Pipeline| {
        let Some(args) = single(pipe).and_then(|cmd| words(cmd, false)) else {
            return false;
        };
        matches!(args.as_slice(), ["[", "-d" | "-f" | "-e", path, "]"] | ["test", "-d" | "-f" | "-e", path]
            if refs.iter().any(|v| *path == format!("\"{v}/.git\"")))
    };
    test(&list.first)
        && list
            .additional
            .iter()
            .all(|p| matches!(p, AndOr::Or(next) if test(next)))
}

fn heading(item: &CompoundListItem, refs: &[String; 2], var: &str) -> bool {
    let Some(args) = direct(item).and_then(|cmd| words(cmd, false)) else {
        return false;
    };
    let ["echo", value] = args.as_slice() else {
        return false;
    };
    let Some(text) = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return false;
    };
    let name = text.trim_matches([' ', '=', '-', ':']);
    refs.iter().any(|v| v == name) || name == format!("${{{var}%/}}")
}
