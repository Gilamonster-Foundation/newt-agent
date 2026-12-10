use super::*;

#[test]
fn exact_http_hosts_are_normalized_and_deduplicated() {
    let entries = [
        McpServerEntry {
            name: "one".into(),
            enabled: true,
            model_access: false,
            suppress_import: false,
            transport: TransportKind::Http,
            command: None,
            args: vec![],
            env: BTreeMap::new(),
            url: Some("https://BROKER.Example.test:8443/mcp".into()),
            headers: BTreeMap::new(),
            login_argv: Vec::new(),
            request_timeout_secs: None,
            oauth_client_id: None,
            oauth_scopes: None,
            oauth_resource: None,
            oauth_callback_port: None,
            oauth_callback_path: None,
            trust: McpTrust::Trusted,
            origin: None,
        },
        McpServerEntry {
            name: "two".into(),
            url: Some("https://broker.example.test/other".into()),
            ..stdio_entry("two", None)
        },
        McpServerEntry {
            name: "disabled".into(),
            enabled: false,
            model_access: false,
            suppress_import: false,
            transport: TransportKind::Http,
            command: None,
            args: vec![],
            env: BTreeMap::new(),
            url: Some("https://disabled.example.test/mcp".into()),
            headers: BTreeMap::new(),
            login_argv: Vec::new(),
            request_timeout_secs: None,
            oauth_client_id: None,
            oauth_scopes: None,
            oauth_resource: None,
            oauth_callback_port: None,
            oauth_callback_path: None,
            trust: McpTrust::Trusted,
            origin: None,
        },
    ];
    let mut entries = entries;
    entries[1].transport = TransportKind::Http;
    assert_eq!(
        imported_http_hosts(&entries).unwrap(),
        vec!["broker.example.test"]
    );
}

#[test]
fn http_url_is_canonicalized_once_for_persistence_and_grants() {
    let mut entry = McpServerEntry {
        name: "one".into(),
        enabled: true,
        model_access: false,
        suppress_import: false,
        transport: TransportKind::Http,
        command: None,
        args: vec![],
        env: BTreeMap::new(),
        url: Some("https://BÜCHER.example:443/mcp".into()),
        headers: BTreeMap::new(),
        login_argv: Vec::new(),
        request_timeout_secs: None,
        oauth_client_id: None,
        oauth_scopes: None,
        oauth_resource: None,
        oauth_callback_port: None,
        oauth_callback_path: None,
        trust: McpTrust::Trusted,
        origin: None,
    };
    let host = canonicalize_import_http_url(&mut entry).unwrap().unwrap();
    assert_eq!(host, "xn--bcher-kva.example");
    assert_eq!(
        entry.url.as_deref(),
        Some("https://xn--bcher-kva.example/mcp")
    );
    assert_eq!(imported_http_hosts(&[entry]).unwrap(), [host]);
}

#[test]
fn import_url_validation_is_independent_of_network_grants_and_rejects_fragments() {
    for url in [
        "ftp://example.test/mcp",
        "https://user:never-echo-this@example.test/mcp",
        "https://example.test/mcp?auth=never-echo-this",
        "https://example.test/mcp#access_token=never-echo-this",
    ] {
        let entry = McpServerEntry {
            name: "review".into(),
            enabled: true,
            model_access: false,
            suppress_import: false,
            transport: TransportKind::Http,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            url: Some(url.into()),
            headers: BTreeMap::new(),
            login_argv: Vec::new(),
            request_timeout_secs: None,
            oauth_client_id: None,
            oauth_scopes: None,
            oauth_resource: None,
            oauth_callback_port: None,
            oauth_callback_path: None,
            trust: McpTrust::Untrusted,
            origin: None,
        };
        let mut entry = entry;
        let error = canonicalize_import_http_url(&mut entry).unwrap_err();
        assert!(!error.to_string().contains("never-echo-this"));
    }
}

#[test]
fn the_cross_file_refusal_grants_a_paused_copy_once_it_is_enabled() {
    // #3062 review (R4-2): the refusal told the operator to grant the host of
    // a copy that stays paused, the grant F2 withholds and R3-8 words as
    // "once it is enabled". Both now give that one wording.
    let entry = McpServerEntry {
        transport: TransportKind::Http,
        url: Some("https://review.example.test/mcp".into()),
        ..stdio_entry("review", None)
    };
    let refusal = |enabled: bool| {
        let copy = McpServerEntry {
            enabled,
            model_access: false,
            suppress_import: false,
            ..entry.clone()
        };
        let (breakout, target) = (Path::new("mcp.toml"), Path::new("config.toml"));
        cross_file_refusal(&entry, Some(&copy), false, false, breakout, target).unwrap()
    };
    let grant =
        "grant the exact hostname review.example.test in trusted [tui.permissions] net of config.toml.";
    let paused = refusal(false);
    assert!(
        paused.contains(&format!("settings, then once it is enabled, {grant}")),
        "{paused}"
    );
    let live = refusal(true);
    assert!(live.contains(&format!("settings, then {grant}")), "{live}");
}
