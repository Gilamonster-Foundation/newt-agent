//! #2719: source-bound output wrappers around a governed Git/gh command. No shell runs.
//! Inspection deliberately flattens topology, so we also consume every byte of
//! the source, accepting only `command [2>&1] [| head/tail ...] [; echo ...]`.
use super::git_words::literal;
use crate::shell_inspect::inspect_shell;

pub(in crate::agentic::tools) struct GovernedCommand {
    pub argv: Vec<String>,
    window: Option<Window>,
    echo: Vec<String>,
}

enum Output {
    Wrappers,
    #[cfg(feature = "confine")]
    Standalone,
    #[cfg(feature = "confine")]
    Batch,
}

impl GovernedCommand {
    pub fn parse(source: &str) -> Result<Self, &'static str> {
        Self::parse_source(source, Output::Wrappers)
    }

    #[cfg(feature = "confine")]
    pub fn parse_standalone(source: &str) -> Result<Self, &'static str> {
        Self::parse_source(source, Output::Standalone)
    }

    /// Keep the entire result of a batch write visible, including any partial
    /// failure. A literal stderr merge is harmless on this single output stream.
    #[cfg(feature = "confine")]
    pub fn parse_batch(source: &str) -> Result<Self, &'static str> {
        Self::parse_source(source, Output::Batch)
    }

    fn parse_source(source: &str, output: Output) -> Result<Self, &'static str> {
        let allow_wrappers = matches!(output, Output::Wrappers);
        let inspection = inspect_shell(source).map_err(|_| "unsupported command shell syntax")?;
        if !inspection.constructs.is_empty() {
            return Err("command wrappers cannot contain substitutions or arithmetic");
        }
        let mut remaining = source.trim();
        let mut result = Self {
            argv: vec![],
            window: None,
            echo: vec![],
        };
        for (index, command) in inspection.commands.iter().enumerate() {
            if !command.descendant_execs.is_empty() {
                return Err("command wrappers cannot execute descendants");
            }
            if index > 0 {
                if !allow_wrappers {
                    return Err("expected a standalone command");
                }
                let separator = if window_command(command).is_some()
                    && result.window.is_none()
                    && result.echo.is_empty()
                {
                    "|"
                } else if command.program.as_deref() == Some("echo") && result.echo.is_empty() {
                    ";"
                } else {
                    return Err(
                        "only one head or tail pipeline and a trailing echo may wrap a command",
                    );
                };
                remaining = remaining
                    .trim_start()
                    .strip_prefix(separator)
                    .ok_or("conditional or background command execution is unsupported")?
                    .trim_start();
            }
            remaining = remaining
                .strip_prefix(&command.source)
                .ok_or("command must be a foreground command without shell groups")?;
            match output {
                Output::Wrappers => command.checked_argv(index == 0)?,
                #[cfg(feature = "confine")]
                Output::Standalone => command.checked_argv(false)?,
                #[cfg(feature = "confine")]
                Output::Batch => command.checked_batch_argv()?,
            };
            if index == 0 {
                result.argv = command
                    .argv
                    .iter()
                    .map(|word| literal(word).ok_or("command arguments must be literal"))
                    .collect::<Result<_, _>>()?;
            } else if let Some(window) = window_command(command) {
                let args = command
                    .argv
                    .iter()
                    .skip(1)
                    .map(|word| literal(word).ok_or("line counts must be literal"))
                    .collect::<Result<Vec<_>, _>>()?;
                let digits = match args.as_slice() {
                    [] => Some("10"),
                    [n] => n.strip_prefix("-n").or_else(|| n.strip_prefix('-')),
                    [flag, n] if flag == "-n" => Some(n.as_str()),
                    _ => None,
                };
                let count = digits
                    .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| (1..=10_000).contains(n))
                    .ok_or("head or tail must select 1..10000 lines without file operands")?;
                result.window = Some(window(count));
            } else {
                if command.argv.len() < 2 {
                    return Err("trailing echo must contain literal text or the exit status");
                }
                for word in command.argv.iter().skip(1) {
                    let value = echo_word(word, 0, 0)
                        .ok_or("echo may expand only $? or ${PIPESTATUS[0]}")?;
                    if value.starts_with('-') || value.contains('\\') {
                        return Err("echo options and escape sequences are unsupported");
                    }
                }
                result.echo = command.argv[1..].to_vec();
            }
        }
        if !remaining.trim().is_empty() || result.argv.is_empty() {
            return Err("unsupported syntax after the governed command");
        }
        Ok(result)
    }

    /// The broker exposes a success/failure status, not raw Git diagnostics.
    /// The typed execution outcome always belongs to the governed command.
    pub fn render(&self, output: String, success: bool) -> String {
        self.render_status(output, i32::from(!success))
    }

    /// Read commands such as `gh pr checks` have meaningful nonzero statuses.
    /// In a pipeline, `$?` belongs to the line filter and `${PIPESTATUS[0]}` to the broker.
    pub fn render_status(&self, output: String, status: i32) -> String {
        let mut output = match self.window {
            Some(Window::First(n)) => output.lines().take(n).collect::<Vec<_>>().join("\n"),
            Some(Window::Last(n)) => {
                let skip = output.lines().count().saturating_sub(n);
                output.lines().skip(skip).collect::<Vec<_>>().join("\n")
            }
            None => output,
        };
        if !self.echo.is_empty() {
            let last = if self.window.is_some() { 0 } else { status };
            let echo = self
                .echo
                .iter()
                .map(|word| echo_word(word, last, status).expect("validated echo"))
                .collect::<Vec<_>>()
                .join(" ");
            output.push('\n');
            output.push_str(&echo);
        }
        output
    }
}

enum Window {
    First(usize),
    Last(usize),
}

/// Presentation only. Never invoke a filter or run the echo in a shell.
fn window_command(command: &crate::shell_inspect::InspectedCommand) -> Option<fn(usize) -> Window> {
    let name = std::path::Path::new(command.program.as_deref()?)
        .file_name()?
        .to_str()?;
    match name {
        "head" => Some(Window::First),
        "tail" => Some(Window::Last),
        _ => None,
    }
}

fn echo_word(word: &str, last: i32, first: i32) -> Option<String> {
    // Single-quoted and escaped dollars stay literal. Resolve only the
    // two fixed status references before requiring a fully literal word.
    literal(word).or_else(|| {
        literal(
            &word
                .replace("$?", &last.to_string())
                .replace("${PIPESTATUS[0]}", &first.to_string()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_window_and_pipeline_status_report_the_broker_result() {
        let command = GovernedCommand::parse(
            r#"git push origin feat/example 2>&1 | tail -20; echo "EXIT:${PIPESTATUS[0]}""#,
        )
        .unwrap();
        assert_eq!(command.argv, ["git", "push", "origin", "feat/example"]);
        assert_eq!(
            command.render("failed(git_error)".into(), false),
            "failed(git_error)\nEXIT:1"
        );
        assert_eq!(command.render("pushed".into(), true), "pushed\nEXIT:0");
        let two = GovernedCommand::parse(
            r#"git push | tail -n 2; echo "$? ${PIPESTATUS[0]}" '${PIPESTATUS[0]}'"#,
        )
        .unwrap();
        assert_eq!(
            two.render_status("a\nb\nc\n".into(), 7),
            "b\nc\n0 7 ${PIPESTATUS[0]}"
        );
        for invalid in [
            "git push | tail -f",
            "git push | tail file",
            "git push | tail -n +2",
            "git push | tail -0",
            "git push | tail -1 | head -1",
            "git push | tail -3 > log",
            "git push | tail; echo ${PIPESTATUS[1]}",
            "git push | tail; echo ${PIPESTATUS[$(touch marker)]}",
            "git push | tail; echo ${PIPESTATUS[0]}$SECRET",
            "git push | tail; echo ${PIPESTATUS[0]}; git push",
        ] {
            assert!(GovernedCommand::parse(invalid).is_err(), "{invalid}");
        }
    }

    /// #2719: accept the witnessed presentation, without executing shell code.
    #[test]
    fn familiar_wrappers_preserve_output_and_status() {
        let push =
            GovernedCommand::parse("git push origin HEAD:task 2>&1 | head -5; echo \"exit=$?\"")
                .unwrap();
        assert_eq!(push.argv, ["git", "push", "origin", "HEAD:task"]);
        assert_eq!(
            push.render("failed(git_error)".into(), false),
            "failed(git_error)\nexit=0"
        );
        let push = GovernedCommand::parse("git push; echo \"exit=$?\" '$?'").unwrap();
        assert_eq!(
            push.render("failed(git_error)".into(), false),
            "failed(git_error)\nexit=1 $?"
        );
    }

    /// #2719: the flattened inventory must not erase shell control flow or IO.
    #[test]
    fn unsafe_or_unimplemented_wrappers_are_not_silently_discarded() {
        for source in [
            "git push &",
            "git push || echo nope",
            "git push && head -5",
            "git push | head -5 &",
            "git push > file",
            "2>&1 git push",
            "X=1 git push",
            "git push; X=1 echo ok",
            "git push; touch marker",
            "git push | head file",
            "git push | head -0",
            "git push; echo $(touch marker)",
            "git push; echo $SECRET",
            "git push; echo -e hi",
            "(git push)",
            "git push; echo ok; git push",
            "git push | head -5 > file",
            "git push; echo ${x:=bad}",
            "git push; echo `id`",
        ] {
            assert!(GovernedCommand::parse(source).is_err(), "{source}");
        }
    }
}
