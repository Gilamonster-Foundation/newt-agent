//! The internal read-only sh runner. This is a host-fixed Brush process,
//! started only through the confined executor. No startup scripts, native
//! commands, inherited environment or carried-coreutils dispatch.

use anyhow::{Context, Result};
use brush_builtins::{default_builtins, BuiltinSet};
use brush_core::{ProfileLoadBehavior, RcLoadBehavior, Shell};
use std::io::{BufRead, Read};

const BUILTINS: &[&str] = &[
    ":", "[", "break", "continue", "echo", "exit", "false", "printf", "read", "return", "shift",
    "test", "true", "unset",
];

pub(super) fn run() -> Result<()> {
    newt_policy::netguard::close_inherited_fds();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?;
    // Brush registers test, [ and printf in the Bash preset. Retain
    // just the commands explicitly supported by this runner.
    let mut commands = default_builtins(BuiltinSet::BashMode);
    commands.retain(|name, _| BUILTINS.contains(&name.as_str()));
    let mut shell = runtime
        .block_on(
            Shell::builder()
                .profile(ProfileLoadBehavior::Skip)
                .rc(RcLoadBehavior::Skip)
                .do_not_inherit_env(true)
                .interactive(false)
                .no_editing(true)
                .builtins(commands)
                .build(),
        )
        .map_err(|_| anyhow::anyhow!("could not initialize the read-only shell"))?;
    newt_policy::tool_filter::install().map_err(anyhow::Error::msg)?;
    // One compact JSON string followed by the tool's ordinary JSON stdin.
    // The standard input buffer is shared with Brush's read builtin.
    let mut line = Vec::new();
    std::io::stdin()
        .lock()
        .take((6 * newt_skills::TOOL_FILE_LIMIT + 3) as u64)
        .read_until(b'\n', &mut line)?;
    let source: String = serde_json::from_slice(&line).context("invalid shell tool source")?;
    anyhow::ensure!(
        source.len() <= newt_skills::TOOL_FILE_LIMIT,
        "tool source too large"
    );
    let result = runtime
        .block_on(shell.run_dash_c_command(source))
        .map_err(|_| anyhow::anyhow!("the shell tool could not run"))?;
    anyhow::ensure!(u8::from(result.exit_code) == 0, "shell tool failed");
    Ok(())
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
