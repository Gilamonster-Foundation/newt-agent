use anyhow::Result;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod user_tool_shell;

fn main() -> Result<()> {
    // Carried-coreutils dispatch (agent-bridle #206): if this process was invoked
    // as `newt --invoke-bundled <name> …` (the brush engine's carried-coreutils
    // shim re-execing us), run the in-process uutils coreutil and exit. MUST be
    // first — before clap/tracing/stack setup.
    if let Some(code) = newt_core::maybe_dispatch() {
        std::process::exit(code);
    }
    // b1 child-side network guard, self-exec'd through this already-shipped
    // binary: `newt __net-guard [--cgroup-procs P] (--probe-egress | -- PROG …)`.
    // The confined executor's `NetGrant::DenyAll` path re-execs us here so the
    // seccomp egress floor rides in a released `newt` with no separately packaged
    // helper. MUST be before clap — the args after `--` are an arbitrary program
    // + flags — and `run_guard_and_exec` never returns (it execs or exits).
    {
        let mut argv = std::env::args_os();
        if argv.nth(1).as_deref() == Some(std::ffi::OsStr::new("__net-guard")) {
            newt_policy::netguard::run_guard_and_exec(argv);
        }
    }
    // A dedicated, already confined child runs only the read-only Brush
    // helper. It installs the syscall filter before reading any user bytes.
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(newt_policy::tool_filter::SHELL_HELPER))
    {
        return user_tool_shell::run();
    }
    // Windows' default main-thread stack (~1 MB) overflows on the large clap
    // command tree during `Cli::parse()` before any diagnostics are printed.
    // Keep parse + dispatch behind Newt's explicit CLI stack policy. (#747)
    newt_cli::stack::run_on_cli_stack("newt-main", || {
        newt_cli::stack::build_cli_runtime()?.block_on(run())
    })
}

async fn run() -> Result<()> {
    // Route ALL tracing output to stderr. The `worker` and `mcp`
    // subcommands use stdout as the JSON-RPC wire — any tracing or
    // logging on stdout would corrupt the protocol. Defaulting the
    // subscriber to stderr is the cheapest insurance against a
    // dependency emitting `tracing::info!()` anywhere in the tree.
    // Default to `warn`: internal `info!` diagnostics (soul loaded, project
    // instructions loaded, …) are noise in the interactive scroller. Full logs
    // remain one env var away — `RUST_LOG=info` (or `=debug`) restores them.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER)),
        )
        .init();
    let cli = newt_cli::parse_with_help()?;
    newt_cli::dispatch(cli).await
}

/// `warn`, except the HTML converter behind `web_fetch`: it warns once for each node
/// it does not recognise, twenty lines for one page, and the operator cannot act on
/// any of them (#3751).
const DEFAULT_LOG_FILTER: &str = "warn,html5ever=error";

#[cfg(test)]
mod tests {
    use tracing::Level;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn the_default_filter_drops_the_html_converters_warnings_and_nothing_else() {
        let filter = tracing_subscriber::EnvFilter::new(super::DEFAULT_LOG_FILTER);
        tracing::subscriber::with_default(tracing_subscriber::registry().with(filter), || {
            assert!(!tracing::enabled!(target: "html5ever::serialize", Level::WARN));
            assert!(tracing::enabled!(target: "html5ever::serialize", Level::ERROR));
            assert!(tracing::enabled!(target: "newt_tui::mcp::startup", Level::WARN));
        });
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
