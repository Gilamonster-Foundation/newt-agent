//! Standalone ambient interpreter. No CLI or server composition is re-entered.

mod ambient_brush;

use ambient_brush::Script;
use brush_core::builtins::{Invocation, ParseArgs};
use brush_core::ExecutionExitCode;
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let code = std::thread::Builder::new()
        .name("ambient-brush".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(run())
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("ambient Brush worker panicked"))??;
    std::process::exit(code);
}

async fn run() -> anyhow::Result<i32> {
    let exe = std::env::current_exe()?;
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .map_err(|_| anyhow::anyhow!("brush requires Unicode arguments"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    #[cfg(windows)]
    if args.is_empty()
        && exe
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("newt-ambient-brush.exe"))
    {
        let command = supervised_command()?;
        let result = Script::Supervised(command).run(None, None).await?;
        return Ok(i32::from(u8::from(result)));
    }

    let script = match Script::parse(Invocation::new("brush", args)) {
        Ok(script) => script,
        Err(error) => {
            eprintln!("{error}");
            return Ok(2);
        }
    };
    let status = script
        .run(None, tools_path(&exe)?)
        .await
        .unwrap_or_else(|error| {
            eprintln!("brush: {error}");
            ExecutionExitCode::from(&error)
        });
    Ok(i32::from(u8::from(status)))
}

/// Only the installed tools/brush entrypoint adds its own directory. Export
/// the result inside Brush, leaving the host's environment unchanged.
fn tools_path(executable: &Path) -> anyhow::Result<Option<String>> {
    let real = dunce::canonicalize(executable).unwrap_or_else(|_| executable.to_owned());
    let Some(dir) = real.parent() else {
        return Ok(None);
    };
    if !dir.is_absolute()
        || !dir.ends_with("tools")
        || real.file_stem().is_none_or(|name| name != "brush")
    {
        return Ok(None);
    }
    let mut paths = vec![dir.to_owned()];
    if let Some(path) = std::env::var_os("PATH").filter(|p| !p.is_empty()) {
        paths.extend(std::env::split_paths(&path).filter(|p| p != dir));
    }
    let path = std::env::join_paths(paths)?
        .into_string()
        .map_err(|_| anyhow::anyhow!("brush requires a Unicode PATH"))?;
    Ok(Some(path))
}

/// Execute one script delivered through stdin by the supervised parent.
/// No command is evaluated until EOF: job assignment must precede delivery.
#[cfg(windows)]
fn supervised_command() -> anyhow::Result<String> {
    use std::io::Read;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    // A cancelled partial pipe write must never become a partial shell script.
    // Reuse JSON's string encoding: a truncated value is refused before eval.
    Ok(serde_json::from_str(&input)?)
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
