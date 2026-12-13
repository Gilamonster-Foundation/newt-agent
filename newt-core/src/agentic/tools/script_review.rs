//! Local evidence for an interpreter approval. Read only the literal script operand.
use brush_parser::ast::{
    Command, CommandPrefixOrSuffixItem, CompoundListItem, Program, SeparatorOperator,
};
use newt_policy::permissions::ScriptReview;
use std::path::Path;

/// Inspect the entire input. Neither an interpreter preview nor a loop
/// confirmation may describe just one part of a larger shell program.
pub(super) fn program(source: &str) -> Option<Program> {
    if source.len() > crate::shell_inspect::MAX_SOURCE_BYTES {
        return None;
    }
    let options = brush_parser::ParserOptions::default();
    brush_parser::Parser::new(std::io::Cursor::new(source.as_bytes()), &options)
        .parse_program()
        .ok()
}

pub(super) fn single_command(program: &Program) -> Option<&Command> {
    let [list] = program.complete_commands.as_slice() else {
        return None;
    };
    let [CompoundListItem(list, SeparatorOperator::Sequence)] = list.0.as_slice() else {
        return None;
    };
    if !list.additional.is_empty() || list.first.bang || list.first.timed.is_some() {
        return None;
    }
    let [command] = list.first.seq.as_slice() else {
        return None;
    };
    Some(command)
}

/// A direct interpreter invocation. Dynamic operands, shell options and compound
/// commands need different resolution rules and are left to ordinary inspection.
fn script_operand(source: &str) -> Option<(String, String)> {
    let program = program(source)?;
    let Command::Simple(command) = single_command(&program)? else {
        return None;
    };
    if command.prefix.is_some() {
        return None;
    }
    let literal = |word: &str| crate::shell_inspect::literal_shell_word(word).ok();
    let executable = literal(&command.word_or_name.as_ref()?.value)?;
    let interpreter = Path::new(&executable).file_name()?.to_str()?;
    if !matches!(
        interpreter,
        "sh" | "bash" | "zsh" | "dash" | "python" | "python3" | "ruby" | "perl" | "node"
    ) {
        return None;
    }
    let mut args = command.suffix.as_ref()?.0.iter();
    let mut next = || match args.next()? {
        CommandPrefixOrSuffixItem::Word(word) => literal(&word.value),
        _ => None,
    };
    let mut path = next()?;
    if path == "--" {
        path = next()?;
    }
    (!path.starts_with('-') && !path.is_empty()).then(|| (interpreter.to_owned(), path))
}

pub(super) fn capture(
    command: &str,
    cwd: &str,
    caveats: &crate::Caveats,
) -> Option<(String, ScriptReview)> {
    let (interpreter, operand) = script_operand(command)?;
    let path = Path::new(cwd).join(operand);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return None;
    }
    let path = path.to_str()?;
    let source = read(path, caveats);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let browse_dir = Path::new(path).parent().and_then(|dir| {
        let name = dir.to_str()?;
        let grant = super::authorizing_root(&caveats.fs_read, name)?.unwrap_or("/");
        Some((grant.into(), super::contained_relative(name, grant)))
    });
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let browse_dir = None;
    Some((
        interpreter,
        ScriptReview {
            browse_dir,
            path: path.into(),
            cwd: cwd.into(),
            command: command.into(),
            source,
        },
    ))
}

fn read(path: &str, caveats: &crate::Caveats) -> Result<String, String> {
    if !super::tui_permits_path(&caveats.fs_read, path) {
        return Err("File is outside the current read grant.".into());
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    if !matches!(caveats.fs_read, newt_policy::caveats::Scope::All) {
        return Err("Scoped script preview is unavailable on this platform.".into());
    }
    let file = super::artifact_open_scoped_regular_file(&caveats.fs_read, Path::new(path))
        .map_err(|error| error.to_string())?;
    crate::interaction_surface::read_review_text(file)
}

// Bind deferred interpreter retries to the exact source snapshot as well as command/cwd.
pub(super) fn retry_key(command: &str, review: Option<&ScriptReview>) -> String {
    match review.and_then(|review| review.source.as_ref().ok()) {
        Some(source) => format!(
            "{command}\0{}",
            content_addressable::RawContentId::from_content(source.as_bytes())
        ),
        None => command.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn snapshot_uses_the_read_grant_and_retry_identity_follows_file_contents() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let cwd = root.to_str().unwrap();
        let path = root.join("inspect me.sh");
        let mut caveats = crate::Caveats {
            fs_read: crate::Scope::Only([cwd.to_owned()].into()),
            ..Default::default()
        };
        let command = "bash 'inspect me.sh' argument";
        std::fs::write(&path, "echo first").unwrap();
        let (_, first) = capture(command, cwd, &caveats).unwrap();
        assert_eq!(first.source.as_deref(), Ok("echo first"));
        assert!(first.browse_dir.is_some());
        std::fs::write(&path, "echo second").unwrap();
        let (_, second) = capture(command, cwd, &caveats).unwrap();
        assert_ne!(
            retry_key(command, Some(&first)),
            retry_key(command, Some(&second))
        );
        caveats.fs_read = crate::Scope::Only([path.to_str().unwrap().to_owned()].into());
        let (_, exact) = capture(command, cwd, &caveats).unwrap();
        assert!(exact.source.is_ok());
        assert!(exact.browse_dir.is_none());
        caveats.fs_read = crate::Scope::Only(Default::default());
        assert!(capture(command, cwd, &caveats).unwrap().1.source.is_err());
    }

    #[test]
    fn resolves_literal_script_and_ignores_shell_code() {
        assert_eq!(
            script_operand("bash './my script.sh' arg"),
            Some(("bash".into(), "./my script.sh".into()))
        );
        for command in [
            "bash -c 'echo hi'",
            "bash \"$file\"",
            "echo bash file",
            "cd x && bash file",
        ] {
            assert!(script_operand(command).is_none(), "{command}");
        }
    }
}
