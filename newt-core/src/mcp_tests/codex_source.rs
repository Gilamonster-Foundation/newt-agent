use super::*;

#[test]
fn parses_codex_http_with_exact_name_and_only_credential_references() {
    let text = r#"
[mcp_servers."Case.Sensitive-name"]
url = "https://mcp.example.test/rpc"
enabled = false
bearer_token_env_var = "MCP_BEARER_TOKEN"
env_http_headers = { X-API-Key = "MCP_API_KEY", X-Trace = "TRACE_ID" }
"#;

    let got = parse_codex_mcp_toml(text);
    assert_eq!(got.len(), 1);
    let server = &got[0];
    assert_eq!(server.name, "Case.Sensitive-name");
    assert!(!server.enabled);
    assert_eq!(server.transport, TransportKind::Http);
    assert_eq!(server.url.as_deref(), Some("https://mcp.example.test/rpc"));
    assert_eq!(server.trust, McpTrust::Untrusted);
    assert_eq!(server.headers.len(), 3);
    assert_eq!(
        server.headers.get("Authorization"),
        Some(&SecretValue::literal("Bearer ${env:MCP_BEARER_TOKEN}"))
    );
    assert_eq!(
        server.headers.get("X-API-Key"),
        Some(&SecretValue::Ref(SecretRef {
            env: Some("MCP_API_KEY".into()),
            ..Default::default()
        }))
    );
    assert_eq!(
        server.headers.get("X-Trace"),
        Some(&SecretValue::Ref(SecretRef {
            env: Some("TRACE_ID".into()),
            ..Default::default()
        }))
    );
}
#[test]
fn codex_parser_reports_literal_headers_and_environment_values_without_values() {
    let text = r#"
[mcp_servers.literal-env]
command = "local-server"
env = { RUST_LOG = "debug", ACCESS_TOKEN = "literal-secret" }

[mcp_servers.literal-headers]
url = "https://mcp.example.test/rpc"
http_headers = { X-Literal = "literal-secret" }
"#;

    let got = parse_codex_mcp_toml(text);
    assert_eq!(got.len(), 2);
    assert!(got
        .iter()
        .all(|entry| entry.env.is_empty() && entry.headers.is_empty()));
    let omitted = codex_mcp_omitted_field_counts(text);
    assert_eq!(omitted["literal-env"], 2);
    assert_eq!(omitted["literal-headers"], 1);
    assert!(!format!("{omitted:?}").contains("literal-secret"));
}
#[test]
fn strict_codex_import_reports_every_rejected_entry_and_hides_syntax_source() {
    let report = parse_codex_mcp_toml_for_import(
        r#"
[mcp_servers.valid]
command = "valid-mcp"

[mcp_servers.unknown]
command = "other-mcp"
policy = "literal-value-must-not-appear"
"#,
    )
    .unwrap();
    assert_eq!(report.entries.len(), 1);
    assert_eq!(report.entries[0].name, "valid");
    assert_eq!(report.rejected.len(), 1);
    assert_eq!(report.rejected[0].name.as_deref(), Some("unknown"));
    assert_eq!(report.rejected[0].issue, McpImportIssue::UnknownField);

    let malformed = "[mcp_servers.bad]\nsecret = \"never-echo-this";
    let error = parse_codex_mcp_toml_for_import(malformed).unwrap_err();
    assert_eq!(error.to_string(), "invalid configuration syntax");
    assert!(!error.to_string().contains("never-echo-this"));
}
#[test]
fn parses_codex_environment_references_and_tool_timeout() {
    let text = r#"
[mcp_servers.local]
command = "server"
env_vars = ["ACCESS_TOKEN", { name = "TRACE_ID", source = "local" }]
tool_timeout_sec = 45

[mcp_servers.remote]
url = "https://mcp.example.test/rpc"
auth = "oauth"
tool_timeout_sec = 90
required = false
"#;

    let got = parse_codex_mcp_toml(text);
    assert_eq!(got.len(), 2);

    let local = got.iter().find(|server| server.name == "local").unwrap();
    assert_eq!(local.request_timeout_secs, Some(45));
    assert_eq!(
        local.env.get("ACCESS_TOKEN"),
        Some(&SecretValue::Ref(SecretRef {
            env: Some("ACCESS_TOKEN".into()),
            ..Default::default()
        }))
    );
    assert_eq!(
        local.env.get("TRACE_ID"),
        Some(&SecretValue::Ref(SecretRef {
            env: Some("TRACE_ID".into()),
            ..Default::default()
        }))
    );

    let remote = got.iter().find(|server| server.name == "remote").unwrap();
    assert_eq!(remote.request_timeout_secs, Some(90));
}
#[test]
fn codex_parser_rejects_startup_timeout_and_unknown_nested_env_fields() {
    let text = r#"
[mcp_servers.good]
command = "good-server"

[mcp_servers.startup-timeout]
url = "https://mcp.example.test/rpc"
startup_timeout_sec = 20

[mcp_servers.unknown-env-field]
command = "server"
env_vars = [{ name = "TOKEN", source = "local", typo = "must-not-disappear" }]
"#;

    let report = parse_codex_mcp_toml_for_import(text).unwrap();
    assert_eq!(
        report
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["good"]
    );
    assert_eq!(report.rejected.len(), 2);
    assert!(report
        .rejected
        .iter()
        .all(|entry| entry.issue == McpImportIssue::UnsupportedSemantics));
}
#[test]
fn codex_parser_rejects_remote_or_invalid_environment_references() {
    let text = r#"
[mcp_servers.good]
command = "good-server"
env_vars = ["LOCAL_TOKEN"]

[mcp_servers.remote-source]
command = "server"
env_vars = [{ name = "REMOTE_TOKEN", source = "remote" }]

[mcp_servers.unknown-source]
command = "server"
env_vars = [{ name = "TOKEN", source = "elsewhere" }]

[mcp_servers.invalid-name]
command = "server"
env_vars = ["9TOKEN"]

[mcp_servers.http-env-vars]
url = "https://mcp.example.test/rpc"
env_vars = ["TOKEN"]
"#;

    let names: Vec<String> = parse_codex_mcp_toml(text)
        .into_iter()
        .map(|server| server.name)
        .collect();
    assert_eq!(names, ["good"]);
}
#[test]
fn codex_parser_drops_ambiguous_or_unsafe_transport_shapes() {
    let text = r#"
[mcp_servers.good]
url = "https://mcp.example.test/good"

[mcp_servers.both]
url = "https://mcp.example.test/both"
command = "server"

[mcp_servers.http-with-args]
url = "https://mcp.example.test/args"
args = []

[mcp_servers.http-with-env]
url = "https://mcp.example.test/env"
env = {}

[mcp_servers.stdio-with-bearer]
command = "server"
bearer_token_env_var = "TOKEN"

[mcp_servers.stdio-with-headers]
command = "server"
http_headers = {}

[mcp_servers.args-only]
args = ["server"]

[mcp_servers.empty-url]
url = "  "

[mcp_servers.empty-command]
command = ""
"#;

    let names: Vec<String> = parse_codex_mcp_toml(text)
        .into_iter()
        .map(|server| server.name)
        .collect();
    assert_eq!(names, ["good"]);
}
#[test]
fn codex_parser_rejects_invalid_or_conflicting_credential_references() {
    let text = r#"
[mcp_servers.good]
url = "https://mcp.example.test/good"
env_http_headers = { X-API-Key = "API_KEY" }

[mcp_servers.bad-bearer-env]
url = "https://mcp.example.test/bearer"
bearer_token_env_var = "TOKEN}${cmd:bad}"

[mcp_servers.bad-header-env]
url = "https://mcp.example.test/header-env"
env_http_headers = { X-Key = "9INVALID" }

[mcp_servers.bad-header-name]
url = "https://mcp.example.test/header-name"
env_http_headers = { "Bad Header" = "TOKEN" }

[mcp_servers.duplicate-header-case]
url = "https://mcp.example.test/duplicate"
env_http_headers = { X-Key = "ONE", x-key = "TWO" }

[mcp_servers.conflicting-authorization]
url = "https://mcp.example.test/auth"
bearer_token_env_var = "TOKEN"
env_http_headers = { authorization = "OTHER_TOKEN" }

[mcp_servers.owned-host]
url = "https://mcp.example.test/host"
env_http_headers = { hOsT = "HOST_OVERRIDE" }

[mcp_servers.owned-session]
url = "https://mcp.example.test/session"
env_http_headers = { MCP-Session-ID = "SESSION_ID" }

[mcp_servers.owned-protocol]
url = "https://mcp.example.test/protocol"
env_http_headers = { mcp-protocol-version = "PROTOCOL_VERSION" }
"#;

    let names: Vec<String> = parse_codex_mcp_toml(text)
        .into_iter()
        .map(|server| server.name)
        .collect();
    assert_eq!(names, ["good"]);
}
#[test]
fn codex_parser_rejects_unsupported_widening_and_misspelled_fields() {
    let text = r#"
[mcp_servers.good]
command = "good-server"

[mcp_servers.enabled-tools]
command = "server"
enabled_tools = ["read"]

[mcp_servers.disabled-tools]
command = "server"
disabled_tools = ["write"]

[mcp_servers.required]
command = "server"
required = true

[mcp_servers.cwd]
command = "server"
cwd = "/tmp"

[mcp_servers.explicit-type]
url = "https://mcp.example.test/type"
type = "http"

[mcp_servers.chatgpt-auth]
url = "https://mcp.example.test/chatgpt"
auth = "chatgpt"

[mcp_servers.oauth]
url = "https://mcp.example.test/oauth"
oauth_client_id = "client"

[mcp_servers.oauth-resource]
url = "https://mcp.example.test/oauth-resource"
oauth_resource = "https://resource.example.test"

[mcp_servers.oauth-callback-path]
url = "https://mcp.example.test/oauth-callback-path"
oauth_callback_path = "/callback"

[mcp_servers.wrong-case]
url = "https://mcp.example.test/case"
bearerTokenEnvVar = "TOKEN"
"#;

    let names: Vec<String> = parse_codex_mcp_toml(text)
        .into_iter()
        .map(|server| server.name)
        .collect();
    // `oauth_client_id` is now a supported field (static public-client ID),
    // so the `oauth` entry survives; `oauth-resource` and `oauth-callback-path`
    // (unknown fields: each approval is newt's own configuration to set) and the
    // misspelled/widening entries are still dropped.
    assert_eq!(names, ["good", "oauth"]);
}
/// A Codex config is borrowed, so it cannot carry an OAuth approval
/// (`oauth_resource`, #3489) or a callback path pin (`oauth_callback_path`).
/// The importer knows neither key, so it rejects the whole entry as an unknown
/// field instead of importing it without the setting.
#[test]
fn codex_import_rejects_an_entry_that_carries_an_oauth_approval() {
    // Control: the entry without an approval imports.
    let plain = "[mcp_servers.gw]\nurl = \"https://mcp.example.test/gw\"\n";
    let report = parse_codex_mcp_toml_for_import(plain).unwrap();
    assert_eq!(report.entries.len(), 1);
    assert!(report.rejected.is_empty());
    let rejected_with = |key: &str, value: &str| {
        let text = format!("{plain}{key} = \"{value}\"\n");
        let report = parse_codex_mcp_toml_for_import(&text).unwrap();
        assert!(report.entries.is_empty(), "{key}: imported an entry");
        assert_eq!(report.rejected.len(), 1, "{key}");
        assert_eq!(report.rejected[0].name.as_deref(), Some("gw"), "{key}");
        assert_eq!(
            report.rejected[0].issue,
            McpImportIssue::UnknownField,
            "{key}"
        );
    };
    rejected_with("oauth_resource", "https://resource.example.test");
    rejected_with("oauth_callback_path", "/callback");
}
#[test]
fn codex_parser_drops_only_the_malformed_entry() {
    let text = r#"
[mcp_servers.before]
command = "before"

[mcp_servers.bad]
command = "bad"
args = "not-an-array"

[mcp_servers.after]
url = "https://mcp.example.test/after"
"#;

    let names: std::collections::BTreeSet<String> = parse_codex_mcp_toml(text)
        .into_iter()
        .map(|server| server.name)
        .collect();
    assert_eq!(
        names,
        std::collections::BTreeSet::from(["after".to_string(), "before".to_string()])
    );
    assert!(parse_codex_mcp_toml("not = = toml [").is_empty());
    assert!(parse_codex_mcp_toml("other = 1").is_empty());
    assert!(parse_codex_mcp_toml("mcp_servers = []").is_empty());
}
/// PR #3000 review: a malformed static client ID is refused, not adopted.
#[test]
fn codex_parser_drops_malformed_oauth_client_id() {
    let text = r#"
[mcp_servers.padded]
url = "https://mcp.example.com/mcp"
oauth_client_id = " padded "

[mcp_servers.good]
url = "https://mcp.example.com/mcp"
oauth_client_id = "public-client"
"#;
    let names: Vec<_> = parse_codex_mcp_toml(text)
        .into_iter()
        .map(|server| server.name)
        .collect();
    assert_eq!(names, ["good"]);
}

#[test]
fn strict_codex_import_records_which_keys_the_source_spelled_out() {
    // #2915 review: an explicit empty Codex field maps to the newt key it sets.
    let report = parse_codex_mcp_toml_for_import(
        "[mcp_servers.local]\ncommand = \"x\"\nargs = []\nenv_vars = []\nenabled = true\n\n\
         [mcp_servers.remote]\nurl = \"https://mcp.example.com/mcp\"\nenv_http_headers = {}\n\
         auth = \"oauth\"\n",
    )
    .unwrap();
    let keys = |name: &str| report.provided[name].iter().copied().collect::<Vec<_>>();
    assert_eq!(keys("local"), ["args", "command", "enabled", "env"]);
    assert_eq!(keys("remote"), ["headers", "url"]);
}

/// #3062 review (R3-1): the stdio branch drops a Codex `oauth_client_id`, so
/// a stdio source decides no client id. A force import of an identical stdio
/// source leaves the local entry, its client id and comment included, byte
/// for byte; an HTTP source still decides the id it carries.
#[test]
fn a_codex_stdio_client_id_is_not_a_key_the_source_decides() {
    let report = parse_codex_mcp_toml_for_import(
        "[mcp_servers.fs]\ncommand = \"/bin/true\"\noauth_client_id = \"client-A\"\n\n\
         [mcp_servers.remote]\nurl = \"https://mcp.example.test/mcp\"\n\
         oauth_client_id = \"client-A\"\n",
    )
    .unwrap();
    let keys = |name: &str| report.provided[name].iter().copied().collect::<Vec<_>>();
    assert_eq!(keys("fs"), ["command"]);
    assert_eq!(keys("remote"), ["oauth_client_id", "url"]);

    let local = "[[mcp_servers]]\nname = \"fs\"\ncommand = \"/bin/true\"\n\
                 oauth_client_id = \"client-A\" # registered by ops\n";
    let fs = report
        .entries
        .iter()
        .find(|entry| entry.name == "fs")
        .unwrap();
    assert_eq!(
        crate::config::Config::with_mcp_server_merged(local, fs, &report.provided["fs"]).unwrap(),
        local
    );
}

/// #3062 review (G8): `CODEX_IMPORT_FIELDS` decides which keys a source
/// provided and how a rejected entry is labelled, so it must name every field
/// the strict parser accepts. It is held to the serde derive itself.
#[test]
fn codex_import_fields_name_every_field_the_codex_parser_accepts() {
    let table: BTreeSet<&str> = CODEX_IMPORT_FIELDS.iter().map(|(name, _)| *name).collect();
    let accepted: BTreeSet<&str> = crate::mcp::serde_field_names::<CodexEntry>()
        .iter()
        .copied()
        .collect();
    assert_eq!(table, accepted);
}

/// #3062 review (F17): a rejected entry is labelled by its cause. A valid
/// `oauth_client_id` beside `required = true` is not an unsupported field,
/// and an invalid client id is a shape error, as in a Claude source.
#[test]
fn strict_codex_import_labels_an_entry_with_an_oauth_client_id_by_its_cause() {
    let report = parse_codex_mcp_toml_for_import(
        "[mcp_servers.required]\nurl = \"https://mcp.example.test/mcp\"\n\
         oauth_client_id = \"public-client\"\nrequired = true\n\n\
         [mcp_servers.invalid]\nurl = \"https://mcp.example.test/mcp\"\n\
         oauth_client_id = \"has space\"\n",
    )
    .unwrap();
    let issue = |name: &str| {
        report
            .rejected
            .iter()
            .find(|rejected| rejected.name.as_deref() == Some(name))
            .map(|rejected| rejected.issue)
    };
    assert_eq!(
        issue("required"),
        Some(McpImportIssue::UnsupportedSemantics)
    );
    assert_eq!(issue("invalid"), Some(McpImportIssue::InvalidShape));
}
