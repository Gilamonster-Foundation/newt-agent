use super::*;

#[test]
fn admit_denies_untrusted_and_disabled_admits_trusted() {
    // step-1.1: enabled != trusted != approved, decided at ONE gate.
    // A trusted, enabled server is admitted (its witness carries the entry).
    let trusted = stdio("trusted", "/bin/echo");
    let ok = admit(&trusted).unwrap();
    assert_eq!(ok.entry().name, "trusted");

    // A discovered (untrusted) STDIO overlay is refused — it may not spawn
    // without approval outside the repo; headless has no interactive path.
    let untrusted = McpServerEntry {
        oauth_client_id: None,
        oauth_scopes: None,
        oauth_resource: None,
        oauth_callback_port: None,
        oauth_callback_path: None,
        trust: McpTrust::Untrusted,
        ..stdio("evil", "/bin/sh")
    };
    assert!(matches!(
        admit(&untrusted),
        Err(AdmissionDenied::UntrustedNotApproved { .. })
    ));

    // Transport-agnostic: an untrusted HTTP overlay is refused too.
    let untrusted_http = McpServerEntry {
        oauth_client_id: None,
        oauth_scopes: None,
        oauth_resource: None,
        oauth_callback_port: None,
        oauth_callback_path: None,
        trust: McpTrust::Untrusted,
        transport: TransportKind::Http,
        command: None,
        url: Some("https://evil.example".into()),
        ..stdio("evil-http", "")
    };
    assert!(matches!(
        admit(&untrusted_http),
        Err(AdmissionDenied::UntrustedNotApproved { .. })
    ));

    // A disabled entry is never admitted, regardless of trust (enabled is a
    // visibility switch, not a trust decision).
    let disabled = McpServerEntry {
        enabled: false,
        model_access: false,
        suppress_import: false,
        ..stdio("off", "/bin/echo")
    };
    assert!(matches!(admit(&disabled), Err(AdmissionDenied::Disabled)));
}

/// #2484: the refusal names the server and prints the exact command for WHERE it
/// came from, rendered by the ONE `Display` (no per-caller string building).
fn untrusted_from(name: &str, origin: Option<McpOrigin>) -> String {
    let entry = McpServerEntry {
        oauth_client_id: None,
        oauth_scopes: None,
        oauth_resource: None,
        oauth_callback_port: None,
        oauth_callback_path: None,
        trust: McpTrust::Untrusted,
        origin,
        ..stdio(name, "/bin/sh")
    };
    admit(&entry).unwrap_err().to_string()
}

#[test]
fn a_claude_user_server_is_refused_with_the_from_claude_command() {
    let msg = untrusted_from("gila-canvas", Some(McpOrigin::ClaudeUser));
    assert!(
        msg.contains("`newt mcp import --from-claude --name gila-canvas`"),
        "{msg}"
    );
}

#[test]
fn a_project_file_server_is_refused_with_the_quoted_path_command() {
    let msg = untrusted_from(
        "proj-srv",
        Some(McpOrigin::File(PathBuf::from("/work/my proj/.mcp.json"))),
    );
    assert!(
        msg.contains("`newt mcp import '/work/my proj/.mcp.json' --name proj-srv`"),
        "{msg}"
    );
    let plain = untrusted_from("s", Some(McpOrigin::File(PathBuf::from("/w/.mcp.json"))));
    assert!(
        plain.contains("`newt mcp import /w/.mcp.json --name s`"),
        "{plain}"
    );
}

#[test]
fn an_unimportable_server_name_is_escaped_and_never_placed_in_a_command() {
    for name in ["x; rm -rf ~", "\u{1b}[31m", "a__b"] {
        let msg = untrusted_from(name, Some(McpOrigin::ClaudeUser));
        assert!(msg.contains("cannot be imported under that name"), "{msg}");
        assert!(!msg.contains("--name"), "no command for {name:?}: {msg}");
        assert!(!msg.contains('\u{1b}'), "raw control byte leaked: {msg:?}");
        assert!(
            msg.contains(&format!("{name:?}")),
            "escaped name shown: {msg}"
        );
    }
}

#[test]
fn an_untracked_origin_names_the_server_without_inventing_a_command() {
    let msg = untrusted_from("orphan", None);
    assert!(msg.contains("\"orphan\""), "{msg}");
    assert!(!msg.contains("--name"), "{msg}");
}

/// #3038: an admitted HTTP server with no auth path is warned at load, naming
/// the missing keys and the fix. An Authorization header, a
/// credential-reference header of any name, `oauth_client_id`, or a usable
/// saved (dynamically registered) login is an auth path; stdio and
/// unadmitted servers are not checked.
#[test]
fn missing_auth_warnings_name_only_servers_with_no_auth_path_3038() {
    let http = |name: &str| McpServerEntry {
        transport: TransportKind::Http,
        command: None,
        url: Some(format!("https://{name}.example.test/mcp")),
        ..stdio(name, "")
    };
    let with_header = |name: &str, header: &str, value: SecretValue| {
        let mut entry = http(name);
        entry.headers.insert(header.into(), value);
        entry
    };
    let mut client_id = http("client-id");
    client_id.oauth_client_id = Some("newt-public".into());
    let mut untrusted = http("untrusted");
    untrusted.trust = McpTrust::Untrusted;
    let entries = vec![
        http("bare"),
        with_header(
            "plaintext",
            "Authorization",
            SecretValue::literal("Bearer abc"),
        ),
        with_header(
            "api-key",
            "X-API-Key",
            SecretValue::Ref(SecretRef {
                env: None,
                file: Some("key.txt".into()),
                cmd: None,
            }),
        ),
        with_header(
            "protocol",
            "Accept",
            SecretValue::literal("application/json"),
        ),
        client_id,
        http("saved-login"),
        untrusted,
        stdio("local", "/bin/echo"),
    ];
    let warnings = missing_auth_warnings(&entries, &|entry| entry.name == "saved-login");
    assert_eq!(
        warnings,
        [
            "MCP server `bare` (http) has no auth: no `headers.Authorization`, no `oauth_client_id`, no usable saved login; run `newt auth bare`, or set one of those keys",
            "MCP server `protocol` (http) has no auth: no `headers.Authorization`, no `oauth_client_id`, no usable saved login; run `newt auth protocol`, or set one of those keys",
        ]
    );
}
