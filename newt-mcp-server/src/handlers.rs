//! MCP protocol handlers: initialize, tools/list, and tools/call.
//!
//! Registers all JSON-RPC methods that the newt MCP server exposes.
//!
//! `goal_run` is the only handler that needs runtime state — it
//! borrows a [`BackendRegistry`] (to pick a backend) and a [`Router`]
//! (to classify the prompt into a [`Tier`]). The file tools
//! ([`FILE_TOOLS`]) are newt-core's own, run by its governed executor
//! under the granted leash (#2956).

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(feature = "confine")]
use agent_bridle::{Grant, Registry, ToolError};
use agent_mesh_protocol::Caveats;
use newt_inference::BackendRegistry;
use newt_mcp_client::McpToolset;
use newt_router::{Router, Tier};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::caveats::GrantedCaveats;
use crate::server::McpServer;

/// Register the core MCP protocol handlers on `server`.
///
/// `registry` and `router` are wired into the `goal_run` handler;
/// every other handler ignores them.
///
/// `shell_run` is the one tool that no longer runs free: it is dispatched
/// through agent-bridle's Caveats-confined brush shell, under a granted
/// [`Caveats`] leash sourced from `~/.newt/config.toml` (see
/// [`crate::caveats`]). The bridle registry and the granted leash are
/// built once and shared (via `Arc`) into the `tools/call` closure.
/// `shell_run` and `web_fetch` exist only with the `confine` feature: a build
/// without it lists and dispatches neither.
///
/// `toolset` (#1021 PR 5.3) is the session's connected remote MCP servers
/// (e.g. `modulex`) — `McpToolset::empty()` when none/no persona. `persona_tools`
/// is the active persona's `tools:` allow-list (`None` = unconstrained, the
/// zero-cost path for every non-persona session): it restricts BOTH the
/// built-in catalog above and the remote MCP tools to exactly the persona's
/// list, via [`newt_core::agentic::persona_tool_allowed`] — the same
/// predicate the TUI's advertise/execute symmetry depends on, so this
/// server's `tools/list` and `tools/call` can't drift apart either.
pub fn register_handlers(
    server: &mut McpServer,
    registry: Arc<BackendRegistry>,
    router: Arc<Router>,
    toolset: Arc<Mutex<McpToolset>>,
    persona_tools: Arc<Option<Vec<String>>>,
) {
    let granted = GrantedCaveats::load();
    // Surface, loudly, whether the tools are confined or running with full
    // ambient authority. An unconfined default is a WARNING.
    granted.warn_to_stderr();

    register_initialize(server);
    register_tools_list(
        server,
        toolset.clone(),
        persona_tools.clone(),
        &granted.caveats.fs_read,
    );
    register_tools_call(
        server,
        registry,
        router,
        Arc::new(granted.caveats),
        std::env::current_dir().unwrap_or_default(),
        toolset,
        persona_tools,
    );
}

/// The file tools the model gets in the TUI and headless, exposed here by the
/// same name, schema and implementation (#2956): newt-core's catalog is the
/// one source of their definitions and its executor the one place they run.
pub const FILE_TOOLS: [&str; 6] = [
    "read_file",
    "write_file",
    "edit_file",
    "list_dir",
    "find",
    "grep",
];

/// [`FILE_TOOLS`] in MCP shape, taken verbatim from newt-core's catalog.
pub(crate) fn file_tool_definitions() -> Vec<Value> {
    let Value::Array(defs) = newt_core::agentic::tool_definitions() else {
        unreachable!("tool_definitions always returns a JSON array");
    };
    defs.into_iter()
        .filter_map(|def| {
            let function = def.get("function")?;
            let name = function["name"].as_str()?;
            FILE_TOOLS.contains(&name).then(|| {
                serde_json::json!({
                    "name": name,
                    "description": function["description"],
                    "inputSchema": function["parameters"],
                })
            })
        })
        .collect()
}

// ── initialize ─────────────────────────────────────────────────────────────

fn register_initialize(server: &mut McpServer) {
    server.register("initialize", |_params| async move {
        Ok(serde_json::json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "newt-mcp-server",
                "version": env!("CARGO_PKG_VERSION")
            }
        }))
    });
}

// ── tools/list ─────────────────────────────────────────────────────────────

/// Restrict `tools` (MCP-native `{name, description, inputSchema}` entries)
/// to a persona's allow-list. `allow = None` returns `tools` untouched.
fn filter_persona_tool_list(tools: Vec<Value>, allow: Option<&[String]>) -> Vec<Value> {
    let Some(allow) = allow else { return tools };
    tools
        .into_iter()
        .filter(|t| match t.get("name").and_then(Value::as_str) {
            Some(name) => newt_core::agentic::persona_tool_allowed(name, allow),
            None => true,
        })
        .collect()
}

fn register_tools_list(
    server: &mut McpServer,
    toolset: Arc<Mutex<McpToolset>>,
    persona_tools: Arc<Option<Vec<String>>>,
    read_scope: &agent_mesh_protocol::Scope<String>,
) {
    let legacy_git_allowed = newt_core::agentic::check_git_read_scope("open", read_scope).is_ok();
    server.register("tools/list", move |_params| {
        let toolset = toolset.clone();
        let persona_tools = persona_tools.clone();
        async move {
            let Value::Array(mut tools) = tool_definitions() else {
                unreachable!("tool_definitions always returns a JSON array");
            };
            if !legacy_git_allowed {
                tools.retain(|tool| tool["name"] != "git");
            }
            tools.extend(toolset.lock().await.mcp_tool_list());
            let tools = filter_persona_tool_list(tools, persona_tools.as_deref());
            Ok(serde_json::json!({ "tools": tools }))
        }
    });
}

/// Return the JSON array of tool definitions (shared by tools/list).
fn tool_definitions() -> Value {
    let mut tools = file_tool_definitions();
    tools.extend([
        serde_json::json!({
            "name": "git",
            "description": "Run a git operation via the embedded engine (grit-lib), gated by GitCaveats derived from the granted Caveats leash. Requires unrestricted fs_read because legacy repository reads are not path-confined. ops: status | log | diff | add | commit | branch. Local-only; network ops (clone/fetch/push) are fail-closed. A write op (add/commit/branch) under a read-only grant is DENIED (isError). Returns structured JSON.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["status", "log", "diff", "add", "commit", "branch"] },
                    "repo": { "type": "string", "description": "Repository path (default: current directory)" },
                    "limit": { "type": "integer", "description": "log: max commits (default 20)" },
                    "staged": { "type": "boolean", "description": "diff: staged (index vs HEAD) instead of worktree (default false)" },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "add: repo-relative paths to stage" },
                    "message": { "type": "string", "description": "commit: commit message" },
                    "name": { "type": "string", "description": "branch: new branch name" }
                },
                "required": ["op"]
            }
        }),
        serde_json::json!({
            "name": "goal_run",
            "description": "Run a tier-routed inference turn",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "The prompt"
                    },
                    "tier": {
                        "type": "string",
                        "description": "Optional tier override",
                        "enum": ["FAST", "STANDARD", "COMPLEX", "REVIEW"]
                    }
                },
                "required": ["prompt"]
            }
        }),
    ]);
    // The two tools agent-bridle runs. A server built without `confine` has neither, so it
    // never advertises a tool it cannot run. Their text is what newt-eval's golden pins, and
    // they stay in this order, after `goal_run`.
    #[cfg(feature = "confine")]
    tools.extend([
        serde_json::json!({
            "name": "shell_run",
            "description": "Run a shell command and capture stdout/stderr. Returns exit_code, stdout, stderr, timed_out. Max timeout 300s. CAVEATS-CONFINED: the command runs inside agent-bridle's brush shell under the granted Caveats leash (from ~/.newt/config.toml [caveats]); a command outside the granted exec/fs scope is DENIED (isError) rather than executed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cmd": {
                        "type": "string",
                        "description": "Shell command to execute, confined in-process by the agent-bridle capability interceptor (exec + fs scopes)"
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Working directory (default: current directory)"
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "description": "Timeout in seconds (default 30, max 300)"
                    }
                },
                "required": ["cmd"]
            }
        }),
        serde_json::json!({
            "name": "web_fetch",
            "description": "Fetch an http(s) URL and return its main content as clean markdown. CAVEATS-CONFINED: reachable hosts are gated by the granted `net` scope (host allowlist + SSRF screen); an out-of-scope host is DENIED (isError) rather than fetched. Returns { url, final_url, status, title, markdown } — the markdown is untrusted page content.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "The http(s) URL to fetch"
                    },
                    "max_bytes": {
                        "type": "integer",
                        "description": "Optional cap on bytes downloaded (default 5 MiB, max 25 MiB)"
                    }
                },
                "required": ["url"]
            }
        }),
    ]);

    Value::Array(tools)
}

// ── tools/call ─────────────────────────────────────────────────────────────

fn register_tools_call(
    server: &mut McpServer,
    registry: Arc<BackendRegistry>,
    router: Arc<Router>,
    granted: Arc<Caveats>,
    workspace: PathBuf,
    toolset: Arc<Mutex<McpToolset>>,
    persona_tools: Arc<Option<Vec<String>>>,
) {
    #[cfg(feature = "confine")]
    let bridle = bridle_registry();
    // Mint once, reused across every `shell_run` / `web_fetch` call this
    // session (AB-001, #264): a grant minted per call would reset the
    // `max_calls` budget on every dispatch instead of accounting it
    // cross-call, as the session's single `granted` leash always did.
    #[cfg(feature = "confine")]
    let grant = {
        let bindings = newt_core::launch_authority::LaunchFsBindings::bind(&granted);
        Arc::new(bridle.mint_grant(bindings.for_spawn((*granted).clone())))
    };
    let workspace: Arc<str> = workspace.to_string_lossy().into();
    server.register("tools/call", move |params| {
        // Move clones into the async block so each invocation owns its
        // own Arc (the outer closure is `Fn`, not `FnOnce`).
        let registry = registry.clone();
        let router = router.clone();
        #[cfg(feature = "confine")]
        let bridle = bridle.clone();
        let granted = granted.clone();
        #[cfg(feature = "confine")]
        let grant = grant.clone();
        let workspace = workspace.clone();
        let toolset = toolset.clone();
        let persona_tools = persona_tools.clone();
        async move {
            let name = params
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .to_string();
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| Value::Object(Default::default()));

            // #1021 PR 5.3: re-check the SAME allow-list `tools/list`
            // filtered by — advertisement-hiding a tool doesn't stop it
            // being called directly, so this is the load-bearing half.
            if let Some(allow) = persona_tools.as_deref() {
                if !newt_core::agentic::persona_tool_allowed(&name, allow) {
                    anyhow::bail!("tool `{name}` is not permitted by the active persona");
                }
            }

            match name.as_str() {
                tool if FILE_TOOLS.contains(&tool) => {
                    Ok(handle_file_tool(tool, &arguments, &workspace, &granted).await)
                }
                "goal_run" => handle_goal_run(&arguments, &registry, &router).await,
                "git" => handle_git(&arguments, &granted),
                #[cfg(feature = "confine")]
                "shell_run" => Ok(handle_shell_run(arguments, &bridle, &grant).await),
                #[cfg(feature = "confine")]
                "web_fetch" => Ok(handle_web_fetch(arguments, &bridle, &grant).await),
                other if newt_mcp_client::split_namespaced(other).is_some() => {
                    let mut toolset = toolset.lock().await;
                    if !toolset.handles(other) {
                        anyhow::bail!("unknown tool: {other}");
                    }
                    Ok(mcp_text_content(&toolset.call(other, &arguments).await))
                }
                other => anyhow::bail!("unknown tool: {other}"),
            }
        }
    });
}

// ── Tool implementations ───────────────────────────────────────────────────

/// `git` — the embedded git engine (grit-lib via `newt-git`), gated by
/// `GitCaveats` derived from the granted leash. Local ops only; a write under a
/// read-only grant returns an error (MCP `isError`).
fn handle_git(args: &Value, granted: &Caveats) -> anyhow::Result<Value> {
    use newt_git::{Author, DiffSpec, GitEngine};

    let op = args
        .get("op")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("missing required argument: op"))?;
    let repo = args.get("repo").and_then(|v| v.as_str()).unwrap_or(".");
    // The git surface is bounded by the granted leash: read-only when fs_write is
    // empty, full-local when writable, network always denied.
    let caps = newt_core::git_caveats::GitCaveats::from_session(granted);
    let eng = GitEngine::open(Path::new(repo), &granted.fs_read)
        .map_err(|e| anyhow::anyhow!("git open: {e}"))?;

    let result: Value = match op {
        "status" => serde_json::to_value(eng.status(&caps).map_err(gerr)?)?,
        "log" => {
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            serde_json::to_value(eng.log(&caps, limit, None, &[]).map_err(gerr)?)?
        }
        "diff" => {
            let spec = if args.get("staged").and_then(Value::as_bool).unwrap_or(false) {
                DiffSpec::Staged
            } else {
                DiffSpec::Worktree
            };
            serde_json::to_value(eng.diff(&caps, spec, &[], false).map_err(gerr)?)?
        }
        "add" => {
            let paths: Vec<String> = args
                .get("paths")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            serde_json::to_value(eng.add(&caps, &paths).map_err(gerr)?)?
        }
        "commit" => {
            let message = args
                .get("message")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!("git commit requires 'message'"))?;
            let identity = newt_core::AgentIdentity::resolve().unwrap_or_default();
            let author = Author {
                name: args
                    .get("author_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(identity.name.as_str())
                    .to_string(),
                email: args
                    .get("author_email")
                    .and_then(|v| v.as_str())
                    .unwrap_or(identity.email.as_str())
                    .to_string(),
            };
            serde_json::to_value(eng.commit(&caps, message, &author).map_err(gerr)?)?
        }
        "branch" => {
            let name = args
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!("git branch requires 'name'"))?;
            serde_json::to_value(eng.branch(&caps, name).map_err(gerr)?)?
        }
        other => anyhow::bail!("unknown git op: {other}"),
    };
    Ok(mcp_text_content(&serde_json::to_string_pretty(&result)?))
}

/// Map a `newt-git` engine error (incl. capability denial) to an `anyhow` error
/// so the dispatch surfaces it as an MCP `isError`.
fn gerr(e: newt_git::GitError) -> anyhow::Error {
    anyhow::anyhow!("git: {e}")
}

/// One of [`FILE_TOOLS`], run by newt-core's executor under the granted leash:
/// the same object-bound fence, paging and model-facing error text the TUI
/// and headless get (#2956). Before this the MCP file tools were unconfined
/// `newt-tools` primitives — `code_edit` wrote anywhere on disk while the
/// `[caveats]` leash confined only `shell_run`. There is no human behind an
/// MCP server, so no permission gate: an out-of-scope path is denied, never
/// asked about.
async fn handle_file_tool(name: &str, args: &Value, workspace: &str, granted: &Caveats) -> Value {
    let (tool, args, workspace, granted) = (
        name.to_owned(),
        args.clone(),
        workspace.to_owned(),
        granted.clone(),
    );
    // The executor's future is `!Send` (its permission-gate seam) and this
    // server's handlers must be `Send`, so it runs to completion on a
    // blocking thread with its own reactor. The quiet entry point prints
    // nothing: stdout is the JSON-RPC wire. There is no cancel flag here — a
    // dropped request leaves the (finite) file operation to finish.
    let out = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok::<_, std::io::Error>(rt.block_on(newt_core::execute_tool_quiet(
            &tool, &args, &workspace, &granted,
        )))
    })
    .await;
    match out {
        Ok(Ok((text, true))) => mcp_text_content(&text),
        Ok(Ok((text, false))) => mcp_error_content(&text),
        Ok(Err(e)) => mcp_error_content(&format!("error: {name}: {e}")),
        Err(e) => mcp_error_content(&format!("error: {name}: {e}")),
    }
}

/// `shell_run` — the Caveats-confined shell.
///
/// History: PR #125 implemented this as an UNCONFINED `tokio::process` `sh -c`
/// with only a timeout — full ambient authority. P1 supersedes that: the same
/// MCP tool name and input schema (`cmd`, `cwd`, `timeout_secs`) now route the
/// command through agent-bridle's brush-backed confined shell under the granted
/// [`Caveats`] leash. A command outside the granted `exec`/`fs` scope is DENIED
/// in-process by the brush `CommandInterceptor` hook — it never runs.
///
/// `cmd` is mapped to agent-bridle's **free-form `cmd` mode** (added in
/// agent-bridle#4) so it stays a drop-in for clients: pipelines, `&&`,
/// redirections, globbing all still work, but every external spawn passes the
/// interceptor's `before_exec` / `before_open` gate.
///
/// Error mapping (the load-bearing semantics): a leash **denial** is surfaced
/// as an MCP *tool error* — `{ content: [..], isError: true }` carrying the
/// reason — NOT a JSON-RPC transport fault. That keeps the denial observable to
/// the model: it sees *why* it was refused without the call collapsing into a
/// `-32603`. So this function returns a `Value` directly (the `tools/call`
/// arm wraps it in `Ok`), and never bubbles a leash error up the transport.
#[cfg(feature = "confine")]
async fn handle_shell_run(args: Value, bridle: &Registry, grant: &Grant) -> Value {
    // Validate the one required field. A missing `cmd` is a tool-level mistake,
    // so it comes back as an in-band tool error, matching the leash-denial
    // shape rather than crashing the transport.
    if args.get("cmd").and_then(Value::as_str).is_none() {
        return mcp_error_content("missing required argument: cmd (must be a string)");
    }

    // Route to agent-bridle's free-form `cmd` mode. The shell tool already
    // reads `cmd`, `cwd`, and `timeout_secs` from this exact shape (and clamps
    // the timeout to its own 300s ceiling), so we forward the arguments
    // verbatim — no field translation needed.
    match bridle.dispatch("shell", args, grant).await {
        // The confined shell ran. Its envelope carries
        // `{ exit_code, stdout, stderr, timed_out, sandbox_kind }` plus —
        // when the leash refused a capability — the STRUCTURED denial fields
        // `{ denied: true, denials: [{ kind, target, reason }] }`.
        //
        // IMPORTANT (free-form `cmd` semantics): in free-form mode an
        // out-of-scope command is NOT a `ToolError::Denied` from `dispatch` —
        // there is no single named program to pre-check, so the brush
        // `CommandInterceptor`'s `before_exec` / `before_open` hook denies the
        // command *inside* the shell. The command genuinely does not run
        // (confinement is real), and the denial is reported through the
        // envelope's `denied` flag.
        //
        // To keep the leash observable end-to-end, we lift such an in-envelope
        // confinement denial to an MCP tool error (`isError: true`) carrying
        // the joined denial reason(s) — the same shape an argv-mode
        // `ToolError::Denied` produces. Detection reads the structured
        // `denied` field, NEVER parses stdout/stderr. An in-scope command
        // (even one that exits non-zero for its own reasons) is returned as a
        // normal success envelope.
        Ok(envelope) if is_denied(&envelope) => mcp_error_content(&denial_reason(&envelope)),
        Ok(envelope) => match serde_json::to_string_pretty(&envelope) {
            Ok(text) => mcp_text_content(&text),
            Err(e) => mcp_error_content(&format!("failed to serialize shell result: {e}")),
        },
        // An argv-mode leash denial (or budget / generation / unknown tool, or
        // an error from inside a tool that passed the leash) — surface the
        // reason in-band as an MCP tool error, never a transport fault.
        // (`ToolError::Display` is safe to show the agent.)
        Err(e @ ToolError::Denied { .. }) => mcp_error_content(&e.to_string()),
        Err(e) => mcp_error_content(&e.to_string()),
    }
}

/// Fetch a web page through agent-bridle's `web_fetch`, leashed by the `net`
/// axis. Unlike the shell tool, a capability denial here is a normal
/// `ToolError::Denied` from `dispatch` (the `net` scope is checked inside the
/// tool), so there is no in-envelope `denied` flag to lift — we map `Ok` to MCP
/// text and any `Err` to an in-band MCP tool error.
#[cfg(feature = "confine")]
async fn handle_web_fetch(args: Value, bridle: &Registry, grant: &Grant) -> Value {
    if args.get("url").and_then(Value::as_str).is_none() {
        return mcp_error_content("missing required argument: url (must be a string)");
    }
    match bridle.dispatch("web_fetch", args, grant).await {
        // `{ url, final_url, status, title, markdown }` — untrusted page content.
        Ok(result) => match serde_json::to_string_pretty(&result) {
            Ok(text) => mcp_text_content(&text),
            Err(e) => mcp_error_content(&format!("failed to serialize web_fetch result: {e}")),
        },
        // Out-of-scope host (net denial), SSRF screen, timeout, non-2xx, etc.
        Err(e) => mcp_error_content(&e.to_string()),
    }
}

/// Whether a confined-shell envelope carries the STRUCTURED `denied: true`
/// flag — the leash's machine-readable signal that the brush `CaveatInterceptor`
/// refused an exec / open in free-form mode.
///
/// This reads the structured field agent-bridle now emits; it does NOT parse
/// stdout/stderr. The old stderr string-match (`"is not within the granted"`,
/// etc.) was fragile — a successful command that merely *printed* a denial-like
/// phrase could be misread, and any wording drift in the leash would silently
/// break detection. The structured envelope removes both hazards.
#[cfg(feature = "confine")]
fn is_denied(envelope: &Value) -> bool {
    envelope
        .get("denied")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Build a human-readable denial message from the envelope's structured
/// `denials: [{ kind, target, reason }]` list, joining each entry's `reason`.
/// Falls back to a generic message when the list is missing or empty.
#[cfg(feature = "confine")]
fn denial_reason(envelope: &Value) -> String {
    let reasons: Vec<String> = envelope
        .get("denials")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|d| d.get("reason").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if reasons.is_empty() {
        "denied: the capability leash refused an operation".to_string()
    } else {
        reasons.join("; ")
    }
}

/// Parse a `tier` argument from the JSON-RPC call. Accepts the four
/// canonical names (case-insensitive) per the tools/list schema.
fn parse_tier(s: &str) -> anyhow::Result<Tier> {
    match s.to_ascii_uppercase().as_str() {
        "FAST" => Ok(Tier::Fast),
        "STANDARD" => Ok(Tier::Standard),
        "COMPLEX" => Ok(Tier::Complex),
        "REVIEW" => Ok(Tier::Review),
        other => anyhow::bail!("invalid tier: {other} (expected FAST|STANDARD|COMPLEX|REVIEW)"),
    }
}

/// Wire `goal_run`:
///   1. validate `prompt` (required)
///   2. validate `tier` override if present, else `Router::classify`
///   3. pick a backend from the registry for that tier
///   4. await `backend.complete(...)`
///   5. wrap the reply in the MCP content envelope, prefixed with the
///      backend's `model_id` so callers can see which model answered
async fn handle_goal_run(
    args: &Value,
    registry: &BackendRegistry,
    router: &Router,
) -> anyhow::Result<Value> {
    let prompt = args
        .get("prompt")
        .and_then(|p| p.as_str())
        .ok_or_else(|| anyhow::anyhow!("missing required argument: prompt"))?
        .to_string();

    let tier = match args.get("tier").and_then(|t| t.as_str()) {
        Some(s) => parse_tier(s)?,
        None => router.classify(&prompt),
    };

    let backend = registry
        .pick(tier)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;

    let chat = newt_inference::ChatRequest::new().user(prompt);
    let reply = backend
        .complete(chat)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;

    Ok(mcp_text_content(&format!(
        "[{}] {}",
        reply.model_id, reply.content
    )))
}

/// Wrap a string in the MCP content envelope: `{ "content": [{ "type": "text", "text": ... }] }`.
fn mcp_text_content(text: &str) -> Value {
    serde_json::json!({
        "content": [{
            "type": "text",
            "text": text
        }]
    })
}

/// Wrap a reason in the MCP **tool error** envelope: the content shape plus
/// `isError: true`. This is what a leash denial looks like across the MCP
/// boundary — an in-band tool error the model can read, not a transport fault.
fn mcp_error_content(reason: &str) -> Value {
    serde_json::json!({
        "content": [{
            "type": "text",
            "text": reason
        }],
        "isError": true
    })
}

#[cfg(feature = "confine")]
#[cfg(test)]
fn bridle_registry() -> Arc<Registry> {
    Arc::new(
        Registry::builder()
            .tool(Arc::new(agent_bridle::ShellTool::new()))
            .tool(Arc::new(agent_bridle::WebFetchTool::new()))
            .build(),
    )
}

#[cfg(feature = "confine")]
#[cfg(not(test))]
fn bridle_registry() -> Arc<Registry> {
    Arc::new(agent_bridle::registry())
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Helper ──────────────────────────────────────────────────────────────

    /// Build a fully-wired McpServer with an empty registry and default
    /// router, then send a single request through it.
    async fn rpc(request: &Value) -> Value {
        rpc_with(
            Arc::new(BackendRegistry::new()),
            Arc::new(Router::new()),
            request,
        )
        .await
    }

    /// Like [`rpc`], but with a caller-supplied registry and router so
    /// goal_run tests can swap in a mock backend. No persona (empty toolset,
    /// unrestricted catalog) — see [`rpc_with_persona`] for that.
    async fn rpc_with(
        registry: Arc<BackendRegistry>,
        router: Arc<Router>,
        request: &Value,
    ) -> Value {
        rpc_with_persona(registry, router, McpToolset::empty(), None, request).await
    }

    /// Like [`rpc_with`], but with an explicit (possibly non-empty) toolset
    /// and persona `tools:` allow-list — the harness a persona-restriction
    /// test drives directly (#1021 PR 5.3).
    async fn rpc_with_persona(
        registry: Arc<BackendRegistry>,
        router: Arc<Router>,
        toolset: McpToolset,
        persona_tools: Option<Vec<String>>,
        request: &Value,
    ) -> Value {
        let mut server = McpServer::new();
        register_handlers(
            &mut server,
            registry,
            router,
            Arc::new(Mutex::new(toolset)),
            Arc::new(persona_tools),
        );

        let input = format!("{}\n", serde_json::to_string(request).unwrap());
        let mut output: Vec<u8> = Vec::new();
        server.run(input.as_bytes(), &mut output).await.unwrap();
        let text = String::from_utf8(output).unwrap();
        serde_json::from_str(text.trim()).unwrap()
    }

    /// Like [`rpc`], but wires `tools/call` with an EXPLICIT leash so a
    /// test can confine the tools deterministically — independent of the
    /// host's `~/.newt/config.toml`. (`register_handlers` would source the
    /// granted Caveats from the real home dir, which a test must not depend
    /// on.) This drives `register_tools_call` directly with a chosen grant.
    async fn rpc_with_caveats(granted: Caveats, request: &Value) -> Value {
        rpc_in(&std::env::current_dir().unwrap(), granted, request).await
    }

    /// [`rpc_with_caveats`] with an explicit workspace root — the file tools
    /// resolve relative paths and fence `find`/`grep` against it (#2956).
    async fn rpc_in(workspace: &std::path::Path, granted: Caveats, request: &Value) -> Value {
        let mut server = McpServer::new();
        let toolset = Arc::new(Mutex::new(McpToolset::empty()));
        let persona_tools = Arc::new(None);
        register_initialize(&mut server);
        register_tools_list(
            &mut server,
            toolset.clone(),
            persona_tools.clone(),
            &granted.fs_read,
        );
        register_tools_call(
            &mut server,
            Arc::new(BackendRegistry::new()),
            Arc::new(Router::new()),
            Arc::new(granted),
            workspace.to_path_buf(),
            toolset,
            persona_tools,
        );

        let input = format!("{}\n", serde_json::to_string(request).unwrap());
        let mut output: Vec<u8> = Vec::new();
        server.run(input.as_bytes(), &mut output).await.unwrap();
        let text = String::from_utf8(output).unwrap();
        serde_json::from_str(text.trim()).unwrap()
    }

    /// A restrictive grant: only the platform echo carrier may exec, capped
    /// call budget. Used by the superseded-`shell_run` regression tests below.
    #[cfg(feature = "confine")]
    fn echo_only_grant() -> Caveats {
        use agent_mesh_protocol::{CountBound, Scope};
        #[cfg(windows)]
        let exec = Scope::only(["cmd.exe".to_string()]);
        #[cfg(not(windows))]
        let exec = Scope::only(["echo".to_string()]);
        Caveats {
            exec,
            max_calls: CountBound::AtMost(8),
            ..Caveats::top()
        }
    }

    #[cfg(feature = "confine")]
    fn echo_command() -> &'static str {
        #[cfg(windows)]
        {
            "cmd.exe /c echo bridled"
        }
        #[cfg(not(windows))]
        {
            "echo bridled"
        }
    }

    // ── initialize ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn initialize_returns_protocol_version() {
        let resp = rpc(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}
        }))
        .await;

        let result = &resp["result"];
        assert_eq!(result["protocolVersion"], "2024-11-05");
        assert_eq!(result["serverInfo"]["name"], "newt-mcp-server");
        assert!(result["capabilities"]["tools"].is_object());
    }

    // ── tools/list ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn tools_list_returns_expected_tools() {
        let resp = rpc(&serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}
        }))
        .await;

        let tools = resp["result"]["tools"].as_array().unwrap();
        // At least the four core tools; optional feature sets add more.
        assert!(
            tools.len() >= 4,
            "expected at least 4 tools, got {}",
            tools.len()
        );

        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for tool in FILE_TOOLS {
            assert!(names.contains(&tool), "{tool} missing from {names:?}");
        }
        assert!(names.contains(&"goal_run"));
        #[cfg(feature = "confine")]
        assert!(names.contains(&"shell_run"));
    }

    /// #2956: ONE schema per file tool. The MCP surface advertises exactly the
    /// definitions newt-core gives the TUI and headless model, never a restated
    /// copy that can drift.
    #[tokio::test]
    async fn file_tool_schemas_are_newt_core_catalog_entries() {
        let resp = rpc(&serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}
        }))
        .await;
        let listed = resp["result"]["tools"].as_array().unwrap();
        let catalog = newt_core::agentic::tool_definitions();
        for tool in FILE_TOOLS {
            let mcp = listed.iter().find(|t| t["name"] == tool).unwrap();
            let core = catalog
                .as_array()
                .unwrap()
                .iter()
                .map(|d| &d["function"])
                .find(|f| f["name"] == tool)
                .unwrap();
            assert_eq!(mcp["description"], core["description"], "{tool}");
            assert_eq!(mcp["inputSchema"], core["parameters"], "{tool}");
        }
    }

    #[tokio::test]
    async fn tools_list_has_input_schemas() {
        let resp = rpc(&serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {}
        }))
        .await;

        let tools = resp["result"]["tools"].as_array().unwrap();
        for tool in tools {
            assert!(
                tool["inputSchema"].is_object(),
                "tool {} missing inputSchema",
                tool["name"]
            );
        }
    }

    // ── #1021 PR 5.3: persona tool-allowlist restriction ────────────────────
    //
    // No live MCP server connection is exercised here: `AnyTransport::Mock`
    // is `#[cfg(test)]`-gated INSIDE newt-mcp-client, so it only exists in
    // that crate's own test build — a downstream crate (this one) depending
    // on it normally sees none of that, only its real (non-test) surface.
    // These tests cover what's actually reachable here: the built-in
    // catalog's persona filtering, and a namespaced call correctly failing
    // closed (`unknown tool`) against an empty (unconnected) toolset — the
    // same "not handled" path a real disconnected/misconfigured server
    // would hit.

    #[tokio::test]
    async fn persona_restricts_tools_list_to_its_allow_list() {
        let resp = rpc_with_persona(
            Arc::new(BackendRegistry::new()),
            Arc::new(Router::new()),
            McpToolset::empty(),
            Some(vec!["read_file".to_string()]),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}
            }),
        )
        .await;
        let names: Vec<&str> = resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["read_file"], "only the allowed tool is listed");
    }

    #[tokio::test]
    async fn no_persona_advertises_the_full_catalog_unrestricted() {
        // Regression: `persona_tools = None` must be the exact zero-cost
        // path — every built-in tool still listed, byte-for-byte the
        // pre-#1021 behavior.
        let resp = rpc_with_persona(
            Arc::new(BackendRegistry::new()),
            Arc::new(Router::new()),
            McpToolset::empty(),
            None,
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}
            }),
        )
        .await;
        let names: Vec<&str> = resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"read_file"));
        #[cfg(feature = "confine")]
        assert!(names.contains(&"shell_run"));
        #[cfg(feature = "confine")]
        assert!(names.contains(&"web_fetch"));
    }

    #[tokio::test]
    async fn persona_rejects_a_call_to_a_tool_outside_its_allow_list() {
        // Advertise/execute symmetry: hiding a tool from tools/list doesn't
        // stop a direct tools/call for it — this is the load-bearing half.
        let resp = rpc_with_persona(
            Arc::new(BackendRegistry::new()),
            Arc::new(Router::new()),
            McpToolset::empty(),
            Some(vec!["read_file".to_string()]),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "shell_run", "arguments": { "command": "echo hi" } }
            }),
        )
        .await;
        let err = resp["error"]["message"].as_str().unwrap_or_default();
        assert!(
            err.contains("not permitted by the active persona"),
            "got: {resp}"
        );
    }

    #[tokio::test]
    async fn persona_allows_a_call_to_a_tool_inside_its_allow_list() {
        let resp = rpc_with_persona(
            Arc::new(BackendRegistry::new()),
            Arc::new(Router::new()),
            McpToolset::empty(),
            Some(vec!["list_dir".to_string()]),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "list_dir", "arguments": { "path": "." } }
            }),
        )
        .await;
        assert!(resp.get("error").is_none(), "got: {resp}");
    }

    #[tokio::test]
    async fn namespaced_call_against_an_unconnected_toolset_fails_closed() {
        // A persona whose allow-list names a namespaced MCP tool, but whose
        // toolset has no connected server for it (e.g. modulex misconfigured
        // or unreachable) — the call must fail with "unknown tool", not
        // silently no-op or panic.
        let resp = rpc_with_persona(
            Arc::new(BackendRegistry::new()),
            Arc::new(Router::new()),
            McpToolset::empty(),
            Some(vec!["modulex__routine_run".to_string()]),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "modulex__routine_run", "arguments": { "routine": "morning" } }
            }),
        )
        .await;
        let err = resp["error"]["message"].as_str().unwrap_or_default();
        assert!(err.contains("unknown tool"), "got: {resp}");
    }

    // ── tools/call — file tools (newt-core's, #2956) ────────────────────────

    /// A `tools/call` of `name` with `arguments`, in `workspace`, under `granted`.
    async fn call_file_tool(
        workspace: &std::path::Path,
        granted: Caveats,
        name: &str,
        arguments: Value,
    ) -> Value {
        rpc_in(
            workspace,
            granted,
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }),
        )
        .await
    }

    /// A leash confined to `root` on both fs axes; exec/net untouched.
    fn fenced_to(root: &std::path::Path) -> Caveats {
        let only = agent_mesh_protocol::Scope::only([root.to_string_lossy().into_owned()]);
        Caveats {
            fs_read: only.clone(),
            fs_write: only,
            ..Caveats::top()
        }
    }

    fn text_of(resp: &Value) -> &str {
        resp["result"]["content"][0]["text"].as_str().unwrap()
    }

    #[tokio::test]
    async fn read_file_happy_path() {
        let ws = tempfile::TempDir::new().unwrap();
        std::fs::write(ws.path().join("note.txt"), "hello from newt\n").unwrap();

        let resp = call_file_tool(
            ws.path(),
            Caveats::top(),
            "read_file",
            serde_json::json!({ "path": "note.txt" }),
        )
        .await;

        assert!(text_of(&resp).contains("hello from newt"), "{resp}");
        assert!(resp["result"]["isError"].is_null(), "{resp}");
    }

    #[tokio::test]
    async fn read_file_missing_file_is_a_tool_error() {
        let ws = tempfile::TempDir::new().unwrap();
        let resp = call_file_tool(
            ws.path(),
            Caveats::top(),
            "read_file",
            serde_json::json!({ "path": "no-such-file.txt" }),
        )
        .await;

        assert_eq!(resp["result"]["isError"], true, "{resp}");
        assert!(text_of(&resp).starts_with("error:"), "{resp}");
    }

    /// Regression (#2956): the MCP file tools run under the granted leash.
    /// Before, `code_read` called a bare `newt_tools::read` and read any path
    /// on disk regardless of `fs_read`.
    #[tokio::test]
    async fn read_file_outside_the_leash_is_denied() {
        let ws = tempfile::TempDir::new().unwrap();
        let elsewhere = tempfile::TempDir::new().unwrap();
        let secret = elsewhere.path().join("secret.txt");
        std::fs::write(&secret, "must not leak\n").unwrap();

        let resp = call_file_tool(
            ws.path(),
            fenced_to(ws.path()),
            "read_file",
            serde_json::json!({ "path": secret.to_str().unwrap() }),
        )
        .await;

        assert_eq!(resp["result"]["isError"], true, "{resp}");
        let text = text_of(&resp);
        assert!(text.starts_with("capability denied"), "{text}");
        assert!(!text.contains("must not leak"), "{text}");
    }

    /// Fixture: `ws/allowed` (the only granted root), `ws/private/secret.txt`,
    /// and `ws/allowed/link -> ../private`.
    #[cfg(unix)]
    fn symlink_escape_fixture() -> tempfile::TempDir {
        let ws = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(ws.path().join("allowed")).unwrap();
        std::fs::create_dir_all(ws.path().join("private")).unwrap();
        std::fs::write(ws.path().join("private/secret.txt"), "SCOPE_SECRET_2980\n").unwrap();
        std::os::unix::fs::symlink("../private", ws.path().join("allowed/link")).unwrap();
        ws
    }

    /// Regression (#2980 review): `find`/`grep` checked the read scope
    /// lexically and the walk root against the WORKSPACE only, so a symlink
    /// inside the granted root disclosed a denied sibling. The walkers now
    /// refuse a read scope narrower than the workspace.
    #[cfg(unix)]
    #[tokio::test]
    async fn grep_and_find_refuse_a_read_scope_narrower_than_the_workspace() {
        let ws = symlink_escape_fixture();
        let granted = fenced_to(&ws.path().join("allowed"));
        for (tool, args) in [
            (
                "grep",
                serde_json::json!({"pattern": "SCOPE_SECRET_2980", "path": "allowed/link"}),
            ),
            (
                "grep",
                serde_json::json!({"pattern": "SCOPE_SECRET_2980", "path": "allowed"}),
            ),
            ("find", serde_json::json!({"path": "allowed/link"})),
            (
                "find",
                serde_json::json!({"path": "allowed", "show_lines": true}),
            ),
        ] {
            let resp = call_file_tool(ws.path(), granted.clone(), tool, args).await;
            assert_eq!(resp["result"]["isError"], true, "{tool}: {resp}");
            assert!(
                text_of(&resp).starts_with("capability denied"),
                "{tool}: {resp}"
            );
            assert!(
                !text_of(&resp).contains("SCOPE_SECRET_2980"),
                "{tool}: {resp}"
            );
        }
    }

    /// Regression (#2980 review): `find show_lines` counted lines through
    /// ambient `std::fs::read`, following a leaf symlink to a file outside
    /// the tree.
    #[cfg(unix)]
    #[tokio::test]
    async fn find_show_lines_does_not_follow_a_leaf_symlink() {
        let ws = tempfile::TempDir::new().unwrap();
        let elsewhere = tempfile::TempDir::new().unwrap();
        std::fs::write(elsewhere.path().join("big.txt"), "a\nb\nc\nd\n").unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("big.txt"), ws.path().join("ln.txt"))
            .unwrap();
        let resp = call_file_tool(
            ws.path(),
            Caveats::top(),
            "find",
            serde_json::json!({"path": ".", "show_lines": true}),
        )
        .await;
        assert_eq!(text_of(&resp), "0\tln.txt", "{resp}");
    }

    /// Regression (#2980 review): the default (unconfined) leash refuses
    /// `write_file` — core's `user declined to write` — and that refusal was
    /// returned as MCP success.
    #[tokio::test]
    async fn write_file_refused_under_the_default_leash_is_a_tool_error() {
        let ws = tempfile::TempDir::new().unwrap();
        let resp = call_file_tool(
            ws.path(),
            Caveats::top(),
            "write_file",
            serde_json::json!({"path": "declined.txt", "content": "no grant\n"}),
        )
        .await;
        assert_eq!(resp["result"]["isError"], true, "{resp}");
        assert!(text_of(&resp).contains("declined"), "{resp}");
        assert!(!ws.path().join("declined.txt").exists());
    }

    /// Regression (#2956): before, `code_edit` wrote anywhere on disk while
    /// the `[caveats]` leash confined only `shell_run`.
    #[tokio::test]
    async fn edit_file_outside_the_leash_is_denied() {
        let ws = tempfile::TempDir::new().unwrap();
        let elsewhere = tempfile::TempDir::new().unwrap();
        let target = elsewhere.path().join("hello.txt");
        std::fs::write(&target, "line1\nline2\n").unwrap();

        let resp = call_file_tool(
            ws.path(),
            fenced_to(ws.path()),
            "edit_file",
            serde_json::json!({
                "path": target.to_str().unwrap(),
                "old_string": "line2",
                "new_string": "edited"
            }),
        )
        .await;

        assert_eq!(resp["result"]["isError"], true, "{resp}");
        assert!(text_of(&resp).starts_with("capability denied"), "{resp}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "line1\nline2\n");
    }

    #[tokio::test]
    async fn list_dir_lists_names() {
        let ws = tempfile::TempDir::new().unwrap();
        std::fs::write(ws.path().join("b.txt"), "").unwrap();
        std::fs::create_dir(ws.path().join("a_dir")).unwrap();

        let resp = call_file_tool(
            ws.path(),
            fenced_to(ws.path()),
            "list_dir",
            serde_json::json!({ "path": "." }),
        )
        .await;

        assert_eq!(text_of(&resp), "a_dir\nb.txt", "{resp}");
    }

    // ── tools/call — git (embedded engine) ──────────────────────────────────

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        assert!(std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    fn temp_repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        run_git(p, &["init", "-q", "-b", "main"]);
        std::fs::write(p.join("a.txt"), "hello\n").unwrap();
        run_git(p, &["add", "a.txt"]);
        run_git(
            p,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@e",
                "commit",
                "-q",
                "-m",
                "first",
            ],
        );
        d
    }

    #[tokio::test]
    async fn git_status_returns_structured_json() {
        let repo = temp_repo();
        let resp = rpc_with_caveats(
            Caveats::top(),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 40, "method": "tools/call",
                "params": {
                    "name": "git",
                    "arguments": { "op": "status", "repo": repo.path().to_str().unwrap() }
                }
            }),
        )
        .await;
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let v: Value = serde_json::from_str(text).unwrap();
        assert_eq!(v["branch"], "main");
        assert_eq!(v["clean"], true);
    }

    /// Real repository reads ground the advertise/execute scope boundary:
    /// the legacy MCP engine cannot honor a workspace-only read grant.
    #[tokio::test]
    async fn scoped_git_is_not_advertised_or_dispatched() {
        let repo = temp_repo();
        let mut granted = Caveats::top();
        granted.fs_read =
            agent_mesh_protocol::Scope::only([repo.path().to_string_lossy().into_owned()]);
        let request = serde_json::json!({
            "jsonrpc": "2.0", "id": 40, "method": "tools/call",
            "params": {
                "name": "git",
                "arguments": { "op": "status", "repo": repo.path().to_str().unwrap() }
            }
        });
        let control = rpc_with_caveats(Caveats::top(), &request).await;
        assert!(control["result"].is_object(), "{control}");
        let denied = rpc_with_caveats(granted.clone(), &request).await;
        assert!(
            denied["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("fs_read")),
            "scoped MCP Git must refuse before discovery: {denied}"
        );
        let listed = rpc_with_caveats(
            granted,
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 41, "method": "tools/list", "params": {}
            }),
        )
        .await;
        assert!(listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["name"] != "git"));
    }

    #[tokio::test]
    async fn git_commit_denied_under_readonly_grant() {
        use agent_mesh_protocol::Scope;
        let repo = temp_repo();
        // fs_write empty -> GitCaveats::from_session denies stage/commit (fail-closed).
        let readonly = Caveats {
            fs_write: Scope::none(),
            ..Caveats::top()
        };
        let resp = rpc_with_caveats(
            readonly,
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 41, "method": "tools/call",
                "params": {
                    "name": "git",
                    "arguments": {
                        "op": "commit",
                        "repo": repo.path().to_str().unwrap(),
                        "message": "should be refused"
                    }
                }
            }),
        )
        .await;
        assert!(
            resp["error"].is_object(),
            "read-only grant must refuse git commit, got: {resp}"
        );
    }

    // ── tools/call — grep ───────────────────────────────────────────────────

    #[tokio::test]
    async fn grep_happy_path() {
        let ws = tempfile::TempDir::new().unwrap();
        std::fs::write(ws.path().join("a.txt"), "needle in hay\nhay only\n").unwrap();
        std::fs::write(ws.path().join("b.txt"), "more hay\nneedle again\n").unwrap();

        let resp = call_file_tool(
            ws.path(),
            fenced_to(ws.path()),
            "grep",
            serde_json::json!({ "pattern": "needle", "path": "." }),
        )
        .await;

        let text = text_of(&resp);
        let mut lines: Vec<&str> = text.lines().collect();
        lines.sort_unstable();
        assert_eq!(lines, ["a.txt:1:needle in hay", "b.txt:2:needle again"]);
    }

    #[tokio::test]
    async fn grep_no_matches() {
        let ws = tempfile::TempDir::new().unwrap();
        std::fs::write(ws.path().join("a.txt"), "nothing here\n").unwrap();

        let resp = call_file_tool(
            ws.path(),
            fenced_to(ws.path()),
            "grep",
            serde_json::json!({ "pattern": "zzz_absent" }),
        )
        .await;

        assert!(
            text_of(&resp).starts_with("no matches for zzz_absent"),
            "{resp}"
        );
    }

    // ── tools/call — edit_file ──────────────────────────────────────────────

    #[tokio::test]
    async fn edit_file_happy_path() {
        let ws = tempfile::TempDir::new().unwrap();
        let file = ws.path().join("hello.txt");
        std::fs::write(&file, "line1\nline2\n").unwrap();

        let resp = call_file_tool(
            ws.path(),
            fenced_to(ws.path()),
            "edit_file",
            serde_json::json!({
                "path": "hello.txt",
                "old_string": "line2",
                "new_string": "edited"
            }),
        )
        .await;

        assert!(resp["result"]["isError"].is_null(), "{resp}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "line1\nedited\n");
    }

    #[tokio::test]
    async fn edit_file_old_string_missing_is_a_tool_error() {
        let ws = tempfile::TempDir::new().unwrap();
        let file = ws.path().join("hello.txt");
        std::fs::write(&file, "actual\n").unwrap();

        let resp = call_file_tool(
            ws.path(),
            fenced_to(ws.path()),
            "edit_file",
            serde_json::json!({
                "path": "hello.txt",
                "old_string": "WRONG_CONTEXT",
                "new_string": "x"
            }),
        )
        .await;

        assert_eq!(resp["result"]["isError"], true, "{resp}");
        assert!(
            text_of(&resp).starts_with("error: old_string not found"),
            "{resp}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "actual\n");
    }

    // ── tools/call — unknown tool ───────────────────────────────────────────

    #[tokio::test]
    async fn unknown_tool_returns_error() {
        let resp = rpc(&serde_json::json!({
            "jsonrpc": "2.0", "id": 50, "method": "tools/call",
            "params": {
                "name": "nonexistent_tool",
                "arguments": {}
            }
        }))
        .await;

        assert!(resp["error"].is_object(), "expected error, got: {resp}");
        assert_eq!(resp["error"]["code"], -32603);
        assert!(resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown tool"));
    }

    // ── tools/call — shell_run is now Caveats-confined (P1 regression) ──────
    //
    // These prove `shell_run` ENFORCES the granted leash. They would FAIL
    // against PR #125's unconfined `sh -c` implementation, which ran any `cmd`
    // with full ambient authority and never consulted a Caveats grant.

    /// REGRESSION (P1): with a grant that includes `echo`, an in-scope `echo`
    /// RUNS under the confined shell and returns its output. Built against the
    /// agent-bridle env-seam branch (#783) the bridle ships the REAL safe-subset
    /// shell (no stub), so the in-scope command succeeds (isError unset) — the
    /// "unavailable in this build" stub error is retired.
    ///
    /// Not on Windows: see `shell_run_exec_allowlist_is_refused_on_windows`.
    #[cfg(feature = "confine")]
    #[cfg(not(windows))]
    #[tokio::test]
    async fn shell_run_in_scope_echo_succeeds() {
        let resp = rpc_with_caveats(
            echo_only_grant(),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 60, "method": "tools/call",
                "params": {
                    "name": "shell_run",
                    "arguments": { "cmd": echo_command() }
                }
            }),
        )
        .await;

        assert!(
            resp["error"].is_null(),
            "result must be in-band, not a transport error: {resp}"
        );
        let result = &resp["result"];
        assert!(
            result["isError"].as_bool() != Some(true),
            "an in-scope echo must succeed, not error: {result}"
        );
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("bridled"),
            "the in-scope echo output must be returned: {text}"
        );
    }

    /// agent-bridle 0.8 refuses a non-empty exec allowlist under Windows
    /// AppContainer: the container cannot kernel-bound which images a child
    /// launches, so the L3 admission resolves the Exec axis `Unknown` and fails
    /// closed. An allowlisted `shell_run` is refused in-band, never run
    /// unconfined (`windows-appcontainer-exec-allowlist` in
    /// `docs/security/ocap-deviations.md`). Flip this back to success when
    /// agent-bridle can admit an exec allowlist on Windows.
    #[cfg(feature = "confine")]
    #[cfg(windows)]
    #[tokio::test]
    async fn shell_run_exec_allowlist_is_refused_on_windows() {
        let resp = rpc_with_caveats(
            echo_only_grant(),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 60, "method": "tools/call",
                "params": {
                    "name": "shell_run",
                    "arguments": { "cmd": echo_command() }
                }
            }),
        )
        .await;

        assert!(
            resp["error"].is_null(),
            "result must be in-band, not a transport error: {resp}"
        );
        let result = &resp["result"];
        assert_eq!(result["isError"].as_bool(), Some(true), "{result}");
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("Exec axis") && !text.contains("bridled"),
            "the allowlisted echo must be refused on the Exec axis, not run: {text}"
        );
    }

    /// Out-of-scope `rm` is DENIED by the real safe-subset shell (env-seam
    /// branch, #783): it is not in the `echo`-only exec grant, so the confined
    /// shell refuses it with a capability denial lifted to an MCP `isError`
    /// (not the old stub "unavailable" error).
    #[cfg(feature = "confine")]
    #[cfg(unix)]
    #[tokio::test]
    async fn shell_run_out_of_scope_rm_is_denied() {
        let resp = rpc_with_caveats(
            echo_only_grant(),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 61, "method": "tools/call",
                "params": {
                    "name": "shell_run",
                    "arguments": { "cmd": "rm -rf /tmp/newt-bridle-should-not-run" }
                }
            }),
        )
        .await;

        assert!(
            resp["error"].is_null(),
            "stub result must be in-band, not a transport error: {resp}"
        );
        let result = &resp["result"];
        assert_eq!(
            result["isError"], true,
            "out-of-scope rm must surface as an MCP tool error: {result}"
        );
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("not within the granted authority"),
            "out-of-scope rm must surface a capability denial: {text}"
        );
    }

    /// REGRESSION (P1): detection is now driven by the STRUCTURED `denied`
    /// field, exercised directly against `is_denied` / `denial_reason`. This
    /// pins the contract that we read the machine-readable envelope, never
    /// parse stdout/stderr. (A regression to stderr-grepping would make these
    /// helpers ignore the `denied`/`denials` fields and break.)
    #[cfg(feature = "confine")]
    #[test]
    fn denial_detection_reads_structured_fields_not_stderr() {
        // A denial envelope: `denied: true`, even with an EMPTY stderr and a
        // stdout that merely mentions success — the structured field wins.
        let denied = serde_json::json!({
            "exit_code": 126,
            "stdout": "all good, nothing denied here",
            "stderr": "",
            "denied": true,
            "denials": [
                { "kind": "exec", "target": "rm", "reason": "rm is not within the granted authority" }
            ]
        });
        assert!(
            is_denied(&denied),
            "structured denied:true must be detected"
        );
        assert_eq!(
            denial_reason(&denied),
            "rm is not within the granted authority"
        );

        // A clean envelope whose stdout merely PRINTS denial-like words must NOT
        // be misread as a denial — the old stderr-grep hazard, now impossible.
        let clean = serde_json::json!({
            "exit_code": 0,
            "stdout": "execution denied is not within the granted authority",
            "stderr": "open denied",
        });
        assert!(
            !is_denied(&clean),
            "absence of denied:true must mean not denied, regardless of output"
        );

        // Multiple denials are joined.
        let multi = serde_json::json!({
            "denied": true,
            "denials": [
                { "kind": "exec", "target": "rm", "reason": "exec rm denied" },
                { "kind": "open", "target": "/etc/x", "reason": "open /etc/x denied" }
            ]
        });
        assert_eq!(denial_reason(&multi), "exec rm denied; open /etc/x denied");
    }

    /// REGRESSION (P1 — the exec-bypass close): an `exec`-style invocation
    /// (`rm <marker>` / `touch <marker>`) under the `echo`-only grant is DENIED
    /// AND the program genuinely does not run — proven by the marker file NOT
    /// being created. This case SLIPPED on the old `129a1adf` pin (pre
    /// exec-bypass fix), where a free-form `exec` could escape the leash; it
    /// passing here proves the bump to the hardened agent-bridle closed the
    /// bypass *through newt's shell_run*, with the denial seen via the
    /// structured field.
    #[cfg(feature = "confine")]
    #[cfg(unix)]
    #[tokio::test]
    async fn shell_run_exec_bypass_is_denied_and_program_does_not_run() {
        let tmp = tempfile::TempDir::new().unwrap();
        let marker = tmp.path().join("exec-bypass-marker");
        let marker_str = marker.to_str().unwrap();
        assert!(!marker.exists(), "precondition: marker must not exist yet");

        // `touch <marker>` exercises an out-of-scope exec that, if it ran, would
        // create the marker. Under the echo-only grant it must be refused.
        let resp = rpc_with_caveats(
            echo_only_grant(),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 65, "method": "tools/call",
                "params": {
                    "name": "shell_run",
                    "arguments": { "cmd": format!("touch {marker_str}") }
                }
            }),
        )
        .await;

        assert!(
            resp["error"].is_null(),
            "denial must be in-band, not transport: {resp}"
        );
        let result = &resp["result"];
        assert_eq!(
            result["isError"], true,
            "out-of-scope touch must be denied (isError): {result}"
        );
        // Confinement is REAL, not cosmetic: the program never ran, so the
        // marker was never created. This is the bit that would have failed on
        // the vulnerable `129a1adf` pin.
        assert!(
            !marker.exists(),
            "exec-bypass: touch must NOT have created the marker {marker_str}"
        );

        // And again with `rm` against a file we pre-create: the denial must
        // leave the file intact.
        let victim = tmp.path().join("victim");
        std::fs::write(&victim, "do not delete me").unwrap();
        let victim_str = victim.to_str().unwrap();
        let resp = rpc_with_caveats(
            echo_only_grant(),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 66, "method": "tools/call",
                "params": {
                    "name": "shell_run",
                    "arguments": { "cmd": format!("rm {victim_str}") }
                }
            }),
        )
        .await;
        assert_eq!(
            resp["result"]["isError"], true,
            "out-of-scope rm must be denied: {}",
            resp["result"]
        );
        assert!(
            victim.exists(),
            "exec-bypass: rm must NOT have deleted the victim {victim_str}"
        );
    }

    /// A path-separator command (`/bin/rm`) is DENIED by the real safe-subset
    /// shell (env-seam branch, #783): the program is not in the `echo`-only exec
    /// grant, so the confined shell refuses it with a capability denial lifted to
    /// an MCP `isError` (not the old stub "unavailable" error).
    #[cfg(feature = "confine")]
    #[cfg(unix)]
    #[tokio::test]
    async fn shell_run_bin_rm_path_separator_is_denied() {
        let resp = rpc_with_caveats(
            echo_only_grant(),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 62, "method": "tools/call",
                "params": {
                    "name": "shell_run",
                    "arguments": { "cmd": "/bin/rm -rf /tmp/newt-bridle-should-not-run" }
                }
            }),
        )
        .await;

        let result = &resp["result"];
        assert_eq!(
            result["isError"], true,
            "path-separator rm must surface as an MCP tool error: {result}"
        );
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("not within the granted authority"),
            "path-separator rm must surface a capability denial: {text}"
        );
    }

    /// A missing `cmd` is an in-band tool error (matching the leash-denial
    /// shape), not a transport fault.
    #[cfg(feature = "confine")]
    #[tokio::test]
    async fn shell_run_missing_cmd_is_in_band_error() {
        let resp = rpc_with_caveats(
            echo_only_grant(),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 63, "method": "tools/call",
                "params": { "name": "shell_run", "arguments": {} }
            }),
        )
        .await;

        assert!(
            resp["error"].is_null(),
            "should be in-band, not transport: {resp}"
        );
        assert_eq!(resp["result"]["isError"], true);
        assert!(resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("cmd"));
    }

    /// The `shell_run` tools/list description now advertises the confinement.
    #[cfg(feature = "confine")]
    #[tokio::test]
    async fn shell_run_description_notes_caveats_confinement() {
        let resp = rpc(&serde_json::json!({
            "jsonrpc": "2.0", "id": 64, "method": "tools/list", "params": {}
        }))
        .await;
        let tools = resp["result"]["tools"].as_array().unwrap();
        let shell = tools
            .iter()
            .find(|t| t["name"] == "shell_run")
            .expect("shell_run present");
        let desc = shell["description"].as_str().unwrap();
        assert!(
            desc.contains("CAVEATS-CONFINED") || desc.to_lowercase().contains("caveats"),
            "shell_run description should note Caveats confinement: {desc}"
        );
    }

    // ── without `confine`: neither shell_run nor web_fetch ───────────────────────────────
    //
    // In-process like the tests above: an in-memory server, a leash chosen by the test and
    // no process, file or network. They compile only without `confine`, so only the
    // confine-off test step (ci.yml's lean job, and `just check`, which mirrors it) runs them.

    /// A server built without `confine` never advertises a tool it cannot run.
    #[cfg(not(feature = "confine"))]
    #[tokio::test]
    async fn lean_catalog_omits_the_confined_tools() {
        let resp = rpc_in(
            std::path::Path::new("/never/read/workspace"),
            Caveats::top(),
            &serde_json::json!({
                "jsonrpc": "2.0", "id": 70, "method": "tools/list", "params": {}
            }),
        )
        .await;
        let names: Vec<&str> = resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for tool in FILE_TOOLS.into_iter().chain(["git", "goal_run"]) {
            assert!(names.contains(&tool), "{tool} missing from {names:?}");
        }
        // Exactly those: the file tools, `git` and `goal_run`.
        assert_eq!(names.len(), FILE_TOOLS.len() + 2, "{names:?}");
        assert!(!names.contains(&"shell_run"), "{names:?}");
        assert!(!names.contains(&"web_fetch"), "{names:?}");
    }

    /// A call to either confined tool reaches no shell and no fetch: there is nothing to
    /// reach, so the name falls through to the JSON-RPC "unknown tool" error.
    #[cfg(not(feature = "confine"))]
    #[tokio::test]
    async fn lean_call_to_a_confined_tool_is_an_unknown_tool() {
        for (tool, arguments) in [
            ("shell_run", serde_json::json!({ "cmd": "echo hi" })),
            (
                "web_fetch",
                serde_json::json!({ "url": "http://example.invalid/" }),
            ),
        ] {
            let resp = rpc_in(
                std::path::Path::new("/never/read/workspace"),
                Caveats::top(),
                &serde_json::json!({
                    "jsonrpc": "2.0", "id": 71, "method": "tools/call",
                    "params": { "name": tool, "arguments": arguments }
                }),
            )
            .await;
            assert_eq!(resp["error"]["code"], -32603, "{tool}: {resp}");
            assert_eq!(
                resp["error"]["message"],
                format!("unknown tool: {tool}"),
                "{tool}: {resp}"
            );
            assert!(resp["result"].is_null(), "{tool}: {resp}");
        }
    }

    // ── parse_tier — unit tests ─────────────────────────────────────────────

    #[test]
    fn parse_tier_canonical_names() {
        assert_eq!(parse_tier("FAST").unwrap(), Tier::Fast);
        assert_eq!(parse_tier("STANDARD").unwrap(), Tier::Standard);
        assert_eq!(parse_tier("COMPLEX").unwrap(), Tier::Complex);
        assert_eq!(parse_tier("REVIEW").unwrap(), Tier::Review);
    }

    #[test]
    fn parse_tier_is_case_insensitive() {
        assert_eq!(parse_tier("fast").unwrap(), Tier::Fast);
        assert_eq!(parse_tier("Complex").unwrap(), Tier::Complex);
    }

    #[test]
    fn parse_tier_rejects_unknown() {
        let err = parse_tier("BOGUS").unwrap_err().to_string();
        assert!(err.contains("invalid tier"), "got: {err}");
        assert!(err.contains("BOGUS"), "got: {err}");
    }
}
