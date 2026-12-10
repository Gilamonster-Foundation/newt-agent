//! Tests for the interactive OAuth flow.
//!
//! A child of `oauth_flow`, so it reads that module's private items directly
//! and its `mcp_token` ancestors' too — no re-export is needed for either.

use super::*;
use newt_mcp_client::HttpNetGrantRequired;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn management_cancelled_oauth_stops_before_configuration_or_network() {
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let policy = OAuthHopPolicy::with_explicit_hosts(&newt_policy::caveats::Scope::All, &[]);
    let progress = LoginProgress::default();
    let error = run_oauth_flow_cancellable(
        "unregistered-test",
        "invalid-url",
        &ConfiguredOAuth::default(),
        &policy,
        Some(cancel),
        &progress,
    )
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "MCP login cancelled");
    // #3448: the caller can tell where the login stood.
    assert_eq!(progress.phase(), LoginPhase::Prepare);
}

/// #3448: every phase a login enters is the phase its caller reads back, and
/// the typed causes keep the text the flow reported before they were typed.
#[test]
fn login_progress_reports_the_phase_entered_and_typed_causes_keep_their_text() {
    let progress = LoginProgress::default();
    for phase in LoginPhase::ALL {
        progress.enter(phase);
        assert_eq!(progress.phase(), phase);
    }
    assert_eq!(
        TokenExchangeRefused {
            status: reqwest::StatusCode::BAD_REQUEST,
            code: Some("invalid_grant".into()),
        }
        .to_string(),
        "Token exchange failed: HTTP 400 Bad Request — OAuth error `invalid_grant`"
    );
    assert!(StaticClientNeedsIssuerParameter {
        issuer: "https://issuer.example.test".into(),
    }
    .to_string()
    .starts_with(
        "authorization server `https://issuer.example.test` does not advertise the RFC 9207"
    ));
}

/// A host-denied OAuth hop must surface as the *typed* grant cause
/// (`HttpNetGrantRequired`), not a flattened string, so the /mcp panel can
/// offer the exact-host prompt. `login_http` downcasts on this error; a
/// plain-string bail in `validate_discovery_hop_with_policy` would let it
/// pass through untyped.
#[tokio::test]
async fn host_denied_oauth_hop_surfaces_as_typed_grant_cause() {
    let policy = OAuthHopPolicy::with_explicit_hosts(&newt_core::Scope::none(), &[]);
    let error = validate_discovery_hop_with_policy(
        "https://denied.example.test/token",
        "token endpoint",
        false,
        &policy,
    )
    .unwrap_err();
    let required = error.downcast_ref::<HttpNetGrantRequired>();
    assert!(
        required.is_some(),
        "expected typed HttpNetGrantRequired, got: {error:#}"
    );
    assert_eq!(
        required.map(|r| r.host.as_str()),
        Some("denied.example.test")
    );
    assert!(!required.map(|r| r.private).unwrap_or(false));
}

/// After a resource 401, a refresh that finds no usable login leaves the plain
/// credential failure, while a refresh blocked because the token endpoint's
/// host is outside the grant carries the typed `HttpNetGrantRequired`: the
/// connect path's grant prompt downcasts it instead of reporting a missing
/// login. The real refresh functions are grounded by the real-filesystem
/// `token_host_outside_the_grant_asks_for_approval_not_login_2914`.
#[tokio::test]
async fn missing_login_stays_distinct_from_host_denial() {
    async fn after_refresh(refreshed: Result<Option<String>, RefreshRefusal>) -> anyhow::Error {
        crate::mcp::retry_http_unauthorized_once(
            Err::<(), _>(anyhow::Error::new(newt_mcp_client::HttpStatusError::new(
                401,
                "Unauthorized",
                "",
            ))),
            Some("stored".to_string()),
            || async { refreshed },
            |_| {},
            |_| async { anyhow::Ok(()) },
        )
        .await
        .err()
        .expect("no refreshed bearer, so no reconnect")
    }

    let missing = after_refresh(Ok(None)).await;
    assert!(
        missing.downcast_ref::<HttpNetGrantRequired>().is_none(),
        "{missing:#}"
    );
    assert_eq!(newt_mcp_client::http_error_status(&missing), Some(401));

    let denial = HttpNetGrantRequired {
        host: "auth.example.test".into(),
        private: false,
    };
    let denied = after_refresh(Err(RefreshRefusal::NetGrantRequired(denial.clone()))).await;
    assert_eq!(
        denied.downcast_ref::<HttpNetGrantRequired>(),
        Some(&denial),
        "{denied:#}"
    );
    assert_eq!(newt_mcp_client::http_error_status(&denied), Some(401));
}

/// Grounds the UI cancellation flag against the real callback listener: cancelling
/// must release the port, rather than leaving a detached five-minute waiter.
#[test]
fn management_cancelled_callback_releases_its_listener() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cancelled = cancel.clone();
    let waiter = std::thread::spawn(move || {
        wait_for_oauth_callback(
            listener,
            "/callback".into(),
            "expected-state".into(),
            "https://issuer.example.test".into(),
            false,
            Some(cancelled),
        )
    });
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        waiter.join().unwrap().unwrap_err().to_string(),
        "MCP login cancelled"
    );
    assert!(std::net::TcpListener::bind(address).is_ok());
}

/// Grounds the pending-job cancellation test at the real callback-to-exchange boundary.
#[tokio::test(flavor = "current_thread")]
#[ignore = "real loopback callback socket; run single-threaded"]
async fn cancelling_after_a_valid_callback_skips_exchange_and_releases_the_job_and_socket() {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
    use std::sync::{atomic::AtomicBool, Arc};
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let mut browser = TcpStream::connect(address).unwrap();
    let timeout = Duration::from_secs(5);
    browser.set_read_timeout(Some(timeout)).unwrap();
    browser
        .write_all(
            b"GET /callback?code=valid&state=expected&iss=https%3A%2F%2F192.0.2.1 HTTP/1.0\r\n\r\n",
        )
        .unwrap();
    browser.shutdown(Shutdown::Write).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&cancel);
    let callback = tokio::task::spawn_blocking(move || {
        wait_for_oauth_callback_until(
            listener,
            "/callback".into(),
            "expected".into(),
            "https://192.0.2.1".into(),
            true,
            Some(signal),
            Instant::now() + timeout,
        )
    });

    let mut mcp = crate::mcp::Mcp::empty();
    let signal = Arc::clone(&cancel);
    let (exchange, mut started) = tokio::sync::oneshot::channel();
    mcp.track_login(
        newt_core::mcp::DiscoveredMcpServer {
            entry: crate::auth_command::test_http_entry("fixture"),
            source: newt_core::mcp::McpSource::Configuration,
        },
        LoginProgress::default(),
        cancel,
        || panic!("cancelled sign-in cannot reconnect"),
        async move {
            let code = active_callback_code(callback, Some(&signal)).await?;
            exchange.send(code).unwrap();
            Ok(())
        },
    );
    // This synchronous read holds the single-thread job executor until the
    // blocking listener acknowledges the validated code and closes the socket.
    let mut response = String::new();
    browser.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    assert!(mcp.cancel_login("fixture"));
    tokio::time::timeout(timeout, async {
        while !mcp.has_finished_logins() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let [(_, result)] = mcp.take_finished_logins().try_into().unwrap();
    assert_eq!(result.unwrap_err().to_string(), "MCP login cancelled");
    assert_eq!(
        started.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    );
    assert!(!mcp.has_pending_login("fixture"));
    assert!(TcpListener::bind(address).is_ok());
}

#[test]
fn picker_shows_the_remaining_callback_time_and_then_the_exchange_phase() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let progress = LoginProgress::default();
    progress.enter(LoginPhase::Callback);
    progress
        .0
        .callback_deadline
        .set(now + Duration::from_secs(90))
        .unwrap();
    assert!(progress.pending_label(now).contains("1:30 left"));
    assert!(progress
        .pending_label(now + Duration::from_secs(91))
        .contains("0:00 left"));
    progress.enter(LoginPhase::TokenExchange);
    assert_eq!(progress.pending_label(now), "token exchange");
}

#[test]
fn pkce_verifier_and_challenge_are_distinct() {
    let p = gen_pkce().unwrap();
    assert!(!p.verifier.is_empty());
    assert!(!p.challenge.is_empty());
    assert_ne!(p.verifier, p.challenge);
    // Verifier must be base64url-safe (no + / =).
    assert!(!p.verifier.contains('+'));
    assert!(!p.verifier.contains('/'));
    assert!(!p.verifier.contains('='));
}

#[test]
fn pkce_challenge_matches_sha256_of_verifier() {
    let p = gen_pkce().unwrap();
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let expected = engine.encode(Sha256::digest(p.verifier.as_bytes()));
    assert_eq!(p.challenge, expected);
}

#[test]
fn oauth_hops_consume_the_complete_network_scope() {
    let denied = OAuthHopPolicy::new(&newt_core::Scope::none());
    let error = validate_discovery_hop_with_policy(
        "https://auth.example.test/token",
        "token endpoint",
        false,
        &denied,
    )
    .unwrap_err();
    let required = error.downcast_ref::<HttpNetGrantRequired>();
    assert!(
        required.is_some(),
        "expected typed HttpNetGrantRequired, got: {error:#}"
    );
    assert_eq!(required.map(|r| r.host.as_str()), Some("auth.example.test"));
    assert!(!required.map(|r| r.private).unwrap_or(false));

    let allowed = OAuthHopPolicy::new(&newt_core::Scope::only(["auth.example.test".to_string()]));
    assert!(validate_discovery_hop_with_policy(
        "https://auth.example.test/token",
        "token endpoint",
        false,
        &allowed,
    )
    .is_ok());
    assert!(validate_discovery_hop_with_policy(
        "https://registration.example.test/client",
        "registration endpoint",
        false,
        &allowed,
    )
    .is_err());
}

#[test]
fn oauth_hops_retain_durable_exact_host_grants_under_full_access() {
    let policy = OAuthHopPolicy::with_explicit_hosts(&newt_core::Scope::All, &["127.0.0.1".into()]);
    assert!(validate_discovery_hop_with_policy(
        "https://127.0.0.1/token",
        "token endpoint",
        false,
        &policy,
    )
    .is_ok());
    assert!(exact_host_is_approved(
        &reqwest::Url::parse("https://127.0.0.1/token").unwrap(),
        &policy,
    ));

    // Approval of one private issuer must not admit a different issuer.
    assert!(validate_discovery_hop_with_policy(
        "https://127.0.0.2/token",
        "token endpoint",
        false,
        &policy,
    )
    .is_err());
}

#[test]
fn oauth_hops_do_not_restore_durable_hosts_removed_from_the_active_scope() {
    let policy = OAuthHopPolicy::with_explicit_hosts(
        &newt_core::Scope::only(["mcp.example.test".into()]),
        &["auth.example.test".into()],
    );
    let issuer = reqwest::Url::parse("https://auth.example.test/token").unwrap();
    assert!(!exact_host_is_approved(&issuer, &policy));
    let error =
        validate_discovery_hop_with_policy(issuer.as_str(), "token endpoint", false, &policy)
            .unwrap_err();
    let required = error.downcast_ref::<HttpNetGrantRequired>();
    assert!(
        required.is_some(),
        "expected typed HttpNetGrantRequired, got: {error:#}"
    );
    assert_eq!(required.map(|r| r.host.as_str()), Some("auth.example.test"));
    assert!(!required.map(|r| r.private).unwrap_or(false));
}

#[test]
fn saved_dcr_requires_grants_response_type_and_requested_scope() {
    let base = ClientFile {
        client_id: "client".into(),
        redirect_uris: vec!["http://127.0.0.1:0/callback".into()],
        issuer: Some("https://auth.example.test".into()),
        extra: BTreeMap::from([
            ("registration_method".into(), serde_json::json!("dcr")),
            (
                "token_endpoint_auth_method".into(),
                serde_json::json!("none"),
            ),
            (
                "grant_types".into(),
                serde_json::json!(["authorization_code", "refresh_token"]),
            ),
            ("scope".into(), serde_json::json!("files:read profile")),
        ]),
    };
    assert!(dcr_registration_is_eligible(&base, Some("files:read")).is_err());
    let mut eligible = base;
    eligible
        .extra
        .insert("response_types".into(), serde_json::json!(["code"]));
    assert!(dcr_registration_is_eligible(&eligible, Some("files:read")).is_ok());
    assert!(dcr_registration_is_eligible(&eligible, Some("files:write")).is_err());
}

#[test]
fn parse_callback_extracts_code_and_state() {
    let callback =
        parse_callback("/callback?code=AUTH_CODE_HERE&state=abc123&iss=https%3A%2F%2Fauth.example");
    assert_eq!(callback.code.as_deref(), Some("AUTH_CODE_HERE"));
    assert_eq!(callback.state.as_deref(), Some("abc123"));
    assert_eq!(callback.issuer.as_deref(), Some("https://auth.example"));
}

#[test]
fn parse_callback_returns_none_for_missing_params() {
    let callback = parse_callback("/callback?error=access_denied");
    assert!(callback.code.is_none());
    assert!(callback.state.is_none());
    assert_eq!(callback.error.as_deref(), Some("access_denied"));
}

#[test]
fn urlencoding_encode_encodes_special_chars() {
    let encoded = urlencoding_encode("http://127.0.0.1:8080/callback");
    assert!(encoded.starts_with("http%3A%2F%2F127.0.0.1%3A8080%2Fcallback"));
}

#[test]
fn urlencoding_encode_leaves_unreserved_chars() {
    let s = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.~";
    assert_eq!(urlencoding_encode(s), s);
}

#[test]
fn urlencoding_decode_round_trips() {
    let original = "hello world/test+foo";
    let encoded = urlencoding_encode(original);
    let decoded = urlencoding_decode(&encoded);
    assert_eq!(decoded, original);
}

#[test]
fn protected_resource_well_known_inserts_before_a_path() {
    assert_eq!(
        protected_resource_metadata_url("https://mcp.example.test/teams/red/mcp?region=us")
            .unwrap(),
        "https://mcp.example.test/.well-known/oauth-protected-resource/teams/red/mcp?region=us"
    );
}

#[test]
fn canonical_resource_preserves_origin_path_identity() {
    let bare = validate_https_resource("https://MCP.EXAMPLE.test:443").unwrap();
    assert_eq!(
        canonical_resource_identifier("https://MCP.EXAMPLE.test:443", &bare),
        "https://mcp.example.test"
    );

    let bare_query = validate_https_resource("https://mcp.example.test?tenant=red").unwrap();
    assert_eq!(
        canonical_resource_identifier("https://mcp.example.test?tenant=red", &bare_query),
        "https://mcp.example.test?tenant=red"
    );

    let slash = validate_https_resource("https://mcp.example.test/").unwrap();
    assert_eq!(
        canonical_resource_identifier("https://mcp.example.test/", &slash),
        "https://mcp.example.test/"
    );
}

#[test]
fn production_discovery_rejects_plain_http_even_on_loopback() {
    assert!(protected_resource_metadata_url("http://127.0.0.1:9000/mcp").is_err());
    assert!(authorization_server_metadata_url("http://127.0.0.1:9001").is_err());
    assert!(resource_origin("http://127.0.0.1:9000/mcp").is_err());
}

#[test]
fn parses_resource_metadata_from_bearer_challenge() {
    let value = r#"Bearer realm="mcp", resource_metadata="https://mcp.example.test/oauth-meta""#;
    let parsed = parse_bearer_challenge(value).unwrap().unwrap();
    assert_eq!(
        parsed.resource_metadata.as_deref(),
        Some("https://mcp.example.test/oauth-meta")
    );
}

#[tokio::test]
async fn discovers_pathful_resource_then_separate_authorization_server() {
    let resource_server = MockServer::start().await;
    let authorization_server = MockServer::start().await;
    let resource = format!("{}/teams/red/mcp", resource_server.uri());
    let issuer = format!("{}/tenant/example", authorization_server.uri());

    Mock::given(method("POST"))
        .and(path("/teams/red/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/teams/red/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer],
        })))
        .expect(1)
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/.well-known/oauth-authorization-server/tenant/example",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{}/authorize", authorization_server.uri()),
            "token_endpoint": format!("{}/token", authorization_server.uri()),
            "code_challenge_methods_supported": ["S256"],
        })))
        .expect(1)
        .mount(&authorization_server)
        .await;

    let discovered = discover_oauth_meta_with_policy(&resource, true)
        .await
        .unwrap();
    assert_eq!(discovered.resource, resource);
    assert_eq!(discovered.issuer, issuer);
    resource_server.verify().await;
    authorization_server.verify().await;
}

#[tokio::test]
async fn prefers_www_authenticate_resource_metadata() {
    let resource_server = MockServer::start().await;
    let authorization_server = MockServer::start().await;
    let resource = format!("{}/mcp/project-a", resource_server.uri());
    let metadata_url = format!("{}/oauth/resource/project-a", resource_server.uri());
    let issuer = authorization_server.uri();
    let challenge = format!("Bearer resource_metadata=\"{metadata_url}\"");

    Mock::given(method("POST"))
        .and(path("/mcp/project-a"))
        .respond_with(
            ResponseTemplate::new(401).insert_header("WWW-Authenticate", challenge.as_str()),
        )
        .expect(1)
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/oauth/resource/project-a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer],
        })))
        .expect(1)
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{}/authorize", authorization_server.uri()),
            "token_endpoint": format!("{}/token", authorization_server.uri()),
            "code_challenge_methods_supported": ["S256"],
        })))
        .expect(1)
        .mount(&authorization_server)
        .await;

    let discovered = discover_oauth_meta_with_policy(&resource, true)
        .await
        .unwrap();
    assert_eq!(discovered.resource, resource);
    assert_eq!(discovered.issuer, issuer);
    resource_server.verify().await;
    authorization_server.verify().await;
}

#[tokio::test]
async fn missing_protected_resource_metadata_does_not_use_legacy_origin_fallback() {
    let server = MockServer::start().await;
    let resource = format!("{}/nested/mcp", server.uri());

    Mock::given(method("POST"))
        .and(path("/nested/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/nested/mcp"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    let error = discover_oauth_meta_with_policy(&resource, true)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("required RFC 9728 metadata"), "{error}");
    server.verify().await;
}

#[tokio::test]
async fn malformed_protected_resource_metadata_does_not_downgrade_to_legacy() {
    let server = MockServer::start().await;
    let resource = format!("{}/nested/mcp", server.uri());

    Mock::given(method("POST"))
        .and(path("/nested/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/nested/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": "https://attacker.invalid/mcp",
            "authorization_servers": [server.uri()],
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;

    let err = discover_oauth_meta_with_policy(&resource, true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("resource mismatch"), "{err:#}");
    server.verify().await;
}

#[test]
fn stored_bearer_resource_binding_is_exact_but_origin_case_is_canonical() {
    let bound = "https://MCP.EXAMPLE.test/team-a/mcp?tenant=red";
    assert!(resource_matches(
        bound,
        "https://mcp.example.test/team-a/mcp?tenant=red"
    ));
    assert!(!resource_matches(
        bound,
        "https://mcp.example.test/team-b/mcp?tenant=red"
    ));
    assert!(!resource_matches(
        bound,
        "https://mcp.example.test/team-a/mcp?tenant=blue"
    ));
    assert!(!resource_matches(
        bound,
        "https://other.example.test/team-a/mcp?tenant=red"
    ));
    assert!(!resource_matches(
        "https://mcp.example.test",
        "https://mcp.example.test/"
    ));
}

#[test]
fn challenge_parser_uses_exact_names_and_quoted_escapes() {
    let misleading = r#"Bearer realm="resource_metadata=\"https://evil.test\"", foo_resource_metadata="https://evil.test""#;
    let parsed = parse_bearer_challenge(misleading).unwrap().unwrap();
    assert!(parsed.resource_metadata.is_none());

    let valid = r#"Bearer scope="files:read files:write", resource_metadata="https://mcp.example/meta\"v2""#;
    let parsed = parse_bearer_challenge(valid).unwrap().unwrap();
    assert_eq!(parsed.scope.as_deref(), Some("files:read files:write"));
    assert_eq!(
        parsed.resource_metadata.as_deref(),
        Some("https://mcp.example/meta\"v2")
    );

    let combined = r#"Bearer resource_metadata="https://mcp.example/meta", Basic realm="legacy""#;
    let parsed = parse_bearer_challenge(combined).unwrap().unwrap();
    assert_eq!(
        parsed.resource_metadata.as_deref(),
        Some("https://mcp.example/meta")
    );
}

#[test]
fn redirect_policy_rejects_remote_plaintext_and_selects_loopback() {
    let issuer = "https://auth.example";
    let unsafe_client = ClientFile {
        client_id: "client".into(),
        redirect_uris: vec!["http://evil.example/callback".into()],
        issuer: Some(issuer.into()),
        extra: BTreeMap::new(),
    };
    assert!(callback_target(&unsafe_client, issuer, true, None).is_err());
    let missing_redirects = ClientFile {
        redirect_uris: Vec::new(),
        ..unsafe_client.clone()
    };
    assert!(callback_target(&missing_redirects, issuer, true, None).is_err());
    let omitted_port = ClientFile {
        redirect_uris: vec!["http://127.0.0.1/callback".into()],
        ..unsafe_client.clone()
    };
    assert!(callback_target(&omitted_port, issuer, true, None).is_err());

    let client = ClientFile {
        client_id: "client".into(),
        redirect_uris: vec![
            "https://app.example/callback".into(),
            "http://127.0.0.1:0/oauth/callback".into(),
        ],
        issuer: Some(issuer.into()),
        extra: BTreeMap::new(),
    };
    let target = callback_target(&client, issuer, true, None).unwrap();
    assert!(target.bind_addr.ip().is_loopback());
    assert_eq!(target.path, "/oauth/callback");
}

/// A client may carry several redirects. Under a pin the one registered for the
/// pinned path is served, not whichever usable one comes first.
#[test]
fn callback_target_serves_the_redirect_on_the_pinned_path() {
    let issuer = "https://auth.example";
    let per_issuer = format!("http://127.0.0.1:0{}", issuer_callback_path(issuer));
    let client = ClientFile {
        client_id: "client".into(),
        redirect_uris: vec![per_issuer.clone(), "http://127.0.0.1:0/callback".into()],
        issuer: Some(issuer.into()),
        extra: BTreeMap::new(),
    };
    assert_eq!(
        callback_target(&client, issuer, true, None)
            .unwrap()
            .redirect_uri,
        per_issuer,
        "unpinned, the first usable redirect"
    );
    let pinned = callback_target(&client, issuer, true, Some("/callback")).unwrap();
    assert_eq!(pinned.redirect_uri, "http://127.0.0.1:0/callback");
    assert_eq!(pinned.path, "/callback");
    let Err(refused) = callback_target(&client, issuer, true, Some("/other")) else {
        panic!("a pin that no redirect is on must be refused");
    };
    assert!(
        refused
            .to_string()
            .contains("not on the pinned callback path"),
        "{refused}"
    );
}

#[test]
fn client_registration_never_crosses_issuers() {
    let client = ClientFile {
        client_id: "client".into(),
        redirect_uris: vec![],
        issuer: Some("https://old.example".into()),
        extra: BTreeMap::new(),
    };
    assert!(bind_client_registration(client, "https://new.example", false,).is_err());
}

#[test]
fn portable_client_metadata_id_can_rebind_without_losing_registration_fields() {
    let mut extra = BTreeMap::new();
    extra.insert(
        "token_endpoint_auth_method".into(),
        serde_json::Value::String("none".into()),
    );
    extra.insert(
        "registration_method".into(),
        serde_json::Value::String("cimd".into()),
    );
    let client = ClientFile {
        client_id: "https://client.example/oauth/client.json".into(),
        redirect_uris: vec!["http://127.0.0.1:0/callback".into()],
        issuer: Some("https://old.example".into()),
        extra,
    };
    let (rebound, changed) = bind_client_registration(client, "https://new.example", true).unwrap();
    assert!(changed);
    assert_eq!(rebound.issuer.as_deref(), Some("https://new.example"));
    assert_eq!(
        rebound.extra.get("token_endpoint_auth_method"),
        Some(&serde_json::Value::String("none".into()))
    );
}

#[test]
fn issuerless_as_local_client_never_auto_binds() {
    let client = ClientFile {
        client_id: "legacy-client".into(),
        redirect_uris: vec![],
        issuer: None,
        extra: BTreeMap::new(),
    };
    assert!(bind_client_registration(client, "https://auth.example", true,).is_err());
}

#[test]
fn authorization_url_preserves_existing_query_and_adds_scope() {
    let url = build_authorization_url(
        "https://auth.example/authorize?audience=internal",
        "client id",
        "http://127.0.0.1:3456/callback",
        "challenge",
        "https://mcp.example/mcp",
        "state",
        Some("files:read files:write"),
    )
    .unwrap();
    let parsed = reqwest::Url::parse(&url).unwrap();
    let query: BTreeMap<_, _> = parsed.query_pairs().into_owned().collect();
    assert_eq!(query.get("audience").map(String::as_str), Some("internal"));
    assert_eq!(
        query.get("scope").map(String::as_str),
        Some("files:read files:write")
    );
    assert_eq!(
        query.get("resource").map(String::as_str),
        Some("https://mcp.example/mcp")
    );
}

#[test]
fn browser_url_rejects_embedded_credentials_and_preserves_public_query_parameters() {
    let authorize = "https://example.test/authorize?audience=internal";
    let resource = "https://example.test/mcp?tenant=blue";
    let redirect = "http://localhost/callback";
    let build = |endpoint, resource, client, redirect| {
        build_authorization_url(
            endpoint,
            client,
            redirect,
            "challenge",
            resource,
            "state",
            None,
        )
    };
    let signed = "https://example.test/path?client%5Fsecret=private-value";
    assert!(validate_browser_resource(signed)
        .unwrap_err()
        .is::<CredentialInBrowserUrl>());
    assert!(validate_browser_resource(resource).is_ok());
    for (endpoint, resource, client, redirect) in [
        (signed, resource, "client", redirect),
        (authorize, signed, "client", redirect),
        (authorize, resource, signed, redirect),
        (
            authorize,
            resource,
            "client",
            "http://localhost/callback?token=private-value",
        ),
    ] {
        let err = build(endpoint, resource, client, redirect).unwrap_err();
        assert!(err.is::<CredentialInBrowserUrl>());
        assert!(!format!("{err:#}").contains("private-value"));
    }
    let pairs = query_pairs(&build(authorize, resource, "client", redirect).unwrap());
    assert_eq!(pairs["audience"], "internal");
    assert_eq!(pairs["resource"], resource);
    assert_eq!(pairs["state"], "state");
    assert_eq!(pairs["code_challenge"], "challenge");
}

#[test]
fn oauth_url_diagnostics_hide_credentials() {
    let signed = "https://example.test/mcp?token=private-value";
    let invalid = "https://user:private-value@example.test/auth";
    let fragment = "https://example.test/mcp#access_token=private-value";
    for message in [
        approved_resource_notice(fragment, fragment, fragment),
        resource_mismatch_error(fragment, false, fragment, fragment).to_string(),
        approved_resource_notice(signed, signed, signed),
        resource_mismatch_error(signed, false, signed, signed).to_string(),
        validate_https_resource(invalid).unwrap_err().to_string(),
        validate_https_endpoint(invalid, "authorization endpoint")
            .unwrap_err()
            .to_string(),
    ] {
        assert!(!message.contains("private-value"), "{message}");
    }
}

#[test]
fn authorization_response_enforces_issuer_before_error() {
    let mismatch = CallbackParams {
        state: Some("state".into()),
        issuer: Some("https://attacker.example".into()),
        error: Some("attacker-controlled-description".into()),
        ..CallbackParams::default()
    };
    let error = validate_authorization_response(&mismatch, "state", "https://auth.example", true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("issuer mismatch"));
    assert!(!error.contains("attacker-controlled-description"));

    let absent = CallbackParams {
        state: Some("state".into()),
        code: Some("code".into()),
        ..CallbackParams::default()
    };
    assert!(
        validate_authorization_response(&absent, "state", "https://auth.example", true).is_err()
    );
}

#[test]
fn callback_request_parser_requires_get_and_an_origin_form_target() {
    assert_eq!(
        callback_request_target("GET /callback?code=x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap(),
        "/callback?code=x"
    );
    assert!(callback_request_target("POST /callback HTTP/1.1\r\n\r\n").is_err());
    assert!(
        callback_request_target("GET https://attacker.example/callback HTTP/1.1\r\n\r\n").is_err()
    );
}

#[test]
fn saved_as_local_issuer_is_the_only_authorization_server_candidate() {
    let client = ClientFile {
        client_id: "registered-client".into(),
        redirect_uris: vec![],
        issuer: Some("https://second.example".into()),
        extra: BTreeMap::new(),
    };
    assert_eq!(
        order_authorization_servers(
            vec![
                "https://first.example".into(),
                "https://second.example".into(),
            ],
            Some(&client),
            false,
        )
        .unwrap(),
        vec!["https://second.example"]
    );
    assert!(order_authorization_servers(
        vec!["https://first.example".into()],
        Some(&client),
        false
    )
    .is_err());
    assert_eq!(
        order_authorization_servers(vec!["https://first.example".into()], Some(&client), true)
            .unwrap(),
        vec!["https://first.example"]
    );
}

#[test]
fn scope_step_up_preserves_prior_grants_without_duplicates() {
    assert_eq!(
        merge_scopes(Some("files:write profile"), Some("files:read profile")),
        Some("files:write profile files:read".into())
    );
}

#[test]
fn production_discovery_rejects_private_literal_hops() {
    assert!(validate_discovery_hop("https://127.0.0.1/oauth", "issuer", false).is_err());
    assert!(validate_discovery_hop("https://10.0.0.1/oauth", "issuer", false).is_err());
    assert!(validate_discovery_hop("https://auth.example/oauth", "issuer", false).is_ok());
}

#[tokio::test]
async fn falls_back_from_path_to_root_protected_resource_metadata() {
    let server = MockServer::start().await;
    let resource = format!("{}/nested/mcp", server.uri());
    let issuer = server.uri();
    Mock::given(method("POST"))
        .and(path("/nested/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/nested/mcp"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer],
            "scopes_supported": ["files:read"]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{}/authorize", server.uri()),
            "token_endpoint": format!("{}/token", server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .mount(&server)
        .await;
    let discovered = discover_oauth_meta_with_policy(&resource, true)
        .await
        .unwrap();
    assert_eq!(discovered.scope.as_deref(), Some("files:read"));
    server.verify().await;
}

#[tokio::test]
async fn supports_external_challenge_metadata_and_challenge_scope_priority() {
    let resource_server = MockServer::start().await;
    let metadata_server = MockServer::start().await;
    let authorization_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let metadata_url = format!("{}/resource-meta", metadata_server.uri());
    let issuer = authorization_server.uri();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(
            ResponseTemplate::new(401).insert_header(
                "WWW-Authenticate",
                format!("Bearer resource_metadata=\"{metadata_url}\", scope=\"challenge:scope\"")
                    .as_str(),
            ),
        )
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/resource-meta"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer],
            "scopes_supported": ["metadata:scope"]
        })))
        .mount(&metadata_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{}/authorize", authorization_server.uri()),
            "token_endpoint": format!("{}/token", authorization_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .mount(&authorization_server)
        .await;
    let discovered = discover_oauth_meta_with_policy(&resource, true)
        .await
        .unwrap();
    assert_eq!(discovered.scope.as_deref(), Some("challenge:scope"));
}

#[tokio::test]
async fn falls_back_to_oidc_discovery_for_pathful_issuer() {
    let resource_server = MockServer::start().await;
    let authorization_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let issuer = format!("{}/tenant/a", authorization_server.uri());
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer]
        })))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server/tenant/a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": format!("{}/wrong-tenant", authorization_server.uri()),
            "authorization_endpoint": format!("{}/authorize", authorization_server.uri()),
            "token_endpoint": format!("{}/token", authorization_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .expect(1)
        .mount(&authorization_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/openid-configuration/tenant/a"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{}/authorize", authorization_server.uri()),
            "token_endpoint": format!("{}/token", authorization_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .expect(1)
        .mount(&authorization_server)
        .await;
    let discovered = discover_oauth_meta_with_policy(&resource, true)
        .await
        .unwrap();
    assert_eq!(discovered.issuer, issuer);
    authorization_server.verify().await;
}

#[tokio::test]
async fn falls_back_to_path_appended_oidc_discovery() {
    let resource_server = MockServer::start().await;
    let authorization_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let issuer = format!("{}/tenant/a", authorization_server.uri());
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer]
        })))
        .mount(&resource_server)
        .await;
    for missing in [
        "/.well-known/oauth-authorization-server/tenant/a",
        "/.well-known/openid-configuration/tenant/a",
    ] {
        Mock::given(method("GET"))
            .and(path(missing))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&authorization_server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/tenant/a/.well-known/openid-configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{}/authorize", authorization_server.uri()),
            "token_endpoint": format!("{}/token", authorization_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .expect(1)
        .mount(&authorization_server)
        .await;
    let discovered = discover_oauth_meta_with_policy(&resource, true)
        .await
        .unwrap();
    assert_eq!(discovered.issuer, issuer);
    authorization_server.verify().await;
}

#[tokio::test]
async fn selects_the_first_usable_advertised_authorization_server() {
    let resource_server = MockServer::start().await;
    let unusable_server = MockServer::start().await;
    let usable_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let unusable_issuer = unusable_server.uri();
    let usable_issuer = usable_server.uri();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [unusable_issuer, usable_issuer]
        })))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": unusable_issuer,
            "authorization_endpoint": format!("{}/authorize", unusable_server.uri()),
            "token_endpoint": format!("{}/token", unusable_server.uri()),
            "code_challenge_methods_supported": ["plain"]
        })))
        .expect(1)
        .mount(&unusable_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": usable_issuer,
            "authorization_endpoint": format!("{}/authorize", usable_server.uri()),
            "token_endpoint": format!("{}/token", usable_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .expect(1)
        .mount(&usable_server)
        .await;
    let discovered = discover_oauth_meta_with_policy(&resource, true)
        .await
        .unwrap();
    assert_eq!(discovered.issuer, usable_issuer);
    unusable_server.verify().await;
    usable_server.verify().await;
}

#[tokio::test]
async fn excessive_advertised_authorization_servers_are_rejected() {
    let resource_server = MockServer::start().await;
    let issuer_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let issuers: Vec<String> = (0..=MAX_ADVERTISED_AUTHORIZATION_SERVERS)
        .map(|index| format!("{}/tenant/{index}", issuer_server.uri()))
        .collect();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": issuers
        })))
        .mount(&resource_server)
        .await;

    let error = discover_oauth_meta_with_policy(&resource, true)
        .await
        .expect_err("an over-long authorization_servers list must be refused");
    let rendered = format!("{error:#}");
    assert!(
        rendered.contains("above the limit"),
        "unexpected error: {rendered}"
    );
    // Rejected, not truncated: not one candidate is contacted.
    assert!(
        issuer_server
            .received_requests()
            .await
            .expect("recorded requests")
            .is_empty(),
        "an over-long list must not produce any issuer discovery traffic"
    );
}

#[tokio::test]
async fn discovery_walks_every_failing_candidate_up_to_the_limit() {
    let resource_server = MockServer::start().await;
    let failing_server = MockServer::start().await;
    let usable_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let usable_issuer = usable_server.uri();
    let mut issuers: Vec<String> = (0..MAX_ADVERTISED_AUTHORIZATION_SERVERS - 1)
        .map(|index| format!("{}/tenant/{index}", failing_server.uri()))
        .collect();
    issuers.push(usable_issuer.clone());
    assert_eq!(issuers.len(), MAX_ADVERTISED_AUTHORIZATION_SERVERS);

    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": issuers
        })))
        .mount(&resource_server)
        .await;
    // `failing_server` has no matching mocks, so every metadata URL 404s.
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": usable_issuer,
            "authorization_endpoint": format!("{}/authorize", usable_server.uri()),
            "token_endpoint": format!("{}/token", usable_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .expect(1)
        .mount(&usable_server)
        .await;

    // A full-width advertised set is still honoured end to end: the bound
    // rejects excess, it does not narrow legitimate failover.
    let discovered = discover_oauth_meta_with_policy(&resource, true)
        .await
        .expect("the last candidate must still be reached");
    assert_eq!(discovered.issuer, usable_issuer);
    usable_server.verify().await;
}

#[tokio::test]
async fn stalling_issuer_candidates_cannot_outlive_the_discovery_budget() {
    let resource_server = MockServer::start().await;
    let first_server = MockServer::start().await;
    let second_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [first_server.uri(), second_server.uri()]
        })))
        .mount(&resource_server)
        .await;
    for server in [&first_server, &second_server] {
        Mock::given(method("GET"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_secs(60))
                    .set_body_json(serde_json::json!({})),
            )
            .mount(server)
            .await;
    }

    let budget = DiscoveryBudget::new(std::time::Duration::from_millis(300));
    let error = discover_oauth_meta_within_budget(&resource, true, &budget)
        .await
        .expect_err("stalling candidates must not stall discovery forever");
    let rendered = format!("{error:#}");
    assert!(rendered.contains("budget"), "unexpected error: {rendered}");
    // Aggregate, not per-request: the second candidate never gets its own
    // fresh timeout once the shared budget is gone. The error text and the
    // request counts below carry that; a `< 20 s` stopwatch on a 300 ms
    // budget asserted nothing and kept a clock in the unit tier.
    assert!(
        second_server
            .received_requests()
            .await
            .expect("recorded requests")
            .is_empty(),
        "an exhausted budget must not fund another candidate"
    );
}

#[tokio::test]
async fn exhausted_discovery_budget_fails_closed_before_any_hop() {
    let resource_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let budget = DiscoveryBudget::new(std::time::Duration::ZERO);
    assert!(budget.is_exhausted());

    let error = discover_oauth_meta_within_budget(&resource, true, &budget)
        .await
        .expect_err("an exhausted budget must fail closed");
    assert!(
        format!("{error:#}").contains("budget"),
        "unexpected error: {error:#}"
    );
    assert!(
        resource_server
            .received_requests()
            .await
            .expect("recorded requests")
            .is_empty(),
        "no external work may start once the budget is gone"
    );
}

#[tokio::test]
async fn unregistered_client_skips_pkce_server_without_dcr() {
    let resource_server = MockServer::start().await;
    let first_server = MockServer::start().await;
    let dcr_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let first_issuer = first_server.uri();
    let dcr_issuer = dcr_server.uri();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [first_issuer, dcr_issuer]
        })))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": first_issuer,
            "authorization_endpoint": format!("{}/authorize", first_server.uri()),
            "token_endpoint": format!("{}/token", first_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .expect(1)
        .mount(&first_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": dcr_issuer,
            "authorization_endpoint": format!("{}/authorize", dcr_server.uri()),
            "token_endpoint": format!("{}/token", dcr_server.uri()),
            "registration_endpoint": format!("{}/register", dcr_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .expect(1)
        .mount(&dcr_server)
        .await;
    let discovered = discover_oauth_meta_for_client_with_policy(
        &resource,
        true,
        None,
        true,
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    assert_eq!(discovered.issuer, dcr_issuer);
    first_server.verify().await;
    dcr_server.verify().await;
}

#[tokio::test]
async fn reusable_saved_client_does_not_require_dynamic_registration() {
    let resource_server = MockServer::start().await;
    let authorization_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let issuer = authorization_server.uri();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer]
        })))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{}/authorize", authorization_server.uri()),
            "token_endpoint": format!("{}/token", authorization_server.uri()),
            "code_challenge_methods_supported": ["S256"],
            "authorization_response_iss_parameter_supported": true
        })))
        .expect(1)
        .mount(&authorization_server)
        .await;
    let client = ClientFile {
        client_id: "existing-public-client".into(),
        redirect_uris: vec!["http://127.0.0.1:0/callback".into()],
        issuer: Some(issuer.clone()),
        extra: BTreeMap::new(),
    };

    let discovered = discover_oauth_meta_for_client_with_policy(
        &resource,
        true,
        Some(&client),
        true,
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    assert_eq!(discovered.issuer, issuer);
    assert!(discovered.registration_endpoint.is_none());
    authorization_server.verify().await;
}

#[tokio::test]
async fn unusable_bound_issuer_falls_back_to_an_advertised_dcr_server() {
    let resource_server = MockServer::start().await;
    let old_server = MockServer::start().await;
    let replacement_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let old_issuer = old_server.uri();
    let replacement_issuer = replacement_server.uri();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [old_issuer, replacement_issuer]
        })))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": old_issuer,
            "authorization_endpoint": format!("{}/authorize", old_server.uri()),
            "token_endpoint": format!("{}/token", old_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .expect(1)
        .mount(&old_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": replacement_issuer,
            "authorization_endpoint": format!("{}/authorize", replacement_server.uri()),
            "token_endpoint": format!("{}/token", replacement_server.uri()),
            "registration_endpoint": format!("{}/register", replacement_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .expect(1)
        .mount(&replacement_server)
        .await;
    let client = ClientFile {
        client_id: "old-client".into(),
        redirect_uris: vec!["http://127.0.0.1:0/callback".into()],
        issuer: Some(old_issuer.clone()),
        extra: BTreeMap::new(),
    };

    let discovered = discover_oauth_meta_for_client_with_policy(
        &resource,
        true,
        Some(&client),
        true,
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    assert_eq!(discovered.issuer, replacement_issuer);
    assert!(discovered.registration_endpoint.is_some());
    old_server.verify().await;
    replacement_server.verify().await;
}

#[tokio::test]
async fn unsupported_cimd_client_selects_dcr_replacement() {
    let resource_server = MockServer::start().await;
    let authorization_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let issuer = authorization_server.uri();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer]
        })))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{}/authorize", authorization_server.uri()),
            "token_endpoint": format!("{}/token", authorization_server.uri()),
            "registration_endpoint": format!("{}/register", authorization_server.uri()),
            "code_challenge_methods_supported": ["S256"],
            "authorization_response_iss_parameter_supported": true
        })))
        .expect(1)
        .mount(&authorization_server)
        .await;
    let client = ClientFile {
        client_id: "https://client.example.test/oauth/client.json".into(),
        redirect_uris: vec!["http://127.0.0.1:0/callback".into()],
        issuer: Some(issuer.clone()),
        extra: BTreeMap::from([
            ("registration_method".into(), serde_json::json!("cimd")),
            (
                "token_endpoint_auth_method".into(),
                serde_json::json!("none"),
            ),
        ]),
    };

    let discovered = discover_oauth_meta_for_client_with_policy(
        &resource,
        true,
        Some(&client),
        true,
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    assert!(discovered.registration_endpoint.is_some());
    assert!(
        resolve_client_registration(
            Some(client),
            &discovered,
            None,
            None,
            true,
            &test_oauth_policy(),
        )
        .await
        .is_err(),
        "the unmounted DCR endpoint proves unsupported CIMD was not reused"
    );
    authorization_server.verify().await;
}

#[tokio::test]
async fn invalid_cimd_id_skips_no_dcr_server_for_later_dcr_candidate() {
    let resource_server = MockServer::start().await;
    let first_server = MockServer::start().await;
    let dcr_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let first_issuer = first_server.uri();
    let dcr_issuer = dcr_server.uri();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [first_issuer, dcr_issuer]
        })))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": first_issuer,
            "authorization_endpoint": format!("{}/authorize", first_server.uri()),
            "token_endpoint": format!("{}/token", first_server.uri()),
            "code_challenge_methods_supported": ["S256"],
            "authorization_response_iss_parameter_supported": true,
            "client_id_metadata_document_supported": true
        })))
        .expect(1)
        .mount(&first_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": dcr_issuer,
            "authorization_endpoint": format!("{}/authorize", dcr_server.uri()),
            "token_endpoint": format!("{}/token", dcr_server.uri()),
            "registration_endpoint": format!("{}/register", dcr_server.uri()),
            "code_challenge_methods_supported": ["S256"]
        })))
        .expect(1)
        .mount(&dcr_server)
        .await;
    let client = ClientFile {
        client_id: "not-an-https-metadata-document".into(),
        redirect_uris: vec!["http://127.0.0.1:0/callback".into()],
        issuer: Some(first_issuer),
        extra: BTreeMap::from([
            ("registration_method".into(), serde_json::json!("cimd")),
            (
                "token_endpoint_auth_method".into(),
                serde_json::json!("none"),
            ),
        ]),
    };

    let discovered = discover_oauth_meta_for_client_with_policy(
        &resource,
        true,
        Some(&client),
        true,
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    assert_eq!(discovered.issuer, dcr_issuer);
    first_server.verify().await;
    dcr_server.verify().await;
}

#[tokio::test]
async fn rejects_authorization_server_without_s256() {
    let server = MockServer::start().await;
    let resource = format!("{}/mcp", server.uri());
    let issuer = server.uri();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer]
        })))
        .mount(&server)
        .await;
    for path_value in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/openid-configuration",
    ] {
        Mock::given(method("GET"))
            .and(path(path_value))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": issuer,
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri())
            })))
            .mount(&server)
            .await;
    }
    let error = discover_oauth_meta_with_policy(&resource, true)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("S256"), "{error}");
}

#[test]
fn stale_scopes_are_not_carried_across_resource_or_issuer_bindings() {
    let mut extra = BTreeMap::new();
    extra.insert("scope".into(), serde_json::json!("old:admin"));
    let token = TokenFile {
        access_token: "access".into(),
        refresh_token: None,
        expires_at: None,
        resource: Some("https://mcp.example/old".into()),
        issuer: Some("https://auth.example/old".into()),
        extra,
    };
    let metadata = MetaFile {
        resource: "https://mcp.example/old".into(),
        approved_resource: None,
        issuer: "https://auth.example/old".into(),
        authorization_endpoint: None,
        token_endpoint: "https://auth.example/old/token".into(),
        code_challenge_methods_supported: vec!["S256".into()],
        authorization_response_iss_parameter_supported: false,
        extra: BTreeMap::new(),
    };
    assert_eq!(
        prior_scope_for_binding(
            Some(&token),
            Some(&metadata),
            "https://mcp.example/old",
            "https://auth.example/old"
        )
        .as_deref(),
        Some("old:admin")
    );
    assert!(prior_scope_for_binding(
        Some(&token),
        Some(&metadata),
        "https://mcp.example/new",
        "https://auth.example/old"
    )
    .is_none());
    assert!(prior_scope_for_binding(
        Some(&token),
        Some(&metadata),
        "https://mcp.example/old",
        "https://auth.example/new"
    )
    .is_none());
}

#[test]
fn unbound_or_partially_bound_scopes_cannot_widen_explicit_oauth() {
    let resource = "https://mcp.example/team/mcp";
    let issuer = "https://auth.example";
    let metadata = MetaFile {
        resource: resource.into(),
        approved_resource: None,
        issuer: issuer.into(),
        authorization_endpoint: None,
        token_endpoint: format!("{issuer}/token"),
        code_challenge_methods_supported: vec!["S256".into()],
        authorization_response_iss_parameter_supported: false,
        extra: BTreeMap::new(),
    };
    let scoped_token = |resource_binding: Option<&str>, issuer_binding: Option<&str>| TokenFile {
        access_token: "access".into(),
        refresh_token: None,
        expires_at: None,
        resource: resource_binding.map(str::to_owned),
        issuer: issuer_binding.map(str::to_owned),
        extra: BTreeMap::from([("scope".into(), serde_json::json!("admin"))]),
    };

    for token in [
        scoped_token(None, None),
        scoped_token(Some(resource), None),
        scoped_token(None, Some(issuer)),
    ] {
        assert!(
            prior_scope_for_binding(Some(&token), Some(&metadata), resource, issuer).is_none(),
            "an unbound or partially bound token must not widen explicit OAuth scopes"
        );
    }
}

#[test]
fn duplicate_issuer_and_hostile_callback_error_are_rejected_safely() {
    let duplicate = parse_callback(
        "/callback?state=s&code=c&iss=https%3A%2F%2Fauth.example&iss=https%3A%2F%2Fauth.example",
    );
    assert!(
        validate_authorization_response(&duplicate, "s", "https://auth.example", true).is_err()
    );

    let hostile = CallbackParams {
        state: Some("s".into()),
        issuer: Some("https://auth.example".into()),
        error: Some("bad\r\nsecret=value".into()),
        ..CallbackParams::default()
    };
    let message = validate_authorization_response(&hostile, "s", "https://auth.example", true)
        .unwrap_err()
        .to_string();
    assert_eq!(message, "OAuth authorization was rejected");
}

#[tokio::test]
async fn callback_error_reaches_the_picker_only_after_validation_and_allow_listing() {
    let issuer = "https://192.0.2.1";
    let entry = crate::auth_command::test_http_entry("docs");
    let server = newt_core::mcp::DiscoveredMcpServer {
        entry: entry.clone(),
        source: newt_core::mcp::McpSource::UserMcpFile,
    };
    let mut mcp = crate::mcp::Mcp::empty();
    for (code, state, expected_issuer, shown) in [
        ("server_error", "fixture-state", issuer, true),
        ("fixture-unknown", "fixture-state", issuer, false),
        ("server_error", "wrong-state", issuer, false),
        ("server_error", "fixture-state", "https://192.0.2.2", false),
    ] {
        let target = format!("/fixture-callback?state=fixture-state&code=fixture-code&error={code}&error_description=fixture-description&iss={issuer}");
        let error =
            validate_authorization_response(&parse_callback(&target), state, expected_issuer, true)
                .unwrap_err()
                .context(LoginPhase::Callback);
        mcp.track_login(
            server.clone(),
            Default::default(),
            Default::default(),
            || panic!("a rejected callback must not reconnect"),
            async { Err(error) },
        );
        while !mcp.has_finished_logins() {
            tokio::task::yield_now().await;
        }
        let [(finished, result)] = mcp.take_finished_logins().try_into().unwrap();
        let error = result.unwrap_err();
        mcp.record_login(
            &finished,
            crate::mcp_manager::failure_message(&error),
            false,
        );
        let row = (
            entry.name.clone(),
            crate::mcp_auth_state::classify(&entry, None, None),
            mcp.picker_outcome(&server),
        );
        let mut picker = String::new();
        crate::mcp_auth_panel::pick(&[row], &[], true, |prompt| {
            picker = newt_core::markup::plain::render(&prompt.definition);
            newt_policy::HumanQuestionOutcome::Cancelled
        });
        let mut replacement = server.clone();
        replacement.source = newt_core::mcp::McpSource::Configuration;
        assert!(mcp.picker_outcome(&replacement).is_none());
        assert_eq!(picker.contains("server_error"), shown, "{picker}");
        for text in [picker, error.to_string(), format!("{error:#?}")] {
            for forbidden in [
                "fixture-callback",
                "fixture-state",
                "fixture-code",
                "fixture-description",
                "fixture-unknown",
            ] {
                assert!(!text.contains(forbidden), "{text}");
            }
        }
    }
}

#[test]
fn confidential_cimd_registration_is_never_portable() {
    let mut extra = BTreeMap::new();
    extra.insert("registration_method".into(), serde_json::json!("cimd"));
    extra.insert(
        "token_endpoint_auth_method".into(),
        serde_json::json!("client_secret_basic"),
    );
    extra.insert("client_secret".into(), serde_json::json!("old-secret"));
    let client = ClientFile {
        client_id: "https://client.example/client.json".into(),
        redirect_uris: registration_redirect_uris("https://old-auth.example", None),
        issuer: Some("https://old-auth.example".into()),
        extra,
    };
    assert!(!client_is_portable_cimd(&client));
    assert!(bind_client_registration(client, "https://new-auth.example", true).is_err());
}

#[tokio::test]
async fn mixup_defense_uses_distinct_redirect_or_requires_issuer_response() {
    let issuer = "https://auth.example";
    let discovered = DiscoveredOAuthMeta {
        resource: "https://mcp.example/mcp".into(),
        approved_resource: None,
        issuer: issuer.into(),
        authorization_endpoint: format!("{issuer}/authorize"),
        token_endpoint: format!("{issuer}/token"),
        registration_endpoint: None,
        scope: None,
        code_challenge_methods_supported: vec!["S256".into()],
        authorization_response_iss_parameter_supported: false,
        extra: BTreeMap::new(),
    };
    let as_local = ClientFile {
        client_id: "local-client".into(),
        redirect_uris: registration_redirect_uris(issuer, None),
        issuer: Some(issuer.into()),
        extra: BTreeMap::new(),
    };
    assert!(resolve_client_registration(
        Some(as_local),
        &discovered,
        None,
        None,
        false,
        &test_oauth_policy(),
    )
    .await
    .is_ok());

    let mut extra = BTreeMap::new();
    extra.insert("registration_method".into(), serde_json::json!("cimd"));
    extra.insert(
        "token_endpoint_auth_method".into(),
        serde_json::json!("none"),
    );
    let portable = ClientFile {
        client_id: "https://client.example/client.json".into(),
        redirect_uris: vec!["http://127.0.0.1:0/callback".into()],
        issuer: Some(issuer.into()),
        extra,
    };
    let error = resolve_client_registration(
        Some(portable),
        &discovered,
        None,
        None,
        false,
        &test_oauth_policy(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("RFC 9207"), "{error}");
}

#[tokio::test]
async fn legacy_client_is_safely_re_registered_with_refresh_and_scope_contract() {
    let server = MockServer::start().await;
    let issuer = server.uri();
    let redirects = registration_redirect_uris(&issuer, None);
    Mock::given(method("POST"))
        .and(path("/register"))
        .and(body_json(serde_json::json!({
            "redirect_uris": redirects,
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "client_name": "newt-agent",
            "scope": "files:read profile"
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "client_id": "new-public-client",
            "redirect_uris": registration_redirect_uris(&issuer, None),
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "scope": "profile files:read"
        })))
        .expect(1)
        .mount(&server)
        .await;
    let legacy: ClientFile = serde_json::from_value(serde_json::json!({
        "client_id": "legacy-client",
        "redirect_uris": ["http://127.0.0.1:0/callback"]
    }))
    .unwrap();
    let discovered = DiscoveredOAuthMeta {
        resource: "https://mcp.example/mcp".into(),
        approved_resource: None,
        issuer: issuer.clone(),
        authorization_endpoint: format!("{issuer}/authorize"),
        token_endpoint: format!("{issuer}/token"),
        registration_endpoint: Some(format!("{issuer}/register")),
        scope: Some("files:read profile".into()),
        code_challenge_methods_supported: vec!["S256".into()],
        authorization_response_iss_parameter_supported: false,
        extra: BTreeMap::new(),
    };
    let (registered, migrated) = resolve_client_registration(
        Some(legacy),
        &discovered,
        discovered.scope.as_deref(),
        None,
        true,
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    assert!(migrated);
    assert_eq!(registered.client_id, "new-public-client");
    assert_eq!(
        callback_target(&registered, &issuer, false, None)
            .unwrap()
            .path,
        issuer_callback_path(&issuer)
    );
    server.verify().await;
}

#[tokio::test]
async fn issuer_bound_localhost_redirect_is_re_registered_before_use() {
    let server = MockServer::start().await;
    let issuer = server.uri();
    let redirects = registration_redirect_uris(&issuer, None);
    Mock::given(method("POST"))
        .and(path("/register"))
        .and(body_json(serde_json::json!({
            "redirect_uris": redirects,
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "client_name": "newt-agent"
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "client_id": "replacement-public-client",
            "redirect_uris": registration_redirect_uris(&issuer, None),
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let stored = ClientFile {
        client_id: "bound-but-unusable".into(),
        redirect_uris: vec!["http://localhost:0/callback".into()],
        issuer: Some(issuer.clone()),
        extra: BTreeMap::new(),
    };
    let discovered = DiscoveredOAuthMeta {
        resource: "https://mcp.example/mcp".into(),
        approved_resource: None,
        issuer: issuer.clone(),
        authorization_endpoint: format!("{issuer}/authorize"),
        token_endpoint: format!("{issuer}/token"),
        registration_endpoint: Some(format!("{issuer}/register")),
        scope: None,
        code_challenge_methods_supported: vec!["S256".into()],
        authorization_response_iss_parameter_supported: true,
        extra: BTreeMap::new(),
    };

    let (registered, migrated) = resolve_client_registration(
        Some(stored),
        &discovered,
        None,
        None,
        true,
        &test_oauth_policy(),
    )
    .await
    .unwrap();

    assert!(migrated);
    assert_eq!(registered.client_id, "replacement-public-client");
    assert!(callback_target(&registered, &issuer, false, None).is_ok());
    server.verify().await;
}

#[tokio::test]
async fn issuer_mismatched_saved_client_is_re_registered_when_dcr_is_available() {
    let server = MockServer::start().await;
    let issuer = server.uri();
    Mock::given(method("POST"))
        .and(path("/register"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "client_id": "issuer-safe-replacement",
            "redirect_uris": registration_redirect_uris(&issuer, None),
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let stored = ClientFile {
        client_id: "old-issuer-client".into(),
        redirect_uris: vec!["http://127.0.0.1:0/callback".into()],
        issuer: Some("https://old-auth.example.test".into()),
        extra: BTreeMap::new(),
    };
    let discovered = DiscoveredOAuthMeta {
        resource: "https://mcp.example.test/mcp".into(),
        approved_resource: None,
        issuer: issuer.clone(),
        authorization_endpoint: format!("{issuer}/authorize"),
        token_endpoint: format!("{issuer}/token"),
        registration_endpoint: Some(format!("{issuer}/register")),
        scope: None,
        code_challenge_methods_supported: vec!["S256".into()],
        authorization_response_iss_parameter_supported: true,
        extra: BTreeMap::new(),
    };

    let (registered, migrated) = resolve_client_registration(
        Some(stored),
        &discovered,
        None,
        None,
        true,
        &test_oauth_policy(),
    )
    .await
    .unwrap();

    assert!(migrated);
    assert_eq!(registered.client_id, "issuer-safe-replacement");
    assert_eq!(registered.issuer.as_deref(), Some(issuer.as_str()));
    server.verify().await;
}

#[tokio::test]
async fn dcr_rejects_rfc7591_confidential_default() {
    let server = MockServer::start().await;
    let issuer = server.uri();
    Mock::given(method("POST"))
        .and(path("/register"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "client_id": "ambiguous-client",
            "redirect_uris": registration_redirect_uris(&issuer, None),
            "grant_types": ["authorization_code", "refresh_token"]
        })))
        .mount(&server)
        .await;
    let error = register_public_client(
        &format!("{issuer}/register"),
        registration_redirect_uris(&issuer, None),
        &issuer,
        None,
        true,
        &test_oauth_policy(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("client_secret_basic"), "{error}");
}

#[tokio::test]
async fn dcr_rejects_a_response_that_omits_redirect_uris() {
    let server = MockServer::start().await;
    let issuer = server.uri();
    Mock::given(method("POST"))
        .and(path("/register"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "client_id": "missing-redirect-contract",
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"]
        })))
        .mount(&server)
        .await;
    let error = register_public_client(
        &format!("{issuer}/register"),
        registration_redirect_uris(&issuer, None),
        &issuer,
        None,
        true,
        &test_oauth_policy(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("omitted redirect_uris"), "{error}");
}

/// A protected resource on a loopback mock that advertises `issuers`.
async fn resource_advertising(issuers: &[String]) -> (MockServer, String) {
    let resource_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": issuers
        })))
        .mount(&resource_server)
        .await;
    (resource_server, resource)
}

/// Serve usable metadata for the issuer at `server`, at `well_known`, with
/// the token endpoint at `token_endpoint`.
async fn serve_issuer_metadata(server: &MockServer, well_known: &str, token_endpoint: &str) {
    let issuer = server.uri();
    Mock::given(method("GET"))
        .and(path(well_known))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": token_endpoint,
            "code_challenge_methods_supported": ["S256"]
        })))
        .mount(server)
        .await;
}

/// Asserts `error` carries the typed public-host denial for `denied.example.test`
/// under the aggregate discovery summary.
fn assert_typed_denial_under_aggregate(error: &anyhow::Error) {
    let required = error.downcast_ref::<HttpNetGrantRequired>();
    assert!(
        required.is_some(),
        "expected typed HttpNetGrantRequired to survive aggregation, got: {error:#}"
    );
    assert_eq!(
        required.map(|r| r.host.as_str()),
        Some("denied.example.test")
    );
    assert!(!required.map(|r| r.private).unwrap_or(false));
    assert!(
        error
            .to_string()
            .starts_with("no advertised authorization server passed discovery"),
        "{error:#}"
    );
}

const RFC8414: &str = "/.well-known/oauth-authorization-server";
const OIDC: &str = "/.well-known/openid-configuration";

/// Advertised issuers can sit on different hosts: a denied first candidate must
/// not stop discovery from selecting a later one on a permitted host.
#[tokio::test]
async fn host_denied_issuer_does_not_stop_a_later_permitted_candidate() {
    let permitted = MockServer::start().await;
    serve_issuer_metadata(&permitted, RFC8414, &format!("{}/token", permitted.uri())).await;
    let (_resource_server, resource) =
        resource_advertising(&["https://denied.example.test".into(), permitted.uri()]).await;
    let policy = OAuthHopPolicy::new(&newt_core::Scope::none());
    let discovered =
        discover_oauth_meta_for_client_with_policy(&resource, true, None, false, &policy)
            .await
            .expect("the permitted candidate must still be discovered");
    assert_eq!(discovered.issuer, permitted.uri());
}

/// When no candidate passes, the first host denial must survive the aggregate
/// "no advertised authorization server" error as its typed
/// `HttpNetGrantRequired` cause (the /mcp panel downcasts it to offer the
/// exact-host prompt), with every candidate's failure still in the message.
#[tokio::test]
async fn host_denied_oauth_hop_survives_metadata_aggregation() {
    let unusable = MockServer::start().await;
    let (_resource_server, resource) =
        resource_advertising(&["https://denied.example.test".into(), unusable.uri()]).await;
    let policy = OAuthHopPolicy::new(&newt_core::Scope::none());
    let error = discover_oauth_meta_for_client_with_policy(&resource, true, None, false, &policy)
        .await
        .unwrap_err();

    assert_typed_denial_under_aggregate(&error);
    assert!(
        error.to_string().contains(&unusable.uri()),
        "the aggregate must name every candidate: {error:#}"
    );
    assert!(
        !unusable
            .received_requests()
            .await
            .expect("recorded requests")
            .is_empty(),
        "the candidate after the denied one must still be tried"
    );
}

/// An allowed issuer whose metadata puts its token endpoint on a denied host:
/// with no usable metadata alternative, the typed denial survives both the
/// per-issuer metadata aggregate and the issuer aggregate.
#[tokio::test]
async fn host_denied_token_endpoint_survives_metadata_aggregation() {
    let issuer = MockServer::start().await;
    serve_issuer_metadata(&issuer, RFC8414, "https://denied.example.test/token").await;
    let (_resource_server, resource) = resource_advertising(&[issuer.uri()]).await;
    let policy = OAuthHopPolicy::new(&newt_core::Scope::none());
    let error = discover_oauth_meta_for_client_with_policy(&resource, true, None, false, &policy)
        .await
        .unwrap_err();

    assert_typed_denial_under_aggregate(&error);
}

/// A denied endpoint in one metadata document must not stop the search: a later
/// metadata location for the same issuer that is usable still wins.
#[tokio::test]
async fn host_denied_token_endpoint_falls_back_to_a_usable_metadata_alternative() {
    let issuer = MockServer::start().await;
    serve_issuer_metadata(&issuer, RFC8414, "https://denied.example.test/token").await;
    let usable_token = format!("{}/token", issuer.uri());
    serve_issuer_metadata(&issuer, OIDC, &usable_token).await;
    let (_resource_server, resource) = resource_advertising(&[issuer.uri()]).await;
    let policy = OAuthHopPolicy::new(&newt_core::Scope::none());
    let discovered =
        discover_oauth_meta_for_client_with_policy(&resource, true, None, false, &policy)
            .await
            .expect("the usable metadata alternative must be selected");
    assert_eq!(discovered.token_endpoint, usable_token);
}

/// A protected resource whose authorization server has NO dynamic client
/// registration endpoint and advertises `files:read files:write`.
async fn static_client_fixture(iss_supported: bool) -> (MockServer, MockServer, String) {
    let resource_server = MockServer::start().await;
    let authorization_server = MockServer::start().await;
    let resource = format!("{}/mcp", resource_server.uri());
    let issuer = authorization_server.uri();
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": resource,
            "authorization_servers": [issuer],
            "scopes_supported": ["files:read", "files:write"]
        })))
        .mount(&resource_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{}/authorize", authorization_server.uri()),
            "token_endpoint": format!("{}/token", authorization_server.uri()),
            "code_challenge_methods_supported": ["S256"],
            "authorization_response_iss_parameter_supported": iss_supported
        })))
        .mount(&authorization_server)
        .await;
    (resource_server, authorization_server, resource)
}

fn static_config(scopes: Option<&str>, callback_port: Option<u16>) -> ConfiguredOAuth {
    ConfiguredOAuth {
        client_id: Some("public-client-abc123".into()),
        scopes: scopes.map(str::to_string),
        callback_port,
        ..ConfiguredOAuth::default()
    }
}

fn query_pairs(url: &str) -> BTreeMap<String, String> {
    reqwest::Url::parse(url)
        .unwrap()
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

/// PR #3000 review (P1): with fresh state, discovery rejected an issuer
/// without a DCR endpoint before the static-client branch could run, so a
/// configured static client ID never reached the authorization URL.
#[tokio::test]
async fn fresh_static_client_without_dcr_reaches_authorization_url() {
    let (_resource_server, _authorization_server, resource) = static_client_fixture(true).await;
    let (discovered, client, scope) = select_oauth_client(
        &resource,
        true,
        None,
        None,
        None,
        &static_config(None, None),
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    assert!(discovered.registration_endpoint.is_none());
    assert!(discovered.authorization_endpoint.ends_with("/authorize"));
    let callback = callback_target(
        &client,
        &discovered.issuer,
        discovered.authorization_response_iss_parameter_supported,
        None,
    )
    .unwrap();
    // The loopback fixture is plain HTTP; the URL builder (rightly) demands
    // HTTPS, so build against an HTTPS endpoint of the same shape.
    let url = build_authorization_url(
        "https://auth.example.com/authorize",
        &client.client_id,
        &callback.redirect_uri,
        "challenge",
        &discovered.resource,
        "state",
        scope.as_deref(),
    )
    .unwrap();
    let query = query_pairs(&url);
    assert_eq!(query["client_id"], "public-client-abc123");
    assert_eq!(query["code_challenge_method"], "S256");
}

/// PR #3000 review (P1): pinned `oauth.scopes` restrict the request; the
/// discovered `files:write` must not be requested.
#[tokio::test]
async fn pinned_scopes_replace_discovered_scopes() {
    let (_resource_server, _authorization_server, resource) = static_client_fixture(true).await;
    let (_, _, scope) = select_oauth_client(
        &resource,
        true,
        None,
        None,
        None,
        &static_config(Some("files:read"), None),
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    assert_eq!(scope.as_deref(), Some("files:read"));
}

/// PR #3000 review (P2): a static client uses its registered callback
/// (`http://localhost:PORT/callback`, Claude's documented form), not an
/// invented `/callback/newt-<hash>` path.
#[tokio::test]
async fn static_client_uses_registered_localhost_callback() {
    let (_resource_server, _authorization_server, resource) = static_client_fixture(true).await;
    let (discovered, client, _) = select_oauth_client(
        &resource,
        true,
        None,
        None,
        None,
        &static_config(None, Some(8080)),
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    let callback = callback_target(
        &client,
        &discovered.issuer,
        discovered.authorization_response_iss_parameter_supported,
        None,
    )
    .unwrap();
    assert_eq!(callback.redirect_uri, "http://localhost:8080/callback");
    assert_eq!(callback.path, "/callback");
    assert_eq!(
        callback.bind_addr,
        std::net::SocketAddr::from(([127, 0, 0, 1], 8080))
    );
}

/// The shared `/callback` path is not issuer-distinct, so the RFC 9207 `iss`
/// response parameter is the remaining mix-up defense: refuse without it.
#[tokio::test]
async fn static_client_requires_issuer_response_parameter() {
    let (_resource_server, _authorization_server, resource) = static_client_fixture(false).await;
    let error = select_oauth_client(
        &resource,
        true,
        None,
        None,
        None,
        &static_config(None, None),
        &test_oauth_policy(),
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("RFC 9207"), "{error:#}");
}

/// A public client can register the issuer-derived path before discovery, with
/// or without RFC 9207. An advertised response parameter remains mandatory,
/// and a returned parameter must match even when it was optional.
#[tokio::test]
async fn static_issuer_bound_callback_accepts_only_its_authorization_response() {
    for advertises_iss in [false, true] {
        let (_resource_server, authorization_server, resource) =
            static_client_fixture(advertises_iss).await;
        let issuer = authorization_server.uri();
        let path = issuer_callback_path(&issuer);
        let configured = ConfiguredOAuth {
            callback_path: Some(path.clone()),
            ..static_config(Some("files:read"), Some(8080))
        };
        let (discovered, client, scope) = select_oauth_client(
            &resource,
            true,
            None,
            None,
            None,
            &configured,
            &test_oauth_policy(),
        )
        .await
        .unwrap();
        assert_eq!(client.client_id, "public-client-abc123");
        assert_eq!(discovered.issuer, issuer);
        assert_eq!(scope.as_deref(), Some("files:read"));
        let callback =
            callback_target(&client, &discovered.issuer, advertises_iss, Some(&path)).unwrap();
        assert_eq!(
            callback.redirect_uri,
            format!("http://localhost:8080{path}")
        );
        assert_eq!(callback.path, path);
        assert_eq!(
            discovered.authorization_response_iss_parameter_supported,
            advertises_iss
        );
        for (returned_issuer, accepted) in [
            (None, !advertises_iss),
            (Some(issuer.as_str()), true),
            (Some("https://other.example.test"), false),
        ] {
            let mut target = format!("{path}?state=s&code=fixture-code");
            if let Some(value) = returned_issuer {
                target.push_str("&iss=");
                target.push_str(&urlencoding_encode(value));
            }
            let result = validate_authorization_response(
                &parse_callback(&target),
                "s",
                &discovered.issuer,
                discovered.authorization_response_iss_parameter_supported,
            );
            assert_eq!(result.as_deref().ok(), accepted.then_some("fixture-code"));
        }
    }
}

/// The reserved path belongs to exactly one issuer, even if an earlier
/// candidate advertises RFC 9207. That issuer cannot claim this client.
#[tokio::test]
async fn static_issuer_bound_callback_skips_another_authorization_server() {
    let (_other_resource, other, _) = static_client_fixture(true).await;
    let (_pinned_resource, pinned, _) = static_client_fixture(false).await;
    let configured = ConfiguredOAuth {
        callback_path: Some(issuer_callback_path(&pinned.uri())),
        ..static_config(None, None)
    };
    let (_resource_server, resource) = resource_advertising(&[other.uri(), pinned.uri()]).await;
    let (discovered, client, _) = select_oauth_client(
        &resource,
        true,
        None,
        None,
        None,
        &configured,
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    assert_eq!(discovered.issuer, pinned.uri());
    assert_eq!(client.issuer.as_deref(), Some(discovered.issuer.as_str()));
    let (_wrong_resource, wrong) = resource_advertising(&[other.uri()]).await;
    assert!(select_oauth_client(
        &wrong,
        true,
        None,
        None,
        None,
        &configured,
        &test_oauth_policy(),
    )
    .await
    .is_err());
}

#[tokio::test]
async fn static_shared_callback_pin_requires_advertised_issuer_support() {
    for advertises_iss in [true, false] {
        let (_resource_server, _issuer, resource) = static_client_fixture(advertises_iss).await;
        let configured = ConfiguredOAuth {
            callback_path: Some("/callback".into()),
            ..static_config(None, Some(8080))
        };
        let result = select_oauth_client(
            &resource,
            true,
            None,
            None,
            None,
            &configured,
            &test_oauth_policy(),
        )
        .await;
        if advertises_iss {
            let (_, client, _) = result.unwrap();
            assert_eq!(client.redirect_uris, ["http://localhost:8080/callback"]);
        } else {
            let error = result.unwrap_err();
            assert!(format!("{error:#}").contains("RFC 9207"), "{error:#}");
        }
    }
}

/// A saved public client can survive removal of its configured client ID.
/// Reuse must still enforce the same issuer binding as a fresh static client.
#[tokio::test]
async fn saved_static_client_retains_issuer_binding_after_configuration_changes() {
    let issuer = "https://auth.example.test";
    let own = issuer_callback_path(issuer);
    let other = issuer_callback_path("https://other.example.test");
    for (path, pin, iss_supported, eligible) in [
        (own.as_str(), Some(own.as_str()), false, true),
        (own.as_str(), None, false, false),
        ("/callback", Some("/callback"), false, false),
        ("/callback", Some("/callback"), true, true),
        (other.as_str(), Some(other.as_str()), true, false),
    ] {
        let saved = ClientFile {
            client_id: "registered-client".into(),
            redirect_uris: vec![format!("http://localhost:8080{path}")],
            issuer: Some(issuer.into()),
            extra: BTreeMap::from([
                ("registration_method".into(), serde_json::json!("static")),
                (
                    "token_endpoint_auth_method".into(),
                    serde_json::json!("none"),
                ),
            ]),
        };
        let result = resolve_client_registration(
            Some(saved),
            &discovered_for_reuse(issuer, iss_supported),
            None,
            pin,
            false,
            &test_oauth_policy(),
        )
        .await;
        assert_eq!(
            result.is_ok(),
            eligible,
            "{path}, pin {pin:?}, iss {iss_supported}: {result:?}"
        );
    }
}

/// Reusing a saved registration must bind the listener to the same redirect
/// that passed issuer separation, even with several registered URIs.
#[test]
fn cached_callback_selects_an_issuer_eligible_redirect() {
    let issuer = "https://issuer.example.test";
    let own = issuer_callback_path(issuer);
    let peer = issuer_callback_path("https://peer.example.test");
    let shared = "/callback";
    for (method, advertised, paths, expected) in [
        (
            "dcr",
            false,
            vec![peer.as_str(), shared, own.as_str()],
            Some(own.as_str()),
        ),
        ("dcr", false, vec![peer.as_str(), shared], None),
        ("dcr", true, vec![peer.as_str(), shared], Some(shared)),
        ("static", true, vec![peer.as_str()], None),
        ("static", true, vec![peer.as_str(), shared], Some(shared)),
        ("cimd", true, vec![peer.as_str()], None),
        ("cimd", true, vec![peer.as_str(), shared], Some(shared)),
        ("cimd", false, vec![own.as_str()], None),
    ] {
        let saved = ClientFile {
            client_id: "https://client.example.test/metadata".into(),
            redirect_uris: paths
                .iter()
                .map(|path| format!("http://127.0.0.1:0{path}"))
                .collect(),
            issuer: Some(issuer.into()),
            extra: BTreeMap::from([
                ("registration_method".into(), serde_json::json!(method)),
                (
                    "token_endpoint_auth_method".into(),
                    serde_json::json!("none"),
                ),
            ]),
        };
        let actual = callback_target(&saved, issuer, advertised, None)
            .ok()
            .map(|target| target.path);
        assert_eq!(
            actual.as_deref(),
            expected,
            "{method}, advertised {advertised}, {paths:?}"
        );
    }
}

/// Configuration the flow cannot honour is refused before any network I/O.
#[tokio::test]
async fn unusable_oauth_configuration_is_refused() {
    for configured in [
        ConfiguredOAuth {
            callback_port: Some(8080),
            ..ConfiguredOAuth::default()
        },
        ConfiguredOAuth {
            client_id: Some("has space".into()),
            ..ConfiguredOAuth::default()
        },
        static_config(Some("a  b"), None),
    ] {
        let error = select_oauth_client(
            "https://mcp.example.com/mcp",
            false,
            None,
            None,
            None,
            &configured,
            &test_oauth_policy(),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").starts_with("configured OAuth"),
            "{error:#}"
        );
    }
}

/// PR #3000 review round 2 (P2): discovery judged a saved DCR client against
/// the resource's advertised `files:read files:write` instead of the pinned
/// `files:read`, so a saved read-only registration was refused as "not
/// reusable" once the issuer stopped offering dynamic registration.
#[tokio::test]
async fn pinned_scopes_decide_saved_dcr_client_reuse() {
    let (_resource_server, authorization_server, resource) = static_client_fixture(true).await;
    let saved = ClientFile {
        client_id: "saved-read-only-client".into(),
        redirect_uris: vec!["http://127.0.0.1:0/callback".into()],
        issuer: Some(authorization_server.uri()),
        extra: BTreeMap::from([
            ("registration_method".into(), serde_json::json!("dcr")),
            (
                "token_endpoint_auth_method".into(),
                serde_json::json!("none"),
            ),
            (
                "grant_types".into(),
                serde_json::json!(["authorization_code", "refresh_token"]),
            ),
            ("response_types".into(), serde_json::json!(["code"])),
            ("scope".into(), serde_json::json!("files:read")),
        ]),
    };
    let (discovered, client, scope) = select_oauth_client(
        &resource,
        true,
        Some(saved),
        None,
        None,
        &ConfiguredOAuth {
            scopes: Some("files:read".into()),
            ..ConfiguredOAuth::default()
        },
        &test_oauth_policy(),
    )
    .await
    .unwrap();
    assert!(discovered.registration_endpoint.is_none());
    assert_eq!(client.client_id, "saved-read-only-client");
    assert_eq!(scope.as_deref(), Some("files:read"));
}

/// #3489: a gateway fronts the MCP server. The URL the operator configures
/// (`_front`) answers 401 and points at metadata served from another origin
/// (`_meta`), whose `resource` is neither the configured URL nor on its host.
/// A third origin is the authorization server. The first two are held only to
/// keep them listening.
struct GatewayTopology {
    _front: MockServer,
    _meta: MockServer,
    auth: MockServer,
    configured_url: String,
    metadata_url: String,
    advertised: String,
}

async fn gateway_topology() -> GatewayTopology {
    let front = MockServer::start().await;
    let meta = MockServer::start().await;
    let auth = MockServer::start().await;
    let configured_url = format!("{}/gw/app/mcp/", front.uri());
    let advertised = "https://resource.example.invalid/x/app/mcp/".to_string();
    let metadata_url = format!(
        "{}/.well-known/oauth-protected-resource/x/app/mcp/",
        meta.uri()
    );
    Mock::given(method("POST"))
        .and(path("/gw/app/mcp/"))
        .respond_with(ResponseTemplate::new(401).insert_header(
            "WWW-Authenticate",
            format!("Bearer error=\"invalid_token\", resource_metadata=\"{metadata_url}\""),
        ))
        .mount(&front)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-protected-resource/x/app/mcp/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "resource": advertised,
            "authorization_servers": [auth.uri()],
        })))
        .mount(&meta)
        .await;
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": auth.uri(),
            "authorization_endpoint": format!("{}/authorize", auth.uri()),
            "token_endpoint": format!("{}/token", auth.uri()),
            "registration_endpoint": format!("{}/register", auth.uri()),
            "code_challenge_methods_supported": ["S256"],
        })))
        .mount(&auth)
        .await;
    GatewayTopology {
        _front: front,
        _meta: meta,
        auth,
        configured_url,
        metadata_url,
        advertised,
    }
}

async fn discover_gateway(
    topology: &GatewayTopology,
    approved: Option<&str>,
) -> anyhow::Result<DiscoveredOAuthMeta> {
    discover_oauth_meta_within_budget_for_client(
        &topology.configured_url,
        true,
        None,
        true,
        &test_oauth_policy(),
        &ConfiguredOAuth {
            resource: approved.map(str::to_string),
            ..ConfiguredOAuth::default()
        },
        &DiscoveryBudget::new(OAUTH_DISCOVERY_BUDGET),
    )
    .await
}

#[tokio::test]
async fn gateway_resource_mismatch_fails_closed_and_names_the_remedy() {
    let topology = gateway_topology().await;
    let failure = discover_gateway(&topology, None).await.unwrap_err();
    assert_eq!(
        crate::mcp_manager::failure_message(&failure),
        "protected resource mismatch"
    );
    let error = failure.to_string();
    assert!(error.contains("resource mismatch"), "{error}");
    assert!(error.contains(&topology.configured_url), "{error}");
    assert!(error.contains(&topology.advertised), "{error}");
    // Where the claim was read, so the operator knows whom to ask.
    assert!(error.contains(&topology.metadata_url), "{error}");
    assert!(
        error.contains(&format!("oauth_resource = \"{}\"", topology.advertised)),
        "{error}"
    );
    // The other remedy: the advertised identifier may itself be the endpoint.
    assert!(error.contains("set `url` to it"), "{error}");
    // Fail closed: the authorization server was never consulted.
    assert!(topology.auth.received_requests().await.unwrap().is_empty());
}

#[test]
fn resource_mismatch_describes_encoded_slash_without_normalizing() {
    let endpoint = "https://192.0.2.1/mcp/gateway%2Fproxy";
    let changed = "https://192.0.2.1/mcp/gateway/proxy";
    let mut entry = crate::auth_command::test_http_entry("docs");
    entry.url = Some(endpoint.into());
    let error = resource_mismatch_error(endpoint, false, changed, endpoint);
    let mismatch = error.downcast_ref::<ResourceMismatch>().unwrap();
    assert_eq!(mismatch.approvable_resource(), Some(changed));
    let row = crate::mcp_auth::login_failure(&entry, &error);
    assert!(row.contains(changed), "{row}");
    assert!(row.contains("an encoded slash (%2F)"), "{row}");
    assert_eq!(entry.url.as_deref(), Some(endpoint));

    let hostile = "https://192.0.2.2/mcp?token=fixture";
    let error = resource_mismatch_error(endpoint, false, hostile, endpoint);
    let mismatch = error.downcast_ref::<ResourceMismatch>().unwrap();
    assert_eq!(mismatch.approvable_resource(), None);
    let row = crate::mcp_auth::login_failure(&entry, &error);
    assert!(row.contains("[redacted URL]"), "{row}");
    assert!(!row.contains(hostile), "{row}");
}

#[tokio::test]
async fn approved_resource_is_requested_while_the_login_stays_bound_to_the_dialled_url() {
    let topology = gateway_topology().await;
    let discovered = discover_gateway(&topology, Some(&topology.advertised))
        .await
        .unwrap();
    assert_eq!(discovered.issuer, topology.auth.uri());
    // What the authorization server is asked for is the approved identifier...
    assert_eq!(discovered.requested_resource(), topology.advertised);
    // ...but the login is bound to the URL that was dialled, like any other, so
    // editing `url` later withholds it.
    assert!(resource_matches(
        &discovered.resource,
        &topology.configured_url
    ));
}

/// The login is a browser round trip, so it cannot be run here; what it sends
/// and saves is built by three methods on the discovered metadata, and this
/// reads the identifier back out of each of them. An approval is what the
/// authorization URL and the code redemption ask for and what the saved
/// metadata records for a refresh; the login stays bound to the dialled URL.
/// Without one, all three name the dialled URL as before.
#[tokio::test]
async fn login_requests_and_saves_the_approved_resource_3489() {
    const REDIRECT: &str = "http://127.0.0.1:3456/callback";
    let topology = gateway_topology().await;
    let mut discovered = discover_gateway(&topology, Some(&topology.advertised))
        .await
        .unwrap();
    // The mocked authorization server is plain http on loopback, which the
    // production URL builder refuses; its endpoint is not what is under test.
    discovered.authorization_endpoint = "https://auth.example.test/authorize".into();
    // Every `resource` a request names, read back from the request itself. Each
    // request must name exactly one, so a second (the dialled URL) cannot ride
    // along behind the approved one.
    let named = |pairs: Vec<(String, String)>| -> Vec<String> {
        pairs
            .into_iter()
            .filter(|(key, _)| key == "resource")
            .map(|(_, value)| value)
            .collect()
    };
    let in_authorization_url = |d: &DiscoveredOAuthMeta| {
        let url = d
            .authorization_url("client", REDIRECT, "challenge", "state", None)
            .unwrap();
        named(
            reqwest::Url::parse(&url)
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect(),
        )
    };
    let in_code_redemption =
        |d: &DiscoveredOAuthMeta| named(d.code_exchange_form("code".into(), REDIRECT, "verifier"));

    let approved = vec![topology.advertised.clone()];
    assert_eq!(in_authorization_url(&discovered), approved);
    assert_eq!(in_code_redemption(&discovered), approved);
    // The redemption is otherwise the plain authorization-code form.
    let plain_form: Vec<(String, String)> = [
        ("grant_type", "authorization_code"),
        ("code", "code"),
        ("redirect_uri", REDIRECT),
        ("code_verifier", "verifier"),
        ("resource", topology.advertised.as_str()),
    ]
    .iter()
    .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
    .collect();
    assert_eq!(
        discovered.code_exchange_form("code".into(), REDIRECT, "verifier"),
        plain_form
    );
    // A refresh reads the approval back from what the login saved, and the
    // saved login is bound to the dialled URL, not to the approved identifier.
    let saved = discovered.saved_meta();
    assert_eq!(
        saved.approved_resource.as_deref(),
        Some(topology.advertised.as_str())
    );
    assert_eq!(saved.requested_resource(), topology.advertised);
    assert!(resource_matches(&saved.resource, &topology.configured_url));

    // Control: no approval, so every request names the dialled URL.
    discovered.approved_resource = None;
    let dialled = vec![discovered.resource.clone()];
    assert_eq!(in_authorization_url(&discovered), dialled);
    assert_eq!(in_code_redemption(&discovered), dialled);
    assert_eq!(discovered.saved_meta().approved_resource, None);
}

#[tokio::test]
async fn approved_resource_that_differs_from_advertised_fails_closed() {
    let topology = gateway_topology().await;
    let error = discover_gateway(&topology, Some("https://other.example.invalid/x/app/mcp/"))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("resource mismatch"), "{error}");
    assert!(error.contains("other.example.invalid"), "{error}");
    // The operator is told the expected value is their own approval.
    assert!(error.contains("the approved `oauth_resource`"), "{error}");
    assert!(topology.auth.received_requests().await.unwrap().is_empty());
}

/// RFC 9728 compares the resource as a plain string. An approval that differs
/// from what the server advertises by a trailing slash, a default port, the
/// case of the host or an encoded slash names a different identifier, and none
/// of them is accepted as the same one.
#[tokio::test]
async fn an_approved_resource_must_equal_the_advertised_one_exactly() {
    for near_miss in [
        "https://resource.example.invalid/x/app/mcp",
        "https://resource.example.invalid:443/x/app/mcp/",
        "https://Resource.Example.Invalid/x/app/mcp/",
        "https://resource.example.invalid/x%2Fapp/mcp/",
    ] {
        let topology = gateway_topology().await;
        let error = discover_gateway(&topology, Some(near_miss))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("resource mismatch"), "{near_miss}: {error}");
        assert!(
            topology.auth.received_requests().await.unwrap().is_empty(),
            "{near_miss}: the authorization server was consulted"
        );
    }
    // Control: the identical value passes, so the refusals above are about the
    // difference and not about the topology.
    let topology = gateway_topology().await;
    discover_gateway(&topology, Some(&topology.advertised))
        .await
        .unwrap();
}

async fn select_gateway(
    topology: &GatewayTopology,
    approved: Option<&str>,
) -> anyhow::Result<(DiscoveredOAuthMeta, ClientFile, Option<String>)> {
    select_oauth_client(
        &topology.configured_url,
        true,
        None,
        None,
        None,
        &ConfiguredOAuth {
            resource: approved.map(str::to_string),
            ..ConfiguredOAuth::default()
        },
        &test_oauth_policy(),
    )
    .await
}

/// The gateway tests above call discovery directly, but `select_oauth_client` is
/// the one production caller of it: an approval dropped on the way would fail
/// closed on every gateway-fronted server however it was configured.
#[tokio::test]
async fn select_oauth_client_carries_the_approved_resource_to_discovery_3489() {
    let topology = gateway_topology().await;
    let issuer = topology.auth.uri();
    // Control: with no approval the same call fails closed on the mismatch,
    // before the authorization server is asked for anything.
    let error = select_gateway(&topology, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("resource mismatch"), "{error}");
    assert!(topology.auth.received_requests().await.unwrap().is_empty());

    Mock::given(method("POST"))
        .and(path("/register"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "client_id": "registered-public-client",
            "redirect_uris": registration_redirect_uris(&issuer, None),
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"]
        })))
        .mount(&topology.auth)
        .await;
    let (discovered, client, _) = select_gateway(&topology, Some(&topology.advertised))
        .await
        .unwrap();
    assert_eq!(discovered.requested_resource(), topology.advertised);
    assert_eq!(client.client_id, "registered-public-client");
}

/// The advertised `resource` and the metadata URL come from the server. Hostile
/// text must not reach the terminal raw, grow the error without bound, or be
/// turned into a paste-ready approval.
#[test]
fn resource_mismatch_error_never_echoes_hostile_server_text() {
    let expected = "https://mcp.example/mcp";
    let meta_url = "https://meta.example/.well-known/oauth-protected-resource";
    for hostile in [
        "https://evil.example/\u{1b}[2J\u{7}\nrun this",
        "https://evil.example/ with space",
        "http://evil.example/plain",
        "https://user@evil.example/mcp",
        "not a url",
        // A character that would break, or change the meaning of, the TOML line
        // a paste-ready remedy builds around the value.
        "https://evil.example/a\"b",
        "https://evil.example/a\\nb",
        "https://evil.example/a`b",
        "https://evil.example/a<b>c",
        "https://evil.example/a{b|c}d^e",
    ] {
        for approved in [false, true] {
            let error = resource_mismatch_error(expected, approved, hostile, meta_url).to_string();
            assert!(
                !error.contains(['\u{1b}', '\u{7}', '\n']),
                "approved={approved}: raw control text in {error:?}"
            );
            assert!(
                !error.contains("oauth_resource ="),
                "approved={approved}: {error}"
            );
            assert!(
                error.contains("not an https URL newt can approve"),
                "approved={approved}: {error}"
            );
            // Nothing here can be pasted, so the gateway owner is the only
            // remedy. With an approval in force the ask is for the identifier
            // already approved, not for "the URL clients use".
            let (ask, not_ask) = if approved {
                (
                    "advertise the identifier you approved",
                    "the URL clients use",
                )
            } else {
                (
                    "advertise the URL clients use",
                    "the identifier you approved",
                )
            };
            assert!(error.contains(ask), "approved={approved}: {error}");
            assert!(!error.contains(not_ask), "approved={approved}: {error}");
        }
    }
    let huge = format!("https://evil.example/{}", "a".repeat(5000));
    for approved in [false, true] {
        let error = resource_mismatch_error(expected, approved, &huge, meta_url).to_string();
        assert!(
            error.len() < 600,
            "approved={approved}: {} bytes",
            error.len()
        );
        assert!(
            !error.contains("oauth_resource ="),
            "approved={approved}: {error}"
        );
    }
}

#[test]
fn resource_mismatch_error_names_the_remedies_for_an_approvable_identifier() {
    let error = resource_mismatch_error(
        "https://gateway.example/mcp",
        false,
        "https://resource.example/x/mcp",
        "https://meta.example/prm",
    )
    .to_string();
    assert!(
        error.contains("expected `https://gateway.example/mcp`, got"),
        "{error}"
    );
    assert!(error.contains("set `url` to it"), "{error}");
    assert!(
        error.contains("oauth_resource = \"https://resource.example/x/mcp\""),
        "{error}"
    );
    // What approving does, and that the value is the server's own claim.
    assert!(
        error.contains("sends the token only to this server's `url`"),
        "{error}"
    );
    let caution = error
        .find("confirm it with the gateway owner")
        .unwrap_or_else(|| panic!("no caution in {error}"));
    // The caution comes before either remedy: setting `url` to a value the
    // server supplied trusts it as much as approving it does.
    assert!(caution < error.find("set `url` to it").unwrap(), "{error}");
    assert!(
        caution < error.find("oauth_resource = ").unwrap(),
        "{error}"
    );
    // The setting goes where the server is defined, which may be config.toml.
    assert!(error.contains("or in config.toml"), "{error}");
    assert!(!error.contains("the approved"), "{error}");
}

/// Setting `url` to the advertised value helps only when that value is already
/// the form newt derives from a `url` (lower-case host, no default port), since
/// a `url` is parsed before it is compared; and never while an approval is in
/// force, because the approval is what is compared then.
#[test]
fn resource_mismatch_error_offers_url_only_when_url_could_name_the_identifier() {
    let error = |approved: bool, advertised: &str| {
        resource_mismatch_error(
            "https://gateway.example/mcp",
            approved,
            advertised,
            "https://meta.example/prm",
        )
        .to_string()
    };
    let remedy = "set `url` to it";
    // Control: an identifier in the parser's own form, nothing approved yet.
    assert!(error(false, "https://resource.example/x/mcp").contains(remedy));
    assert!(error(false, "https://resource.example").contains(remedy));
    for respelled in [
        "https://Resource.Example/x/mcp",
        "https://resource.example:443/x/mcp",
    ] {
        let error = error(false, respelled);
        assert!(!error.contains(remedy), "{error}");
        // Approving the identifier as advertised still works, and says so.
        assert!(
            error.contains(&format!("oauth_resource = \"{respelled}\"")),
            "{error}"
        );
    }
    // With an approval in force, changing the approval is the remedy.
    let approved = error(true, "https://resource.example/x/mcp");
    assert!(!approved.contains(remedy), "{approved}");
    assert!(
        approved.contains("(the approved `oauth_resource`)"),
        "{approved}"
    );
    assert!(approved.contains("change `oauth_resource`"), "{approved}");
    assert!(
        approved.contains("confirm it with the gateway owner"),
        "{approved}"
    );
}

/// The metadata URL is server text too, and in the approvable branches it is
/// printed next to a remedy, with or without an approval in force: it must
/// arrive escaped and bounded.
#[test]
fn resource_mismatch_error_escapes_a_hostile_metadata_url() {
    let expected = "https://gateway.example/mcp";
    let advertised = "https://resource.example/x/mcp";
    let hostile = "https://meta.example/\u{1b}[2J\u{7}\nforged line";
    let huge = format!("https://meta.example/{}", "a".repeat(5000));
    for approved in [false, true] {
        let error = resource_mismatch_error(expected, approved, advertised, hostile).to_string();
        assert!(
            !error.contains(['\u{1b}', '\u{7}', '\n']),
            "approved={approved}: raw control text in {error:?}"
        );
        let error = resource_mismatch_error(expected, approved, advertised, &huge).to_string();
        assert!(
            error.len() < 1000,
            "approved={approved}: {} bytes",
            error.len()
        );
    }
    let error = resource_mismatch_error(expected, false, advertised, hostile).to_string();
    assert!(
        error.contains("oauth_resource = \"https://resource.example/x/mcp\""),
        "{error}"
    );
}

/// The issuer in the notice comes from the server's metadata. A terminal
/// escape, a bell or a line break in it must not reach the operator's terminal
/// raw, and the line stays bounded.
#[test]
fn the_approved_resource_notice_never_prints_raw_server_text() {
    let approved = "https://resource.example/mcp";
    let url = "https://gateway.example/mcp";
    let hostile = "https://evil.example/\u{1b}[2J\u{7}\nforged line";
    let notice = approved_resource_notice(approved, hostile, url);
    assert!(!notice.contains(['\u{1b}', '\u{7}', '\n']), "{notice:?}");
    let huge = format!("https://evil.example/{}", "a".repeat(5000));
    assert!(approved_resource_notice(approved, &huge, url).len() < 600);
    // Control: an honest issuer is printed as itself, with both identifiers.
    let notice = approved_resource_notice(approved, "https://auth.example", url);
    assert!(notice.contains("\"https://auth.example\""), "{notice}");
    assert!(
        notice.contains(approved) && notice.contains(url),
        "{notice}"
    );
}

#[test]
fn configured_resource_must_be_an_https_identifier_without_credentials_or_fragment() {
    let prefix = "https://resource.example/";
    let at_limit = format!("{prefix}{}", "a".repeat(2048 - prefix.len()));
    let one_over = format!("{at_limit}a");
    assert_eq!((at_limit.len(), one_over.len()), (2048, 2049));
    for good in [
        "https://resource.example/x/app/mcp/",
        "https://resource.example",
        "https://resource.example:8443/mcp",
        // A character a URI never contains is fine once percent-encoded.
        "https://resource.example/a%22b",
        at_limit.as_str(),
    ] {
        assert!(newt_core::mcp::valid_oauth_resource(good), "{good}");
        // The value then passes the check a login makes of it too.
        let configured = ConfiguredOAuth {
            resource: Some(good.into()),
            ..ConfiguredOAuth::default()
        };
        assert!(validate_configured_oauth(&configured).is_ok(), "{good}");
    }
    for bad in [
        "",
        "http://resource.example/mcp",
        "https://",
        "https://user@resource.example/mcp",
        "https://resource.example/mcp#frag",
        "https://resource.example/mcp?a=b",
        "https://resource.example/ mcp",
        "https://resource.example:99999/mcp",
        "https://:443/mcp",
        "resource.example/mcp",
        // Nothing is normalized: the scheme must be written in lower case.
        "HTTPS://resource.example/mcp",
        // Visible ASCII only: the URL parser would percent-encode this byte, so
        // the URL check alone would let it through.
        "https://resource.example/caf\u{e9}",
        // Visible ASCII that RFC 3986 allows nowhere in a URI: in the
        // `oauth_resource = "..."` line an error prints, each would break the
        // TOML or change the value it names.
        "https://resource.example/a\"b",
        "https://resource.example/a<b",
        "https://resource.example/a>b",
        "https://resource.example/a\\b",
        "https://resource.example/a^b",
        "https://resource.example/a`b",
        "https://resource.example/a{b",
        "https://resource.example/a|b",
        "https://resource.example/a}b",
        one_over.as_str(),
    ] {
        assert!(!newt_core::mcp::valid_oauth_resource(bad), "{bad}");
    }
    let configured = ConfiguredOAuth {
        resource: Some("http://resource.example/mcp".into()),
        ..ConfiguredOAuth::default()
    };
    // The refusal names the setting and states the whole rule, so an operator
    // does not have to find it in the source.
    let error = validate_configured_oauth(&configured)
        .unwrap_err()
        .to_string();
    assert!(error.contains("`oauth_resource`"), "{error}");
    for part in [
        "https URL",
        "host",
        "ASCII",
        "backslashes",
        "2048 bytes",
        "query",
    ] {
        assert!(error.contains(part), "{part} missing from {error}");
    }
}

/// An authorization server that registers any public client it is asked for,
/// echoing the requested `redirect_uris`, as one that checks them only at the
/// authorize endpoint does.
async fn registering_issuer(server: &MockServer) {
    let issuer = server.uri();
    Mock::given(method("GET"))
        .and(path(RFC8414))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "registration_endpoint": format!("{issuer}/register"),
            "code_challenge_methods_supported": ["S256"]
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/register"))
        .respond_with(|request: &wiremock::Request| {
            let requested: serde_json::Value = request.body_json().unwrap();
            ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "client_id": "registered-public-client",
                "redirect_uris": requested["redirect_uris"],
                "token_endpoint_auth_method": "none",
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"]
            }))
        })
        .mount(server)
        .await;
}

async fn select_client(
    resource: &str,
    stored: Option<ClientFile>,
    configured: &ConfiguredOAuth,
) -> ClientFile {
    select_oauth_client(
        resource,
        true,
        stored,
        None,
        None,
        configured,
        &test_oauth_policy(),
    )
    .await
    .map(|(_, client, _)| client)
    .unwrap()
}

/// A server that checks `redirect_uri` against a fixed-path allow-list at the
/// authorize endpoint cannot be logged in to with newt's per-issuer callback
/// path, and `oauth_callback_path` is how an operator says so. It registers the
/// pinned path, the saved client is reused only while the pin is unchanged, and
/// on a server that does not advertise `iss` support, removing the pin restores
/// the per-issuer default.
#[tokio::test]
async fn a_pinned_callback_path_is_registered_reused_and_dropped_with_the_pin() {
    let authorization_server = MockServer::start().await;
    registering_issuer(&authorization_server).await;
    let issuer = authorization_server.uri();
    let (_resource_server, resource) = resource_advertising(std::slice::from_ref(&issuer)).await;
    let pinned = ConfiguredOAuth {
        callback_path: Some("/callback".into()),
        ..ConfiguredOAuth::default()
    };

    let client = select_client(&resource, None, &pinned).await;
    assert_eq!(client.redirect_uris, ["http://127.0.0.1:0/callback"]);
    assert_eq!(
        callback_target(&client, &issuer, false, Some("/callback"))
            .unwrap()
            .path,
        "/callback"
    );

    let reused = select_client(&resource, Some(client.clone()), &pinned).await;
    assert_eq!(reused.redirect_uris, client.redirect_uris);

    let restored = select_client(&resource, Some(client), &ConfiguredOAuth::default()).await;
    assert_eq!(
        restored.redirect_uris,
        registration_redirect_uris(&issuer, None)
    );

    let registrations = authorization_server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == "/register")
        .count();
    assert_eq!(
        registrations, 2,
        "the pinned path once, the default once; the saved client was reused in between"
    );
}

fn discovered_for_reuse(issuer: &str, iss_supported: bool) -> DiscoveredOAuthMeta {
    DiscoveredOAuthMeta {
        resource: "https://mcp.example.test/mcp".into(),
        approved_resource: None,
        issuer: issuer.into(),
        authorization_endpoint: format!("{issuer}/authorize"),
        token_endpoint: format!("{issuer}/token"),
        registration_endpoint: None,
        scope: None,
        code_challenge_methods_supported: vec!["S256".into()],
        authorization_response_iss_parameter_supported: iss_supported,
        extra: BTreeMap::from([(
            "client_id_metadata_document_supported".into(),
            serde_json::json!(true),
        )]),
    }
}

/// With no registration endpoint to fall back on, a saved client that is not
/// reused is an error, so reuse is observable as `Ok`. The saved client serves
/// only while its redirect still suits both the pin and the server.
#[tokio::test]
async fn a_saved_client_is_reused_only_while_its_redirect_still_suits_the_pin_and_the_server() {
    let issuer = "https://auth.example.test";
    let per_issuer = registration_redirect_uris(issuer, None);
    let fixed = vec!["http://127.0.0.1:0/callback".to_string()];
    // A usable per-issuer redirect beside a pinned-path one this CLI cannot
    // serve (no port): the usable one must not stand in for the pinned one.
    let unservable_pinned = vec![
        per_issuer[0].clone(),
        "http://127.0.0.1/callback".to_string(),
    ];
    // (saved redirects, pin, server advertises `iss` support, reused)
    let cases = [
        (&fixed, Some("/callback"), false, true),
        // Adding the pin re-registers, with or without `iss`.
        (&per_issuer, Some("/callback"), false, false),
        (&per_issuer, Some("/callback"), true, false),
        // A different pinned path re-registers.
        (&fixed, Some("/other"), false, false),
        (&unservable_pinned, Some("/callback"), false, false),
        // Removing the pin: a fixed path has no per-issuer separation, so it is
        // reused only when the server advertises `iss` support.
        (&fixed, None, false, false),
        (&fixed, None, true, true),
        (&per_issuer, None, false, true),
    ];
    for (redirects, pin, iss_supported, reused) in cases {
        let saved = ClientFile {
            client_id: "saved-client".into(),
            redirect_uris: redirects.clone(),
            issuer: Some(issuer.into()),
            extra: BTreeMap::new(),
        };
        let result = resolve_client_registration(
            Some(saved),
            &discovered_for_reuse(issuer, iss_supported),
            None,
            pin,
            false,
            &test_oauth_policy(),
        )
        .await;
        assert_eq!(
            result.is_ok(),
            reused,
            "saved {redirects:?}, pin {pin:?}, iss {iss_supported}: {result:?}"
        );
    }
}

/// A portable client's redirect URIs come from its metadata document, so a pin
/// is met only when the document already lists that path. Its redirects are
/// shared by every issuer, so it needs `iss` with or without a pin, and
/// discovery and registration judge it by the same rule.
#[tokio::test]
async fn a_pinned_callback_path_is_met_by_a_portable_client_only_for_its_own_path() {
    let issuer = "https://auth.example.test";
    let portable = ClientFile {
        client_id: "https://client.example.test/client.json".into(),
        redirect_uris: vec!["http://127.0.0.1:0/callback".into()],
        issuer: Some(issuer.into()),
        extra: BTreeMap::from([
            ("registration_method".into(), serde_json::json!("cimd")),
            (
                "token_endpoint_auth_method".into(),
                serde_json::json!("none"),
            ),
        ]),
    };
    // (pin, server advertises `iss` support, reused)
    for (pin, iss_supported, reused) in [
        (None, true, true),
        (None, false, false),
        (Some("/callback"), true, true),
        (Some("/callback"), false, false),
        (Some("/other"), true, false),
    ] {
        let result = resolve_client_registration(
            Some(portable.clone()),
            &discovered_for_reuse(issuer, iss_supported),
            None,
            pin,
            false,
            &test_oauth_policy(),
        )
        .await;
        assert_eq!(
            result.is_ok(),
            reused,
            "pin {pin:?}, iss {iss_supported}: {result:?}"
        );
    }
}

/// Whenever a saved client stops serving a pin, its replacement is registered
/// on the pinned path: with nothing saved, with a saved issuer-bound client, and
/// with a saved portable one. Each is a separate registration site.
#[tokio::test]
async fn a_replacement_client_is_registered_on_the_pinned_path_wherever_one_is_replaced() {
    let server = MockServer::start().await;
    registering_issuer(&server).await;
    let issuer = server.uri();
    let mut discovered = discovered_for_reuse(&issuer, false);
    discovered.registration_endpoint = Some(format!("{issuer}/register"));
    let issuer_bound = ClientFile {
        client_id: "saved-client".into(),
        redirect_uris: registration_redirect_uris(&issuer, None),
        issuer: Some(issuer.clone()),
        extra: BTreeMap::new(),
    };
    let portable = ClientFile {
        client_id: "https://client.example.test/client.json".into(),
        redirect_uris: vec!["http://127.0.0.1:0/other".into()],
        issuer: Some(issuer.clone()),
        extra: BTreeMap::from([
            ("registration_method".into(), serde_json::json!("cimd")),
            (
                "token_endpoint_auth_method".into(),
                serde_json::json!("none"),
            ),
        ]),
    };
    for (label, stored) in [
        ("nothing saved", None),
        (
            "a saved issuer-bound client on another path",
            Some(issuer_bound),
        ),
        ("a saved portable client on another path", Some(portable)),
    ] {
        let (client, registered) = resolve_client_registration(
            stored,
            &discovered,
            None,
            Some("/callback"),
            true,
            &test_oauth_policy(),
        )
        .await
        .unwrap();
        assert!(registered, "{label}");
        assert_eq!(
            client.redirect_uris,
            ["http://127.0.0.1:0/callback"],
            "{label}"
        );
    }
}

/// Discovery skips an authorization server whose saved client can be neither
/// reused nor replaced there. It must judge the saved client by the rule
/// registration uses, the pin included, or it keeps a server that registration
/// then refuses, or skips one it would have served.
#[tokio::test]
async fn discovery_reads_the_pin_when_it_judges_a_saved_client() {
    let server = MockServer::start().await;
    let issuer = server.uri();
    // No registration endpoint to replace a client with, and no `iss` support.
    serve_issuer_metadata(&server, RFC8414, &format!("{issuer}/token")).await;
    let (_resource_server, resource) = resource_advertising(std::slice::from_ref(&issuer)).await;
    let saved = |redirect: &str| ClientFile {
        client_id: "saved-client".into(),
        redirect_uris: vec![redirect.into()],
        issuer: Some(issuer.clone()),
        extra: BTreeMap::new(),
    };
    let per_issuer = registration_redirect_uris(&issuer, None).remove(0);
    let fixed = "http://127.0.0.1:0/callback";
    let pinned = ConfiguredOAuth {
        callback_path: Some("/callback".into()),
        ..ConfiguredOAuth::default()
    };
    let unpinned = ConfiguredOAuth::default();
    // (saved redirect, configuration, the saved client is kept)
    for (redirect, configured, kept) in [
        (fixed, &pinned, true),
        (per_issuer.as_str(), &pinned, false),
        (per_issuer.as_str(), &unpinned, true),
        (fixed, &unpinned, false),
    ] {
        let label = format!("saved {redirect}, pin {:?}", configured.callback_path);
        let result = select_oauth_client(
            &resource,
            true,
            Some(saved(redirect)),
            None,
            None,
            configured,
            &test_oauth_policy(),
        )
        .await;
        match result {
            Ok((discovered, client, _)) => {
                assert!(kept, "{label}: the saved client was kept");
                assert_eq!(discovered.issuer, issuer, "{label}");
                assert_eq!(client.client_id, "saved-client", "{label}");
                assert_eq!(client.redirect_uris, [redirect], "{label}");
            }
            Err(error) => {
                assert!(!kept, "{label}: the saved client was refused: {error:#}");
                // Refused for the saved client, not for some other reason.
                let error = format!("{error:#}");
                for part in [
                    "no advertised authorization server passed discovery",
                    "saved client is not reusable",
                ] {
                    assert!(error.contains(part), "{label}: {part} missing from {error}");
                }
            }
        }
    }
}

#[test]
fn configured_callback_path_must_be_a_plain_path() {
    // The bound is 128 bytes, slash included.
    let longest = format!("/{}", "a".repeat(127));
    for good in [
        "/callback",
        "/oauth/callback",
        "/a-b_c.d~e/9",
        longest.as_str(),
    ] {
        assert!(newt_core::mcp::valid_oauth_callback_path(good), "{good}");
    }
    let too_long = format!("/{}", "a".repeat(128));
    for bad in [
        "",
        "/",
        "callback",
        "/callback/",
        "//callback",
        "/a//b",
        "/./x",
        "/../x",
        "/a/..",
        "/call back",
        "/call?x=1",
        "/call#x",
        "/call%2fback",
        "/caf\u{e9}",
        "http://127.0.0.1/callback",
        too_long.as_str(),
    ] {
        assert!(!newt_core::mcp::valid_oauth_callback_path(bad), "{bad}");
    }
    let malformed = ConfiguredOAuth {
        callback_path: Some("callback".into()),
        ..ConfiguredOAuth::default()
    };
    // The refusal names the setting and states the whole rule, so an operator
    // does not have to find it in the source.
    let error = validate_configured_oauth(&malformed)
        .unwrap_err()
        .to_string();
    assert!(error.contains("`oauth_callback_path`"), "{error}");
    for part in [
        "absolute path",
        "non-empty segments",
        "ASCII letters, digits and `-._~`",
        "`.` or `..`",
        "128 bytes",
    ] {
        assert!(error.contains(part), "{part} missing from {error}");
    }
    let malformed_static = ConfiguredOAuth {
        callback_path: Some("callback".into()),
        ..static_config(None, Some(8080))
    };
    assert!(validate_configured_oauth(&malformed_static).is_err());
}

/// What a login says about the callback path. With none pinned, a rejected
/// `redirect_uri` is a page in the browser that newt never sees, so it says what
/// to try and what that costs; the trigger is no pin and a client that is not a
/// static one. With one pinned it says so, because the pin turns per-issuer
/// separation off. A static client with its default path gets no DCR hint.
#[test]
fn oauth_link_is_opt_in_and_callback_hint_is_once_per_run() {
    let issuer = "https://192.0.2.1/issuer";
    let auth = "https://192.0.2.1/authorize?state=fixture-state&client_id=fixture-client";
    let default = authorization_link_notice(issuer, auth, false);
    assert!(default.contains("192.0.2.1"), "{default}");
    assert!(default.contains("Show sign-in link"), "{default}");
    assert!(!default.contains(issuer), "{default}");
    assert!(!default.contains(auth), "{default}");
    assert!(!default.contains("fixture-state") && !default.contains("fixture-client"));
    assert!(authorization_link_notice(issuer, auth, true).contains(auth));

    let progress = LoginProgress::default();
    progress
        .0
        .authorization_link
        .set(newt_core::agent_identity::Secret::new(auth))
        .unwrap();
    progress
        .0
        .callback_deadline
        .set(std::time::Instant::now() + CALLBACK_TIMEOUT)
        .unwrap();
    assert_eq!(progress.pending_authorization_link(), None);
    progress.enter(LoginPhase::Callback);
    assert_eq!(progress.pending_authorization_link(), Some(auth));
    for view in [
        format!("{progress:?}"),
        progress.pending_label(std::time::Instant::now()),
    ] {
        assert!(!view.contains("fixture-state") && !view.contains("fixture-client"));
    }
    progress.enter(LoginPhase::TokenExchange);
    assert_eq!(progress.pending_authorization_link(), None);

    let shown = std::sync::atomic::AtomicBool::new(false);
    let client = ClientFile {
        client_id: "fixture-client".into(),
        redirect_uris: registration_redirect_uris(issuer, None),
        issuer: Some(issuer.into()),
        extra: BTreeMap::from([("registration_method".into(), serde_json::json!("dcr"))]),
    };
    let cfg = ConfiguredOAuth::default();
    assert!(callback_path_note_once("first", &cfg, &client, &shown)
        .unwrap()
        .contains("oauth_callback_path"));
    assert!(callback_path_note_once("second", &cfg, &client, &shown).is_none());
}

#[test]
fn the_callback_path_note_says_what_to_try_or_what_is_pinned() {
    let client = |method: &str| ClientFile {
        client_id: "registered-public-client".into(),
        redirect_uris: registration_redirect_uris("https://auth.example.test", None),
        issuer: Some("https://auth.example.test".into()),
        extra: BTreeMap::from([("registration_method".into(), serde_json::json!(method))]),
    };
    let hint = callback_path_note("gateway", &ConfiguredOAuth::default(), &client("dcr"))
        .expect("no pin, and a client that is not static");
    assert!(
        hint.contains("redirect_uri not allowed for this client"),
        "{hint}"
    );
    assert!(
        hint.contains("oauth_callback_path = \"/callback\""),
        "{hint}"
    );
    assert!(hint.contains("in mcp.toml, or in config.toml"), "{hint}");
    assert!(hint.contains("per-issuer callback separation"), "{hint}");
    assert!(hint.contains("newt auth gateway"), "{hint}");
    let pinned = ConfiguredOAuth {
        callback_path: Some("/callback".into()),
        ..ConfiguredOAuth::default()
    };
    let note = callback_path_note("gateway", &pinned, &client("dcr")).expect("a pin in force");
    assert!(note.contains("`/callback`"), "{note}");
    assert!(
        note.contains("per-issuer callback separation is off"),
        "{note}"
    );
    assert!(!note.contains("redirect_uri not allowed"), "{note}");
    assert_eq!(
        callback_path_note("gateway", &ConfiguredOAuth::default(), &client("static")),
        None
    );
}

/// `from_entry` is the only road from an operator's server entry to the login,
/// so every pin and approval (the resource of #3489 included) must survive it.
#[test]
fn from_entry_carries_every_oauth_pin_an_operator_sets() {
    let entry = newt_core::mcp::parse_newt_mcp_toml(
        r#"
[[mcp_servers]]
name = "gw"
type = "http"
url = "https://gateway.example.test/mcp"
oauth_client_id = "public-client-abc123"
oauth_scopes = "files:read"
oauth_callback_port = 8080
oauth_resource = "https://resource.example.test/mcp"
oauth_callback_path = "/callback"
"#,
    )
    .remove(0);
    let configured = ConfiguredOAuth::from_entry(&entry);
    assert_eq!(
        configured.client_id.as_deref(),
        Some("public-client-abc123")
    );
    assert_eq!(configured.scopes.as_deref(), Some("files:read"));
    assert_eq!(configured.callback_port, Some(8080));
    assert_eq!(
        configured.resource.as_deref(),
        Some("https://resource.example.test/mcp")
    );
    assert_eq!(configured.callback_path.as_deref(), Some("/callback"));
    validate_configured_oauth(&configured).unwrap();
}

/// The authorization server's unrecognised metadata keys are saved with the
/// login, so one named like a field the saved login owns would come back as
/// that field. An AS advertising `approved_resource` would then pick the
/// resource newt asks for on refresh, with no operator approval (#3494
/// review). Duplicating a field the login does set would make the file
/// unloadable.
#[tokio::test]
async fn authorization_server_metadata_cannot_set_saved_login_fields() {
    let topology = gateway_topology().await;
    let mut discovered = discover_gateway(&topology, Some(&topology.advertised))
        .await
        .unwrap();
    // No approval saved: what a refresh asks for must be the dialled URL.
    discovered.approved_resource = None;
    for key in ["approved_resource", "resource", "issuer", "token_endpoint"] {
        discovered
            .extra
            .insert(key.into(), serde_json::json!("https://other.example/"));
    }
    let text = serde_json::to_string(&discovered.saved_meta()).unwrap();
    let reloaded: MetaFile = serde_json::from_str(&text).unwrap();
    assert_eq!(reloaded.approved_resource, None);
    assert_eq!(reloaded.requested_resource(), discovered.resource);
    assert_eq!(reloaded.issuer, discovered.issuer);
    assert_eq!(reloaded.token_endpoint, discovered.token_endpoint);
}

// Model: gpt-6.2-astra | Harness: Codex | Operator: S Hartsock | Time: 20:10 EST | Date: 2026-12-09
// Model: gpt-6.2-astra | Harness: Codex | Operator: S Hartsock | Time: 18:29 EST | Date: 2026-12-07
