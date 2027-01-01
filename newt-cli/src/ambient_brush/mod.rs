//! One argument parser and execution path for standalone brush and bare bash.
//! Brush supplies the builtin's expanded words, current directory and streams.

use brush_builtins::{default_builtins, BuiltinSet};
use brush_core::{
    builtins::{
        Builtin, ContentOptions, ContentType, Invocation, ParseArgs, Registration, UsageError,
    },
    extensions::DefaultShellExtensions,
    Error, ExecutionContext, ExecutionExitCode, ExecutionResult, ProfileLoadBehavior,
    RcLoadBehavior, Shell, ShellVariable,
};
use std::io::Write;

pub(super) struct Script {
    /// `set -o` names to turn on before the first command.
    options: Vec<&'static str>,
    source: Source,
}

enum Source {
    Version,
    Command {
        text: String,
        name: String,
        args: Vec<String>,
    },
    File {
        path: String,
        args: Vec<String>,
    },
    #[cfg(windows)]
    Supervised(String),
}

fn usage(name: &str) -> String {
    format!(
        "Usage: {name} [-efluvx] [-o option] [-c command [name [args...]] | [--] script [args...]]"
    )
}

/// The `-o` names accepted, with the letter for each that has one. Brush skips
/// a name it does not know without a word, so unknown ones are refused here.
const OPTIONS: [(Option<char>, &str); 6] = [
    (Some('e'), "errexit"),
    (Some('f'), "noglob"),
    (Some('u'), "nounset"),
    (Some('v'), "verbose"),
    (Some('x'), "xtrace"),
    (None, "pipefail"),
];

impl ParseArgs for Script {
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let name = invocation.name();
        let invalid = || UsageError::new(usage(name));
        let mut args = invocation.into_args().into_iter().map(String::from);
        let mut options = Vec::new();
        let mut command = false;
        let operand = loop {
            let arg = args.next().ok_or_else(invalid)?;
            match arg.as_str() {
                "--" => break args.next().ok_or_else(invalid)?,
                "--version" => {
                    return Ok(Self {
                        options,
                        source: Source::Version,
                    })
                }
                // No startup file is ever read, so these change nothing.
                "--login" | "--noprofile" | "--norc" => {}
                _ => match arg.strip_prefix('-') {
                    None => break arg,
                    Some("") => return Err(invalid()),
                    Some(letters) => {
                        for letter in letters.chars() {
                            let option = match letter {
                                'c' => {
                                    command = true;
                                    continue;
                                }
                                'l' => continue,
                                // Its name is the next word, as in `-euo pipefail`.
                                'o' => {
                                    let wanted = args.next().ok_or_else(invalid)?;
                                    OPTIONS.iter().find(|(_, name)| *name == wanted)
                                }
                                _ => OPTIONS.iter().find(|(short, _)| *short == Some(letter)),
                            };
                            options.push(option.ok_or_else(invalid)?.1);
                        }
                    }
                },
            }
        };
        let source = if command {
            Source::Command {
                text: operand,
                name: args.next().unwrap_or_else(|| name.to_owned()),
                args: args.collect(),
            }
        } else if operand.is_empty() {
            return Err(invalid());
        } else {
            Source::File {
                path: operand,
                args: args.collect(),
            }
        };
        Ok(Self { options, source })
    }

    fn content(name: &str, _: ContentType, _: &ContentOptions) -> Result<String, Error> {
        Ok(usage(name))
    }
}

/// Store nesting in Brush's shell-local state, independent of script variables.
#[derive(Clone, Copy, Default)]
struct Depth(u8);

impl Builtin<DefaultShellExtensions> for Script {
    type Error = Error;

    async fn execute(self, context: ExecutionContext<'_>) -> Result<ExecutionResult, Error> {
        // Exit terminates the nested command only.
        Ok(self.run(Some(context), None).await?.into())
    }
}

impl Script {
    #[cfg(windows)]
    pub(super) fn supervised(command: String) -> Self {
        Self {
            options: Vec::new(),
            source: Source::Supervised(command),
        }
    }

    pub(super) async fn run(
        self,
        parent: Option<ExecutionContext<'_>>,
        tools_path: Option<String>,
    ) -> Result<ExecutionExitCode, Error> {
        if let Source::Version = self.source {
            let text = concat!(
                "brush (newt ",
                env!("CARGO_PKG_VERSION"),
                "), a Bash-compatible shell. This is not GNU Bash."
            );
            match &parent {
                Some(ctx) => writeln!(ctx.stdout(), "{text}")?,
                None => writeln!(std::io::stdout(), "{text}")?,
            }
            return Ok(ExecutionExitCode::Success);
        }
        let mut builder = Shell::builder()
            .builtins(default_builtins(BuiltinSet::BashMode))
            .builtin("bash", Registration::of::<Self>())
            .profile(ProfileLoadBehavior::Skip)
            .rc(RcLoadBehavior::Skip)
            .no_editing(true)
            .interactive(false)
            .enable_options(self.options)
            .kill_external_commands_on_drop(true)
            .do_not_inherit_env(parent.is_some());
        let (cwd, fds, depth) = if let Some(ctx) = parent {
            let Depth(depth) = ctx.shell.builtin_state().copied().unwrap_or_default();
            if depth >= 8 {
                writeln!(ctx.stderr(), "bash: nesting limit reached")?;
                return Ok(ExecutionExitCode::InvalidUsage);
            }
            for (name, var) in ctx.shell.env().iter_exported() {
                builder = builder.var(name, var.clone());
            }
            (
                Some(ctx.shell.working_dir().to_owned()),
                ctx.iter_fds().collect(),
                Depth(depth + 1),
            )
        } else {
            if let Some(path) = tools_path {
                let mut var = ShellVariable::new(path);
                var.export();
                builder = builder.var("PATH", var);
            }
            (None, Default::default(), Depth(0))
        };
        let (name, args) = match &self.source {
            Source::Command { name, args, .. } => (Some(name.clone()), Some(args.clone())),
            Source::File { path, .. } => (Some(path.clone()), None),
            Source::Version => (None, None),
            #[cfg(windows)]
            Source::Supervised(_) => (None, None),
        };
        let mut shell = builder
            .maybe_shell_name(name)
            .maybe_shell_args(args)
            .maybe_working_dir(cwd)
            .fds(fds)
            .build()
            .await?;
        shell.set_builtin_state(depth);
        let result = match self.source {
            Source::Version => return Ok(ExecutionExitCode::Success),
            Source::Command { text, .. } => shell.run_dash_c_command(text).await?,
            Source::File { path, args } => shell.run_script(path, args.into_iter()).await?,
            #[cfg(windows)]
            Source::Supervised(command) => {
                let params = shell.default_exec_params();
                shell
                    .run_string(&command, &brush_core::SourceInfo::default(), &params)
                    .await?
            }
        };
        Ok(result.exit_code)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
