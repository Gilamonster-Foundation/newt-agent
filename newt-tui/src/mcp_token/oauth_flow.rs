//! The interactive MCP OAuth 2.1 authorization-code + PKCE flow.
//!
//! Metadata discovery, PKCE generation, browser open, local callback server,
//! and token exchange — the half of `mcp_token` that runs only when an
//! operator explicitly authenticates a server. `run_oauth_flow` is the entry
//! point; everything else here supports it.

use super::*;

#[derive(Debug)]
pub(crate) struct CredentialInBrowserUrl;

impl std::fmt::Display for CredentialInBrowserUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Browser login requires URLs without embedded credentials. Configure the credential separately.")
    }
}

impl std::error::Error for CredentialInBrowserUrl {}

fn require_public_browser_url(value: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !newt_core::config::url_carries_secrets(value),
        CredentialInBrowserUrl
    );
    Ok(())
}

fn validate_browser_resource(resource: &str) -> anyhow::Result<()> {
    require_public_browser_url(validate_https_resource(resource)?.as_str())
}

struct PkceChallenge {
    verifier: String,
    challenge: String,
}

fn gen_pkce() -> anyhow::Result<PkceChallenge> {
    // 32 random bytes → 43-char base64url string (within the 43-128 range).
    let mut buf = [0u8; 32];
    fill_random(&mut buf)?;

    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let verifier = engine.encode(buf);

    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = engine.encode(digest);

    Ok(PkceChallenge {
        verifier,
        challenge,
    })
}

fn fill_random(buf: &mut [u8]) -> anyhow::Result<()> {
    getrandom::getrandom(buf).map_err(|err| anyhow::anyhow!("failed to read OS randomness: {err}"))
}

fn is_internal_literal_host(host: &str) -> bool {
    let Ok(ip) = host.parse::<std::net::IpAddr>() else {
        return false;
    };
    match ip {
        std::net::IpAddr::V4(ip) => {
            ip.is_private()
                || ip.is_link_local()
                || ip.is_loopback()
                || ip.is_unspecified()
                || ip.octets()[0] == 0
                || ip.octets()[0] >= 224
                || matches!(ip.octets(), [100, second, ..] if (64..=127).contains(&second))
        }
        std::net::IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
                || (ip.segments()[0] & 0xff00) == 0xff00
        }
    }
}

fn exact_host_is_approved(url: &reqwest::Url, policy: &OAuthHopPolicy) -> bool {
    url.host_str()
        .is_some_and(|host| policy.explicitly_grants_host(host))
}

pub(super) async fn fenced_client_for_url_with_policy(
    url: &reqwest::Url,
    allow_test_loopback_http: bool,
    policy: &OAuthHopPolicy,
) -> anyhow::Result<newt_mcp_client::FencedHttpClient> {
    let allow_private =
        (cfg!(test) && allow_test_loopback_http) || exact_host_is_approved(url, policy);
    let url = url.clone();
    tokio::task::spawn_blocking(move || {
        newt_mcp_client::FencedHttpClient::for_url(
            &url,
            std::time::Duration::from_secs(30),
            allow_private,
        )
    })
    .await?
}

#[cfg(test)]
fn validate_discovery_hop(
    endpoint: &str,
    kind: &str,
    allow_test_loopback_http: bool,
) -> anyhow::Result<reqwest::Url> {
    validate_discovery_hop_with_policy(
        endpoint,
        kind,
        allow_test_loopback_http,
        &OAuthHopPolicy::new(&newt_core::Scope::All),
    )
}

pub(super) fn validate_discovery_hop_with_policy(
    endpoint: &str,
    kind: &str,
    allow_test_loopback_http: bool,
    policy: &OAuthHopPolicy,
) -> anyhow::Result<reqwest::Url> {
    let url = validate_endpoint_url(endpoint, kind, allow_test_loopback_http)?;
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("OAuth {kind} URL has no host"))?;
    // The test flag admits only the loopback mock servers, so a test can still
    // exercise a host-scope denial beside them.
    if !(policy.permits_host(host)
        || cfg!(test) && allow_test_loopback_http && newt_mcp_client::host_is_loopback(host))
    {
        return Err(newt_mcp_client::HttpNetGrantRequired {
            host: host.to_string(),
            private: false,
        }
        .into());
    }
    if !allow_test_loopback_http
        && !exact_host_is_approved(&url, policy)
        && (newt_mcp_client::host_is_loopback(host) || is_internal_literal_host(host))
    {
        return Err(newt_mcp_client::HttpNetGrantRequired {
            host: host.to_string(),
            private: true,
        }
        .into());
    }
    Ok(url)
}

pub(super) fn validate_https_resource(resource_url: &str) -> anyhow::Result<reqwest::Url> {
    validate_resource_url(resource_url, false)
}

fn validate_resource_url(
    resource_url: &str,
    allow_test_loopback_http: bool,
) -> anyhow::Result<reqwest::Url> {
    let url = reqwest::Url::parse(resource_url)
        .map_err(|e| anyhow::anyhow!("invalid MCP resource URL: {e}"))?;
    let loopback_http = cfg!(test)
        && allow_test_loopback_http
        && url.scheme() == "http"
        && url
            .host_str()
            .is_some_and(newt_mcp_client::host_is_loopback);
    if url.scheme() != "https" && !loopback_http {
        anyhow::bail!("MCP OAuth resource URL must use https");
    }
    if url.host_str().is_none() || url.username() != "" || url.password().is_some() {
        anyhow::bail!("invalid MCP OAuth resource URL");
    }
    if url.fragment().is_some() {
        anyhow::bail!("MCP OAuth resource URL must not contain a fragment");
    }
    Ok(url)
}

/// Return the URL parser's normalized resource identifier while preserving the
/// significant distinction between an origin with no path and an explicit `/`.
/// `url::Url` synthesizes `/` for an origin-only URL, but RFC 9728 resource
/// metadata uses simple string comparison and MCP recommends the bare origin as
/// the canonical identifier when that is what the client was configured with.
fn canonical_resource_identifier(input: &str, parsed: &reqwest::Url) -> String {
    let explicit_path = input
        .split_once("://")
        .map(|(_, authority_and_rest)| {
            authority_and_rest
                .find(['/', '?', '#'])
                .is_some_and(|index| authority_and_rest.as_bytes()[index] == b'/')
        })
        .unwrap_or(true);
    let mut canonical = parsed.as_str().to_string();
    if parsed.path() == "/" && !explicit_path {
        let authority_start = canonical.find("://").map_or(0, |index| index + 3);
        if let Some(relative_slash) = canonical[authority_start..].find('/') {
            let slash = authority_start + relative_slash;
            if canonical[slash + 1..].is_empty()
                || canonical.as_bytes().get(slash + 1) == Some(&b'?')
            {
                canonical.remove(slash);
            }
        }
    }
    canonical
}

pub(super) fn validate_https_endpoint(endpoint: &str, kind: &str) -> anyhow::Result<reqwest::Url> {
    validate_endpoint_url(endpoint, kind, false)
}

fn validate_endpoint_url(
    endpoint: &str,
    kind: &str,
    allow_test_loopback_http: bool,
) -> anyhow::Result<reqwest::Url> {
    let url =
        reqwest::Url::parse(endpoint).map_err(|e| anyhow::anyhow!("invalid OAuth {kind}: {e}"))?;
    let loopback_http = cfg!(test)
        && allow_test_loopback_http
        && url.scheme() == "http"
        && url
            .host_str()
            .is_some_and(newt_mcp_client::host_is_loopback);
    if (url.scheme() != "https" && !loopback_http)
        || url.host_str().is_none()
        || url.username() != ""
        || url.password().is_some()
        || url.fragment().is_some()
    {
        anyhow::bail!("OAuth {kind} must be an absolute https URL without credentials or fragment");
    }
    Ok(url)
}

pub(super) fn resource_matches(bound: &str, selected: &str) -> bool {
    let Ok(bound_url) = reqwest::Url::parse(bound) else {
        return false;
    };
    let Ok(selected_url) = reqwest::Url::parse(selected) else {
        return false;
    };
    bound_url.fragment().is_none()
        && selected_url.fragment().is_none()
        && canonical_resource_identifier(bound, &bound_url)
            == canonical_resource_identifier(selected, &selected_url)
}

/// RFC 9728 well-known URL: insert the suffix between the authority and the
/// path/query rather than appending it to the MCP endpoint.
#[cfg(test)]
fn protected_resource_metadata_url(resource_url: &str) -> anyhow::Result<String> {
    protected_resource_metadata_url_with_policy(resource_url, false)
}

fn protected_resource_metadata_url_with_policy(
    resource_url: &str,
    allow_test_loopback_http: bool,
) -> anyhow::Result<String> {
    let resource = validate_resource_url(resource_url, allow_test_loopback_http)?;
    let mut metadata = resource.clone();
    let resource_path = resource.path();
    let path_suffix = if resource_path == "/" {
        ""
    } else {
        resource_path
    };
    metadata.set_path(&format!(
        "/.well-known/oauth-protected-resource{path_suffix}"
    ));
    Ok(metadata.into())
}

fn root_protected_resource_metadata_url_with_policy(
    resource_url: &str,
    allow_test_loopback_http: bool,
) -> anyhow::Result<String> {
    let mut metadata = validate_resource_url(resource_url, allow_test_loopback_http)?;
    metadata.set_path("/.well-known/oauth-protected-resource");
    metadata.set_query(None);
    Ok(metadata.into())
}

/// RFC 8414 well-known URL: insert the suffix before any issuer path.
#[cfg(test)]
fn authorization_server_metadata_url(issuer: &str) -> anyhow::Result<String> {
    authorization_server_metadata_url_with_policy(issuer, false)
}

fn authorization_server_metadata_url_with_policy(
    issuer: &str,
    allow_test_loopback_http: bool,
) -> anyhow::Result<String> {
    let issuer = validate_endpoint_url(issuer, "issuer", allow_test_loopback_http)?;
    if issuer.query().is_some() {
        anyhow::bail!("OAuth issuer must not contain a query");
    }
    let mut metadata = issuer.clone();
    let issuer_path = issuer.path();
    let path_suffix = if issuer_path == "/" { "" } else { issuer_path };
    metadata.set_path(&format!(
        "/.well-known/oauth-authorization-server{path_suffix}"
    ));
    Ok(metadata.into())
}

fn openid_configuration_urls_with_policy(
    issuer: &str,
    allow_test_loopback_http: bool,
) -> anyhow::Result<Vec<String>> {
    let issuer = validate_endpoint_url(issuer, "issuer", allow_test_loopback_http)?;
    if issuer.query().is_some() {
        anyhow::bail!("OAuth issuer must not contain a query");
    }
    let path_suffix = if issuer.path() == "/" {
        String::new()
    } else {
        issuer.path().to_string()
    };
    let mut inserted = issuer.clone();
    inserted.set_path(&format!("/.well-known/openid-configuration{path_suffix}"));
    let mut urls = vec![inserted.into()];
    if !path_suffix.is_empty() {
        let mut appended = issuer;
        appended.set_path(&format!(
            "{}/.well-known/openid-configuration",
            path_suffix.trim_end_matches('/')
        ));
        urls.push(appended.into());
    }
    Ok(urls)
}

#[cfg(test)]
fn resource_origin(resource_url: &str) -> anyhow::Result<String> {
    resource_origin_with_policy(resource_url, false)
}

#[cfg(test)]
fn resource_origin_with_policy(
    resource_url: &str,
    allow_test_loopback_http: bool,
) -> anyhow::Result<String> {
    let resource = validate_resource_url(resource_url, allow_test_loopback_http)?;
    let host = resource
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("MCP resource URL has no host"))?;
    let port = resource.port().map(|p| format!(":{p}")).unwrap_or_default();
    Ok(format!("{}://{host}{port}", resource.scheme()))
}

fn is_auth_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Parse the two MCP-relevant auth parameters without substring matching.
/// Quoted strings honor backslash escaping; malformed target parameters are
/// rejected, while unrelated schemes/parameters are ignored.
fn parse_bearer_challenge(header: &str) -> anyhow::Result<Option<BearerChallenge>> {
    let bytes = header.as_bytes();
    let mut index = 0;
    let mut in_bearer = false;
    let mut found_bearer = false;
    let mut parsed = BearerChallenge::default();
    while index < bytes.len() {
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b',') {
            index += 1;
        }
        let start = index;
        while index < bytes.len() && is_auth_token_char(bytes[index]) {
            index += 1;
        }
        if start == index {
            index += 1;
            continue;
        }
        let name = &header[start..index];
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] != b'=' {
            in_bearer = name.eq_ignore_ascii_case("Bearer");
            found_bearer |= in_bearer;
            continue;
        }
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let mut value = String::new();
        if index < bytes.len() && bytes[index] == b'"' {
            index += 1;
            let mut terminated = false;
            while index < bytes.len() {
                match bytes[index] {
                    b'"' => {
                        index += 1;
                        terminated = true;
                        break;
                    }
                    b'\\' if index + 1 < bytes.len() => {
                        index += 1;
                        value.push(bytes[index] as char);
                        index += 1;
                    }
                    byte => {
                        value.push(byte as char);
                        index += 1;
                    }
                }
            }
            if !terminated
                && in_bearer
                && matches!(
                    name.to_ascii_lowercase().as_str(),
                    "resource_metadata" | "scope"
                )
            {
                anyhow::bail!("unterminated `{name}` value in WWW-Authenticate");
            }
        } else {
            let start = index;
            while index < bytes.len() && !bytes[index].is_ascii_whitespace() && bytes[index] != b','
            {
                index += 1;
            }
            value.push_str(&header[start..index]);
        }
        if !in_bearer {
            continue;
        }
        if name.eq_ignore_ascii_case("resource_metadata") {
            if value.is_empty() {
                anyhow::bail!("empty resource_metadata value");
            }
            parsed.resource_metadata = Some(value);
        } else if name.eq_ignore_ascii_case("scope") {
            if value.is_empty() {
                anyhow::bail!("empty scope value");
            }
            parsed.scope = Some(value);
        }
    }
    Ok(found_bearer.then_some(parsed))
}

fn valid_scope_value(scope: &str) -> bool {
    !scope.is_empty()
        && scope.bytes().all(|byte| {
            byte == b' '
                || byte == b'!'
                || (b'#'..=b'[').contains(&byte)
                || (b']'..=b'~').contains(&byte)
        })
        && scope.split(' ').all(|part| !part.is_empty())
}

fn merge_scopes(current: Option<&str>, previously_granted: Option<&str>) -> Option<String> {
    let mut scopes = Vec::new();
    for scope in current.into_iter().chain(previously_granted) {
        for item in scope.split(' ') {
            if !item.is_empty() && !scopes.contains(&item) {
                scopes.push(item);
            }
        }
    }
    (!scopes.is_empty()).then(|| scopes.join(" "))
}

fn prior_scope_for_binding(
    token: Option<&TokenFile>,
    metadata: Option<&MetaFile>,
    resource: &str,
    issuer: &str,
) -> Option<String> {
    let token = token?;
    let metadata = metadata?;
    if metadata.resource != resource
        || metadata.issuer != issuer
        || !token_has_exact_binding(token, metadata)
    {
        return None;
    }
    token
        .extra
        .get("scope")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

/// Text the server supplied, cut to a length a message can carry. Callers print
/// it with `{:?}`, so control characters arrive escaped.
fn clip(text: &str) -> String {
    if newt_core::config::url_carries_secrets(text) || text.contains('#') {
        return "[redacted URL]".into();
    }
    text.chars().take(200).collect()
}

#[derive(Debug)]
pub(crate) struct ResourceMismatch {
    pub(crate) advertised: String,
    pub(crate) encoded_slash: bool,
    approvable: bool,
    message: String,
}

impl ResourceMismatch {
    pub(crate) fn approvable_resource(&self) -> Option<&str> {
        self.approvable.then_some(self.advertised.as_str())
    }
}

impl std::fmt::Display for ResourceMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ResourceMismatch {}

/// The failure for a server whose RFC 9728 metadata names a different resource
/// than newt expects (#3489). `advertised` and `metadata_url` come from the
/// server, so `advertised` is echoed as something to paste only when it is an
/// identifier newt could approve (an https URL in visible ASCII, bounded, with
/// no character that would break the pasted TOML line); any other server text
/// is printed escaped and clipped, with nothing to paste: the only remedy is the
/// gateway owner's. The caution that the server supplied the value comes before
/// every remedy that trusts it.
fn resource_mismatch_error(
    expected: &str,
    approved: bool,
    advertised: &str,
    metadata_url: &str,
) -> anyhow::Error {
    let approval = if approved {
        " (the approved `oauth_resource`)"
    } else {
        ""
    };
    let has_encoded_slash = |value: &str| {
        value
            .as_bytes()
            .windows(3)
            .any(|escape| escape.eq_ignore_ascii_case(b"%2f"))
    };
    let encoded_slash = has_encoded_slash(expected) != has_encoded_slash(advertised);
    let approvable = newt_mcp_config::mcp::valid_oauth_resource(advertised);
    let shown = if approvable {
        advertised.to_owned()
    } else {
        format!("{:?}", clip(advertised))
    };
    let error = |message| {
        anyhow::Error::new(ResourceMismatch {
            advertised: shown,
            approvable,
            encoded_slash,
            message,
        })
    };
    let expected = clip(expected);
    let head = format!(
        "protected resource metadata resource mismatch: expected `{expected}`{approval}, got"
    );
    if !approvable {
        // With an approval in force the gateway should advertise what was
        // approved; without one, the URL clients use.
        let ask = if approved {
            "the identifier you approved"
        } else {
            "the URL clients use"
        };
        return error(format!(
            "{head} {:?}, which is not an https URL {agent} can approve; ask the gateway \
             owner to advertise {ask}",
            clip(advertised),
            agent = newt_core::build_info::agent_name()
        ));
    }
    let caution =
        "The server supplied that value, so confirm it with the gateway owner before using it.";
    // With an approval in force the approval is what is compared, so `url` is
    // not the lever.
    if approved {
        return error(format!(
            "{head} `{advertised}` (metadata from {:?}). {caution} If the gateway now names \
             the server that way, change `oauth_resource` on this server's entry to it. \
             Otherwise ask the gateway owner to advertise the identifier you approved",
            clip(metadata_url)
        ));
    }
    // A `url` is compared in the form the URL parser gives it, so it can only
    // spell an identifier that is already in that form.
    let set_url = if reqwest::Url::parse(advertised)
        .is_ok_and(|url| canonical_resource_identifier(advertised, &url) == advertised)
    {
        "If it is the endpoint to connect to, set `url` to it. "
    } else {
        ""
    };
    // The setting goes on the entry that defines this server: mcp.toml, or
    // config.toml when the server is defined there.
    error(format!(
        "{head} `{advertised}` (metadata from {:?}). {caution} {set_url}If the server is \
         reached through a gateway that names it that way, `oauth_resource = \"{advertised}\"` \
         on this server's entry (in mcp.toml, or in config.toml where the server is defined) \
         approves it: {agent} then asks the authorization server for that identifier and still \
         sends the token only to this server's `url`. Otherwise ask the gateway owner to \
         advertise the URL clients use",
        clip(metadata_url),
        agent = newt_core::build_info::agent_name()
    ))
}

/// The line a login prints when an approval is in force. The issuer comes from
/// the server's metadata, so it is clipped and printed escaped; the approval and
/// `url` are the operator's own and were validated.
fn approved_resource_notice(approved: &str, issuer: &str, server_url: &str) -> String {
    let approved = clip(approved);
    let server_url = clip(server_url);
    format!(
        "Approved resource (oauth_resource): tokens issued for `{approved}` by {:?} will be \
         sent to `{server_url}`.",
        clip(issuer)
    )
}

async fn fetch_protected_resource_meta(
    resource_url: &str,
    approved_resource: Option<&str>,
    allow_test_loopback_http: bool,
    policy: &OAuthHopPolicy,
) -> anyhow::Result<(Option<ProtectedResourceMeta>, Option<String>)> {
    let resource = validate_resource_url(resource_url, allow_test_loopback_http)?;
    // The server is dialled at `resource_url`; the identifier its metadata must
    // carry is the operator-approved one when set (#3489), else that URL.
    let canonical_resource = match approved_resource {
        Some(approved) => approved.to_string(),
        None => canonical_resource_identifier(resource_url, &resource),
    };
    if !allow_test_loopback_http {
        validate_discovery_hop_with_policy(resource.as_str(), "protected resource", false, policy)?;
    }
    let challenge_client =
        fenced_client_for_url_with_policy(&resource, allow_test_loopback_http, policy).await?;
    let challenge = challenge_client
        .post(resource.clone())?
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::ACCEPT,
            "application/json, text/event-stream",
        )
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": "newt-oauth-discovery",
            "method": "initialize",
            "params": {
                "protocolVersion": newt_mcp_client::PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "newt-agent", "version": env!("CARGO_PKG_VERSION")}
            }
        }))
        .send()
        .await?;
    let mut challenge_metadata = None;
    let mut challenge_scope = None;
    let mut malformed = None;
    for value in challenge
        .headers()
        .get_all(reqwest::header::WWW_AUTHENTICATE)
    {
        let Ok(value) = value.to_str() else {
            continue;
        };
        match parse_bearer_challenge(value) {
            Ok(Some(parsed)) => {
                challenge_metadata = challenge_metadata.or(parsed.resource_metadata);
                challenge_scope = challenge_scope.or(parsed.scope);
            }
            Ok(None) => {}
            Err(error) => malformed = Some(error),
        }
    }
    if challenge_metadata.is_none() && challenge_scope.is_none() {
        if let Some(error) = malformed {
            return Err(error);
        }
    }
    if let Some(scope) = challenge_scope.as_deref() {
        if !valid_scope_value(scope) {
            anyhow::bail!("invalid scope value in WWW-Authenticate");
        }
    }
    // The challenge body is not semantically used, but still drain it through
    // the OAuth cap so a 401/200 probe cannot stream unbounded data.
    let _ = bounded_response_body(challenge).await?;

    let from_challenge = challenge_metadata.is_some();
    let mut metadata_urls = if let Some(url) = challenge_metadata {
        vec![url]
    } else {
        let path_url =
            protected_resource_metadata_url_with_policy(resource_url, allow_test_loopback_http)?;
        let root_url = root_protected_resource_metadata_url_with_policy(
            resource_url,
            allow_test_loopback_http,
        )?;
        if path_url == root_url {
            vec![path_url]
        } else {
            vec![path_url, root_url]
        }
    };

    for metadata_url in metadata_urls.drain(..) {
        let parsed = validate_discovery_hop_with_policy(
            &metadata_url,
            "protected resource metadata URL",
            allow_test_loopback_http,
            policy,
        )?;
        let metadata_client =
            fenced_client_for_url_with_policy(&parsed, allow_test_loopback_http, policy).await?;
        let response = metadata_client.get(parsed)?.send().await?;
        if !from_challenge
            && matches!(
                response.status(),
                reqwest::StatusCode::NOT_FOUND
                    | reqwest::StatusCode::METHOD_NOT_ALLOWED
                    | reqwest::StatusCode::GONE
            )
        {
            continue;
        }
        if !response.status().is_success() {
            anyhow::bail!(
                "protected resource metadata request failed: HTTP {}",
                response.status()
            );
        }
        let body = bounded_response_body(response).await?;
        let metadata: ProtectedResourceMeta =
            serde_json::from_slice(&body).context("parsing protected resource metadata")?;
        // RFC 9728 uses simple string identity. The selected resource has already
        // been canonicalized once by URL parsing; do not apply further URL
        // equivalence (default-port elision, trailing-slash changes, etc.).
        if metadata.resource != canonical_resource {
            return Err(resource_mismatch_error(
                &canonical_resource,
                approved_resource.is_some(),
                &metadata.resource,
                &metadata_url,
            ));
        }
        if metadata.authorization_servers.is_empty() {
            anyhow::bail!("protected resource metadata has no authorization_servers");
        }
        if metadata.authorization_servers.len() > MAX_ADVERTISED_AUTHORIZATION_SERVERS {
            anyhow::bail!(
                "protected resource metadata advertises {} authorization servers, above the limit of {MAX_ADVERTISED_AUTHORIZATION_SERVERS}",
                metadata.authorization_servers.len()
            );
        }
        if metadata
            .scopes_supported
            .iter()
            .any(|scope| !valid_scope_value(scope) || scope.contains(' '))
        {
            anyhow::bail!("protected resource metadata has an invalid scopes_supported value");
        }
        return Ok((Some(metadata), challenge_scope));
    }
    Ok((None, challenge_scope))
}

async fn fetch_authorization_server_meta(
    issuer: &str,
    allow_test_loopback_http: bool,
    policy: &OAuthHopPolicy,
) -> anyhow::Result<OAuthMeta> {
    validate_discovery_hop_with_policy(issuer, "issuer", allow_test_loopback_http, policy)?;
    let mut urls = vec![authorization_server_metadata_url_with_policy(
        issuer,
        allow_test_loopback_http,
    )?];
    urls.extend(openid_configuration_urls_with_policy(
        issuer,
        allow_test_loopback_http,
    )?);
    let mut failures = DiscoveryFailures::default();
    for url in urls {
        let attempt = async {
            let parsed = validate_discovery_hop_with_policy(
                &url,
                "authorization server metadata URL",
                allow_test_loopback_http,
                policy,
            )?;
            let metadata_client =
                fenced_client_for_url_with_policy(&parsed, allow_test_loopback_http, policy)
                    .await?;
            let response = metadata_client.get(parsed)?.send().await?;
            if !response.status().is_success() {
                anyhow::bail!("HTTP {}", response.status());
            }
            let body = bounded_response_body(response).await?;
            let metadata: OAuthMeta =
                serde_json::from_slice(&body).context("parsing authorization server metadata")?;
            if metadata.issuer != issuer {
                anyhow::bail!(
                    "issuer mismatch: expected `{issuer}`, got `{}`",
                    metadata.issuer
                );
            }
            let authorization_endpoint = validate_discovery_hop_with_policy(
                &metadata.authorization_endpoint,
                "authorization endpoint",
                allow_test_loopback_http,
                policy,
            )?;
            // The authorization endpoint is opened by the user's browser, not
            // by this client. Resolve and screen it anyway so attacker-owned
            // metadata cannot steer the browser at an internal address.
            let _authorization_fence = fenced_client_for_url_with_policy(
                &authorization_endpoint,
                allow_test_loopback_http,
                policy,
            )
            .await?;
            let token_endpoint = validate_discovery_hop_with_policy(
                &metadata.token_endpoint,
                "token endpoint",
                allow_test_loopback_http,
                policy,
            )?;
            let _token_fence = fenced_client_for_url_with_policy(
                &token_endpoint,
                allow_test_loopback_http,
                policy,
            )
            .await?;
            if let Some(registration_endpoint) = metadata.registration_endpoint.as_deref() {
                let registration_endpoint = validate_discovery_hop_with_policy(
                    registration_endpoint,
                    "dynamic client registration endpoint",
                    allow_test_loopback_http,
                    policy,
                )?;
                let _registration_fence = fenced_client_for_url_with_policy(
                    &registration_endpoint,
                    allow_test_loopback_http,
                    policy,
                )
                .await?;
            }
            if !metadata
                .code_challenge_methods_supported
                .iter()
                .any(|method| method == "S256")
            {
                anyhow::bail!(
                    "authorization server `{issuer}` does not advertise required PKCE method S256"
                );
            }
            Ok::<OAuthMeta, anyhow::Error>(metadata)
        }
        .await;
        match attempt {
            Ok(metadata) => return Ok(metadata),
            Err(error) => failures.record(&url, &error),
        }
    }
    Err(failures.into_error(&format!(
        "authorization server metadata discovery failed for `{issuer}`"
    )))
}

/// Failures across alternative discovery attempts. Every one is kept as text
/// for the aggregate; the first host denial is also kept typed, so when no
/// alternative succeeds the /mcp panel can still downcast it and offer the
/// exact-host prompt. A denial never ends the search early: alternatives can
/// sit on other, permitted hosts.
#[derive(Default)]
struct DiscoveryFailures {
    notes: Vec<String>,
    host_denial: Option<newt_mcp_client::HttpNetGrantRequired>,
}

impl DiscoveryFailures {
    fn record(&mut self, attempt: &str, error: &anyhow::Error) {
        self.notes.push(format!("{attempt}: {error:#}"));
        self.host_denial = self.host_denial.take().or_else(|| {
            error
                .downcast_ref::<newt_mcp_client::HttpNetGrantRequired>()
                .cloned()
        });
    }

    fn into_error(self, summary: &str) -> anyhow::Error {
        let aggregate = format!("{summary}: {}", self.notes.join("; "));
        match self.host_denial {
            Some(denial) => anyhow::Error::new(denial).context(aggregate),
            None => anyhow::anyhow!(aggregate),
        }
    }
}

/// Discover RFC 9728 protected-resource metadata, then independently discover
/// the selected authorization server using RFC 8414. Missing or invalid
/// protected-resource metadata fails closed instead of treating the MCP
/// resource origin as an authorization issuer.
#[cfg(test)]
async fn discover_oauth_meta_with_policy(
    server_url: &str,
    allow_test_loopback_http: bool,
) -> anyhow::Result<DiscoveredOAuthMeta> {
    discover_oauth_meta_for_client_with_policy(
        server_url,
        allow_test_loopback_http,
        None,
        false,
        &OAuthHopPolicy::new(&newt_core::Scope::All),
    )
    .await
}

/// As [`discover_oauth_meta_with_policy`], with the aggregate discovery budget
/// supplied by the caller so exhaustion can be exercised deterministically.
#[cfg(test)]
async fn discover_oauth_meta_within_budget(
    server_url: &str,
    allow_test_loopback_http: bool,
    budget: &DiscoveryBudget,
) -> anyhow::Result<DiscoveredOAuthMeta> {
    discover_oauth_meta_within_budget_for_client(
        server_url,
        allow_test_loopback_http,
        None,
        false,
        &OAuthHopPolicy::new(&newt_core::Scope::All),
        &ConfiguredOAuth::default(),
        budget,
    )
    .await
}

/// Unpinned discovery for a saved client; the flow itself goes through
/// `select_oauth_client`, which supplies the operator's pinned scopes,
/// approved resource and callback path.
#[cfg(test)]
async fn discover_oauth_meta_for_client_with_policy(
    server_url: &str,
    allow_test_loopback_http: bool,
    client: Option<&ClientFile>,
    allow_re_registration: bool,
    policy: &OAuthHopPolicy,
) -> anyhow::Result<DiscoveredOAuthMeta> {
    discover_oauth_meta_within_budget_for_client(
        server_url,
        allow_test_loopback_http,
        client,
        allow_re_registration,
        policy,
        &ConfiguredOAuth::default(),
        &DiscoveryBudget::new(OAUTH_DISCOVERY_BUDGET),
    )
    .await
}

async fn discover_oauth_meta_within_budget_for_client(
    server_url: &str,
    allow_test_loopback_http: bool,
    client: Option<&ClientFile>,
    allow_re_registration: bool,
    policy: &OAuthHopPolicy,
    configured: &ConfiguredOAuth,
    budget: &DiscoveryBudget,
) -> anyhow::Result<DiscoveredOAuthMeta> {
    let resource = validate_resource_url(server_url, allow_test_loopback_http)?;
    let canonical_resource = canonical_resource_identifier(server_url, &resource);
    let (protected, challenge_scope) = budget
        .bound(
            "protected resource metadata discovery",
            fetch_protected_resource_meta(
                server_url,
                configured.resource.as_deref(),
                allow_test_loopback_http,
                policy,
            ),
        )
        .await?;
    let protected = protected.ok_or_else(|| {
        anyhow::anyhow!("MCP protected resource did not publish required RFC 9728 metadata")
    })?;
    let issuers = order_authorization_servers(
        protected.authorization_servers.clone(),
        client,
        allow_re_registration,
    )?;
    // Pinned scopes (Claude's `oauth.scopes`) are the request, so they — not
    // the resource's advertisement — decide whether a saved client is reusable.
    let requested_scope = configured.scopes.clone().or_else(|| {
        challenge_scope.clone().or_else(|| {
            (!protected.scopes_supported.is_empty()).then(|| protected.scopes_supported.join(" "))
        })
    });
    let mut failures = DiscoveryFailures::default();
    let mut selected = None;
    for issuer in issuers {
        if budget.is_exhausted() {
            failures.notes.push(format!(
                "{issuer}: OAuth discovery budget of {}s exhausted before this candidate",
                OAUTH_DISCOVERY_BUDGET.as_secs()
            ));
            break;
        }
        let attempt = budget
            .bound(
                &format!("authorization server discovery for `{issuer}`"),
                fetch_authorization_server_meta(&issuer, allow_test_loopback_http, policy),
            )
            .await;
        match attempt {
            Ok(metadata)
                if client.is_some_and(client_is_portable_cimd)
                    && !metadata_supports_cimd(&metadata.extra)
                    && !(allow_re_registration && metadata.registration_endpoint.is_some()) =>
            {
                failures.notes.push(format!(
                    "{issuer}: authorization server does not advertise client_id_metadata_document_supported"
                ));
            }
            Ok(metadata) => {
                let stored_reusable = client.is_some_and(|client| {
                    let portable = client_is_portable_cimd(client);
                    let issuer_compatible = client.issuer.as_deref() == Some(issuer.as_str())
                        || (portable && metadata_supports_cimd(&metadata.extra));
                    let registration_supported = !portable
                        || (metadata_supports_cimd(&metadata.extra)
                            && valid_client_metadata_document_id(&client.client_id));
                    issuer_compatible
                        && registration_supported
                        && client_auth_is_usable(client)
                        && dcr_registration_is_eligible(client, requested_scope.as_deref()).is_ok()
                        && saved_redirect_is_reusable(
                            client,
                            &issuer,
                            metadata.authorization_response_iss_parameter_supported,
                            configured.callback_path.as_deref(),
                        )
                });
                if allow_re_registration
                    && !stored_reusable
                    && metadata.registration_endpoint.is_none()
                {
                    failures.notes.push(format!(
                        "{issuer}: saved client is not reusable and the authorization server has no dynamic client registration endpoint"
                    ));
                    continue;
                }
                selected = Some((issuer, metadata));
                break;
            }
            Err(error) => failures.record(&issuer, &error),
        }
    }
    let Some((issuer, metadata)) = selected else {
        return Err(failures.into_error("no advertised authorization server passed discovery"));
    };
    Ok(DiscoveredOAuthMeta {
        resource: canonical_resource,
        approved_resource: configured.resource.clone(),
        issuer,
        authorization_endpoint: metadata.authorization_endpoint,
        token_endpoint: metadata.token_endpoint,
        registration_endpoint: metadata.registration_endpoint,
        scope: requested_scope,
        code_challenge_methods_supported: metadata.code_challenge_methods_supported,
        authorization_response_iss_parameter_supported: metadata
            .authorization_response_iss_parameter_supported,
        extra: metadata.extra,
    })
}

/// Parse the OAuth authorization response as application/x-www-form-urlencoded.
fn parse_callback(path: &str) -> CallbackParams {
    let query = path.split_once('?').map(|(_, q)| q).unwrap_or("");
    let mut out = CallbackParams::default();
    for pair in query.split('&') {
        if let Some((key, value)) = pair.split_once('=') {
            let value = urlencoding_decode(value);
            match urlencoding_decode(key).as_str() {
                "code" => out.code = Some(value),
                "state" => out.state = Some(value),
                "iss" => {
                    if out.issuer.replace(value).is_some() {
                        out.duplicate_issuer = true;
                    }
                }
                "error" => out.error = Some(value),
                _ => {}
            }
        }
    }
    out
}

#[derive(Debug)]
pub(crate) struct AuthorizationRejected(String);

impl std::fmt::Display for AuthorizationRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OAuth authorization was rejected: {}", self.0)
    }
}

impl std::error::Error for AuthorizationRejected {}

fn validate_authorization_response(
    callback: &CallbackParams,
    expected_state: &str,
    expected_issuer: &str,
    issuer_parameter_required: bool,
) -> anyhow::Result<String> {
    if callback.state.as_deref() != Some(expected_state) {
        anyhow::bail!("OAuth state mismatch — possible CSRF; aborting");
    }
    if callback.duplicate_issuer {
        anyhow::bail!("OAuth authorization response contained duplicate issuer parameters");
    }
    if let Some(returned_issuer) = callback.issuer.as_deref() {
        if returned_issuer != expected_issuer {
            // Do not display any attacker-controlled OAuth error fields on an
            // issuer mismatch (RFC 9207 mix-up defense).
            anyhow::bail!("OAuth authorization response issuer mismatch; aborting");
        }
    } else if issuer_parameter_required {
        anyhow::bail!("OAuth authorization response omitted the required issuer; aborting");
    }
    if let Some(error) = callback.error.as_deref() {
        if let Some(error) = safe_oauth_error_code(error) {
            return Err(AuthorizationRejected(error.to_owned()).into());
        }
        anyhow::bail!("OAuth authorization was rejected");
    }
    callback
        .code
        .clone()
        .ok_or_else(|| anyhow::anyhow!("No authorization code in callback"))
}

fn callback_request_target(request: &str) -> anyhow::Result<&str> {
    let mut parts = request
        .lines()
        .next()
        .ok_or_else(|| anyhow::anyhow!("empty callback request"))?
        .split_whitespace();
    if parts.next() != Some("GET") {
        anyhow::bail!("OAuth callback must use GET");
    }
    let target = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("OAuth callback request has no target"))?;
    let version = parts.next();
    if !target.starts_with('/')
        || !matches!(version, Some("HTTP/1.0" | "HTTP/1.1"))
        || parts.next().is_some()
    {
        anyhow::bail!("malformed OAuth callback request line");
    }
    Ok(target)
}

fn write_callback_response(stream: &mut std::net::TcpStream, status: &str, body: &[u8]) {
    let headers = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(headers.as_bytes());
    let _ = stream.write_all(body);
}

fn urlencoding_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.bytes().peekable();
    while let Some(b) = chars.next() {
        if b == b'%' {
            let h1 = chars.next().unwrap_or(b'0');
            let h2 = chars.next().unwrap_or(b'0');
            if let Ok(decoded) =
                u8::from_str_radix(std::str::from_utf8(&[h1, h2]).unwrap_or("00"), 16)
            {
                out.push(decoded as char);
                continue;
            }
        }
        out.push(if b == b'+' { ' ' } else { b as char });
    }
    out
}

fn random_state() -> anyhow::Result<String> {
    let mut buf = [0u8; 16];
    fill_random(&mut buf)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf))
}

fn open_browser(url: &str) -> std::io::Result<std::process::Child> {
    #[cfg(target_os = "macos")]
    let (program, prefix_args): (&str, &[&str]) = ("open", &[]);
    #[cfg(target_os = "linux")]
    let (program, prefix_args): (&str, &[&str]) = ("xdg-open", &[]);
    #[cfg(windows)]
    let (program, prefix_args): (&str, &[&str]) = ("rundll32", &["url.dll,FileProtocolHandler"]);
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    let (program, prefix_args): (&str, &[&str]) = ("xdg-open", &[]);

    std::process::Command::new(program)
        .args(prefix_args)
        .arg(url)
        .spawn()
}

struct CallbackTarget {
    redirect_uri: String,
    bind_addr: std::net::SocketAddr,
    path: String,
}

/// The loopback redirect URI a login listens on. Under a pinned callback path
/// (`oauth_callback_path`) only a redirect on that path qualifies, so a client
/// that carries several is served on the one registered for the pin and not on
/// whichever usable one comes first.
fn callback_target(
    client: &ClientFile,
    pinned_path: Option<&str>,
) -> anyhow::Result<CallbackTarget> {
    if client.redirect_uris.is_empty() {
        anyhow::bail!(
            "no usable local callback redirect URI; the saved client has no registered redirect_uris"
        );
    }
    let candidates = client.redirect_uris.clone();
    let mut failures = Vec::new();
    for candidate in candidates {
        let Ok(url) = reqwest::Url::parse(&candidate) else {
            failures.push(format!("invalid URI `{candidate}`"));
            continue;
        };
        if pinned_path.is_some_and(|path| url.path() != path) {
            failures.push(format!(
                "redirect `{candidate}` is not on the pinned callback path"
            ));
            continue;
        }
        let raw_host = url.host_str().unwrap_or_default();
        let host = raw_host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'))
            .unwrap_or(raw_host);
        let secure_remote = url.scheme() == "https";
        let local_http = url.scheme() == "http" && newt_mcp_client::host_is_loopback(host);
        if (!secure_remote && !local_http)
            || url.username() != ""
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            failures.push(format!("unsafe redirect URI `{candidate}`"));
            continue;
        }
        if secure_remote {
            // HTTPS is valid MCP redirect policy, but this CLI owns a loopback
            // callback listener and cannot impersonate a remote HTTPS origin.
            failures.push(format!(
                "HTTPS redirect `{candidate}` cannot be served by the local CLI callback"
            ));
            continue;
        }
        let localhost = host.eq_ignore_ascii_case("localhost");
        if localhost && !client_is_static(client) {
            failures.push(format!(
                "redirect `{candidate}` is ambiguous between IPv4 and IPv6; register 127.0.0.1 or ::1 explicitly"
            ));
            continue;
        }
        let Some(port) = url.port() else {
            failures.push(format!(
                "redirect `{candidate}` omits an explicit loopback port"
            ));
            continue;
        };
        // ponytail: a static client's registered `localhost` callback binds
        // IPv4 loopback only; browsers fall back from ::1. Bind both if an
        // IPv6-only resolver ever bites.
        let ip = if localhost {
            std::net::IpAddr::from(std::net::Ipv4Addr::LOCALHOST)
        } else {
            host.parse::<std::net::IpAddr>()
                .ok()
                .filter(std::net::IpAddr::is_loopback)
                .ok_or_else(|| anyhow::anyhow!("redirect host is not loopback"))?
        };
        return Ok(CallbackTarget {
            redirect_uri: candidate,
            bind_addr: std::net::SocketAddr::new(ip, port),
            path: url.path().to_string(),
        });
    }
    anyhow::bail!(
        "no usable local callback redirect URI; MCP requires localhost or HTTPS, and this CLI requires a localhost callback: {}",
        failures.join("; ")
    )
}

fn bind_client_registration(
    mut client: ClientFile,
    issuer: &str,
    client_metadata_documents_supported: bool,
) -> anyhow::Result<(ClientFile, bool)> {
    let valid_metadata_document_id = valid_client_metadata_document_id(&client.client_id);
    let portable = client_is_portable_cimd(&client)
        && valid_metadata_document_id
        && client_metadata_documents_supported;
    if client_is_portable_cimd(&client) && !portable {
        anyhow::bail!(
            "saved client metadata document is invalid or unsupported by this authorization server"
        );
    }
    match client.issuer.as_deref() {
        Some(bound) if bound == issuer => Ok((client, false)),
        Some(_) if portable => {
            // Client ID Metadata Document identifiers are intentionally
            // portable across authorization servers. Record the new issuer for
            // status/token binding, but do not force a re-registration.
            client.issuer = Some(issuer.to_string());
            Ok((client, true))
        }
        Some(_) => anyhow::bail!(
            "MCP OAuth client registration is bound to a different authorization-server issuer; re-register before continuing"
        ),
        None if portable => {
            client.issuer = Some(issuer.to_string());
            Ok((client, true))
        }
        None => anyhow::bail!(
            "MCP OAuth client registration has no verified issuer binding; re-register it before continuing"
        ),
    }
}

fn valid_client_metadata_document_id(client_id: &str) -> bool {
    reqwest::Url::parse(client_id).is_ok_and(|url| {
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.path() != "/"
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
    })
}

fn client_is_portable_cimd(client: &ClientFile) -> bool {
    let registered_as_cimd = client
        .extra
        .get("registration_method")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|method| method.eq_ignore_ascii_case("cimd"));
    let public_client = client
        .extra
        .get("token_endpoint_auth_method")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|method| method.eq_ignore_ascii_case("none"))
        && !client.extra.contains_key("client_secret");
    registered_as_cimd && public_client
}

fn metadata_supports_cimd(extra: &BTreeMap<String, serde_json::Value>) -> bool {
    extra
        .get("client_id_metadata_document_supported")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

fn registration_string_list_contains(client: &ClientFile, field: &str, required: &str) -> bool {
    client
        .extra
        .get(field)
        .and_then(serde_json::Value::as_array)
        .is_some_and(|values| values.iter().any(|value| value.as_str() == Some(required)))
}

/// One eligibility predicate is used both for fresh DCR responses and saved
/// DCR reuse, so a registration rejected at creation cannot become acceptable
/// merely by surviving to a later process.
fn dcr_registration_is_eligible(
    client: &ClientFile,
    requested_scope: Option<&str>,
) -> anyhow::Result<()> {
    let is_dcr = client
        .extra
        .get("registration_method")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|method| method.eq_ignore_ascii_case("dcr"));
    if !is_dcr {
        return Ok(());
    }
    if client_auth_method(client) != "none" || client.extra.contains_key("client_secret") {
        anyhow::bail!("dynamic registration is not a public PKCE client");
    }
    if !registration_string_list_contains(client, "grant_types", "authorization_code")
        || !registration_string_list_contains(client, "grant_types", "refresh_token")
    {
        anyhow::bail!(
            "dynamic registration does not permit authorization_code and refresh_token grants"
        );
    }
    if !registration_string_list_contains(client, "response_types", "code") {
        anyhow::bail!("dynamic registration does not permit the code response type");
    }
    if let Some(requested) = requested_scope {
        let registered = client
            .extra
            .get("scope")
            .and_then(serde_json::Value::as_str)
            .filter(|scope| valid_scope_value(scope))
            .ok_or_else(|| {
                anyhow::anyhow!("dynamic registration omitted the requested scope grant")
            })?;
        if !requested
            .split(' ')
            .all(|scope| registered.split(' ').any(|allowed| allowed == scope))
        {
            anyhow::bail!("dynamic registration did not grant every requested scope");
        }
    }
    Ok(())
}

fn order_authorization_servers(
    mut issuers: Vec<String>,
    client: Option<&ClientFile>,
    allow_re_registration: bool,
) -> anyhow::Result<Vec<String>> {
    if let Some(bound_issuer) = client.and_then(|client| client.issuer.as_deref()) {
        let position = issuers.iter().position(|issuer| issuer == bound_issuer);
        if !client.is_some_and(client_is_portable_cimd) {
            let Some(position) = position else {
                if allow_re_registration {
                    return Ok(issuers);
                }
                anyhow::bail!(
                    "saved MCP OAuth client issuer `{bound_issuer}` is not advertised by the protected resource"
                );
            };
            let preferred = issuers.remove(position);
            if allow_re_registration {
                issuers.insert(0, preferred);
                return Ok(issuers);
            }
            return Ok(vec![preferred]);
        }
        if let Some(position) = position {
            let preferred = issuers.remove(position);
            issuers.insert(0, preferred);
        }
    }
    Ok(issuers)
}

#[derive(Serialize)]
struct DynamicClientRegistrationRequest<'a> {
    redirect_uris: &'a [String],
    token_endpoint_auth_method: &'static str,
    grant_types: [&'static str; 2],
    response_types: [&'static str; 1],
    client_name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'a str>,
}

async fn register_public_client(
    registration_endpoint: &str,
    redirect_uris: Vec<String>,
    issuer: &str,
    requested_scope: Option<&str>,
    allow_test_loopback_http: bool,
    policy: &OAuthHopPolicy,
) -> anyhow::Result<ClientFile> {
    if redirect_uris.is_empty() {
        anyhow::bail!("dynamic client registration requires at least one redirect URI");
    }
    let endpoint = validate_discovery_hop_with_policy(
        registration_endpoint,
        "dynamic client registration endpoint",
        allow_test_loopback_http,
        policy,
    )?;
    let client =
        fenced_client_for_url_with_policy(&endpoint, allow_test_loopback_http, policy).await?;
    let request = DynamicClientRegistrationRequest {
        redirect_uris: &redirect_uris,
        token_endpoint_auth_method: "none",
        grant_types: ["authorization_code", "refresh_token"],
        response_types: ["code"],
        client_name: "newt-agent",
        scope: requested_scope,
    };
    let response = client.post(endpoint)?.json(&request).send().await?;
    if !response.status().is_success() {
        let status = response.status();
        let body = bounded_response_body(response).await.unwrap_or_default();
        let detail = safe_oauth_error(&body)
            .map(|error| format!(" — {error}"))
            .unwrap_or_default();
        anyhow::bail!("dynamic client registration failed: HTTP {status}{detail}");
    }
    let body = bounded_response_body(response).await?;
    let value: serde_json::Value =
        serde_json::from_slice(&body).context("parsing dynamic client registration response")?;
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("dynamic client registration response was not an object"))?;
    let client_id = object
        .get("client_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("dynamic client registration omitted client_id"))?
        .to_string();
    let returned_method = object
        .get("token_endpoint_auth_method")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!(
            "dynamic client registration omitted token_endpoint_auth_method; RFC 7591 would default it to client_secret_basic"
        ))?;
    if returned_method != "none" || object.contains_key("client_secret") {
        anyhow::bail!(
            "dynamic client registration returned a confidential client; {agent} requested a public PKCE client", agent = newt_core::build_info::agent_name()
        );
    }
    let returned_redirects = serde_json::from_value::<Vec<String>>(
        object
            .get("redirect_uris")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("dynamic client registration omitted redirect_uris"))?,
    )
    .context("parsing dynamic client redirect_uris")?;
    if returned_redirects != redirect_uris {
        anyhow::bail!("dynamic client registration changed the requested redirect_uris");
    }
    let mut extra: BTreeMap<String, serde_json::Value> = object
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "client_id" | "redirect_uris"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    extra.insert(
        "token_endpoint_auth_method".into(),
        serde_json::Value::String("none".into()),
    );
    extra.insert(
        "registration_method".into(),
        serde_json::Value::String("dcr".into()),
    );
    let registration = ClientFile {
        client_id,
        redirect_uris,
        issuer: Some(issuer.to_string()),
        extra,
    };
    dcr_registration_is_eligible(&registration, requested_scope)?;
    Ok(registration)
}

fn issuer_callback_path(issuer: &str) -> String {
    let digest = Sha256::digest(issuer.as_bytes());
    let hash: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("/callback/newt-{hash}")
}

/// The loopback redirect URI to register: the path the operator pinned
/// (`oauth_callback_path`) for a server that only accepts a fixed one, else the
/// per-issuer path.
fn registration_redirect_uris(issuer: &str, callback_path: Option<&str>) -> Vec<String> {
    let path = callback_path.map_or_else(|| issuer_callback_path(issuer), str::to_string);
    vec![format!("http://127.0.0.1:0{path}")]
}

/// Build a public PKCE [`ClientFile`] from an operator-supplied static client
/// ID (Claude's `oauth.clientId`). No dynamic registration round-trip: the
/// authorization server already knows this pre-registered public client.
///
/// The redirect URI is the one such a client is registered with —
/// `http://localhost:PORT/callback`, Claude Code's documented form, with the
/// configured port or an ephemeral one (RFC 8252 §7.3) — never newt's
/// issuer-specific path, which the authorization server has not registered.
/// A shared path gives no issuer separation, so the RFC 9207 `iss` response
/// parameter is required as the mix-up defense.
fn static_public_client(
    client_id: &str,
    callback_port: Option<u16>,
    discovered: &DiscoveredOAuthMeta,
) -> anyhow::Result<ClientFile> {
    if !discovered.authorization_response_iss_parameter_supported {
        return Err(StaticClientNeedsIssuerParameter {
            issuer: discovered.issuer.clone(),
        }
        .into());
    }
    let mut extra = BTreeMap::new();
    extra.insert(
        "token_endpoint_auth_method".into(),
        serde_json::Value::String("none".into()),
    );
    extra.insert(
        "registration_method".into(),
        serde_json::Value::String("static".into()),
    );
    let client = ClientFile {
        client_id: client_id.to_string(),
        redirect_uris: vec![format!(
            "http://localhost:{}/callback",
            callback_port.unwrap_or(0)
        )],
        issuer: Some(discovered.issuer.clone()),
        extra,
    };
    if !client_auth_is_usable(&client) {
        anyhow::bail!("static OAuth client ID is not usable as a public PKCE client");
    }
    Ok(client)
}

fn client_is_static(client: &ClientFile) -> bool {
    client
        .extra
        .get("registration_method")
        .and_then(serde_json::Value::as_str)
        == Some("static")
}

/// Refuse operator OAuth settings the flow cannot honour, before any I/O.
fn validate_configured_oauth(configured: &ConfiguredOAuth) -> anyhow::Result<()> {
    if configured
        .client_id
        .as_deref()
        .is_some_and(|id| !newt_mcp_config::mcp::valid_oauth_client_id(id))
    {
        anyhow::bail!("configured OAuth client ID is malformed");
    }
    if configured
        .scopes
        .as_deref()
        .is_some_and(|scopes| !newt_mcp_config::mcp::valid_oauth_scopes(scopes))
    {
        anyhow::bail!("configured OAuth scopes are not an RFC 6749 scope string");
    }
    if configured
        .resource
        .as_deref()
        .is_some_and(|resource| !newt_mcp_config::mcp::valid_oauth_resource(resource))
    {
        anyhow::bail!(
            "configured OAuth resource (`oauth_resource`) must be an https URL with a host, in \
             visible ASCII without quotes, backslashes, backticks, angle or curly brackets, `^` \
             or `|`, at most 2048 bytes, without credentials, query or fragment"
        );
    }
    if configured.callback_port == Some(0)
        || (configured.callback_port.is_some() && configured.client_id.is_none())
    {
        anyhow::bail!(
            "configured OAuth callback port applies only to a static client ID with a nonzero port"
        );
    }
    if let Some(path) = &configured.callback_path {
        if !newt_mcp_config::mcp::valid_oauth_callback_path(path) {
            anyhow::bail!(
                "configured OAuth callback path (`oauth_callback_path`) must be an absolute path \
                 of non-empty segments of ASCII letters, digits and `-._~`, none of them `.` or \
                 `..`, at most 128 bytes (for example `/callback`)"
            );
        }
        if configured.client_id.is_some() {
            anyhow::bail!(
                "configured OAuth callback path (`oauth_callback_path`) applies only to dynamic \
                 registration, and a static client ID (`oauth_client_id`) uses its callback port \
                 and `/callback`; remove one of the two"
            );
        }
    }
    Ok(())
}

fn client_has_redirect_path(client: &ClientFile, expected_path: &str) -> bool {
    client.redirect_uris.iter().any(|redirect| {
        reqwest::Url::parse(redirect).is_ok_and(|url| {
            url.scheme() == "http"
                && url
                    .host_str()
                    .is_some_and(newt_mcp_client::host_is_loopback)
                && url.path() == expected_path
                && url.query().is_none()
                && url.fragment().is_none()
        })
    })
}

/// Whether a saved client's redirect still suits this login: it has a callback
/// this CLI can serve (on the pinned path when one is pinned), and that callback
/// keeps one server's response from being taken for another's (RFC 9700 §4.4).
/// A pin accepts losing the per-issuer path for this server. Otherwise the
/// client needs the per-issuer path unless the server advertises `iss` support
/// (RFC 9207). A portable client's redirects come from its metadata document
/// and are shared by every issuer, so it always needs `iss`. Discovery and
/// registration share this one predicate, so the two cannot disagree about
/// whether a saved client's redirect suits this login. The rest of what a saved
/// client must satisfy (`client_auth_is_usable`, `dcr_registration_is_eligible`)
/// is checked beside it at both sites.
fn saved_redirect_is_reusable(
    client: &ClientFile,
    issuer: &str,
    iss_supported: bool,
    callback_path: Option<&str>,
) -> bool {
    let separated = match (client_is_portable_cimd(client), callback_path) {
        (true, _) => iss_supported,
        (false, Some(_)) => true,
        (false, None) => {
            iss_supported || client_has_redirect_path(client, &issuer_callback_path(issuer))
        }
    };
    separated && callback_target(client, callback_path).is_ok()
}

async fn resolve_client_registration(
    stored: Option<ClientFile>,
    discovered: &DiscoveredOAuthMeta,
    requested_scope: Option<&str>,
    callback_path: Option<&str>,
    allow_test_loopback_http: bool,
    policy: &OAuthHopPolicy,
) -> anyhow::Result<(ClientFile, bool)> {
    match stored {
        Some(client) if client_is_portable_cimd(&client) => {
            if saved_redirect_is_reusable(
                &client,
                &discovered.issuer,
                discovered.authorization_response_iss_parameter_supported,
                callback_path,
            ) && metadata_supports_cimd(&discovered.extra)
                && valid_client_metadata_document_id(&client.client_id)
                && client_auth_is_usable(&client)
                && dcr_registration_is_eligible(&client, requested_scope).is_ok()
            {
                if let Ok(bound) = bind_client_registration(
                    client,
                    &discovered.issuer,
                    metadata_supports_cimd(&discovered.extra),
                ) {
                    return Ok(bound);
                }
            }
            let registration_endpoint = discovered.registration_endpoint.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "portable MCP OAuth client lacks a usable local callback or RFC 9207 issuer response, and the authorization server has no dynamic registration endpoint"
                )
            })?;
            let replacement = register_public_client(
                registration_endpoint,
                registration_redirect_uris(&discovered.issuer, callback_path),
                &discovered.issuer,
                requested_scope,
                allow_test_loopback_http,
                policy,
            )
            .await?;
            Ok((replacement, true))
        }
        Some(client) if client.issuer.is_some() => {
            let bound = bind_client_registration(
                client,
                &discovered.issuer,
                metadata_supports_cimd(&discovered.extra),
            );
            if let Ok((client, migrated)) = bound {
                if saved_redirect_is_reusable(
                    &client,
                    &discovered.issuer,
                    discovered.authorization_response_iss_parameter_supported,
                    callback_path,
                ) && client_auth_is_usable(&client)
                    && dcr_registration_is_eligible(&client, requested_scope).is_ok()
                {
                    return Ok((client, migrated));
                }
            }
            let registration_endpoint = discovered.registration_endpoint.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "saved MCP OAuth client has a stale issuer, unusable local callback, or non-mix-up-safe redirect, and the authorization server has no dynamic registration endpoint"
                )
            })?;
            let replacement = register_public_client(
                registration_endpoint,
                registration_redirect_uris(&discovered.issuer, callback_path),
                &discovered.issuer,
                requested_scope,
                allow_test_loopback_http,
                policy,
            )
            .await?;
            Ok((replacement, true))
        }
        _legacy => {
            let registration_endpoint = discovered.registration_endpoint.as_deref().ok_or_else(|| {
                anyhow::anyhow!(
                    "MCP OAuth client registration is missing a verified issuer and the selected authorization server has no dynamic registration endpoint; re-register this client with Hermes"
                )
            })?;
            let client = register_public_client(
                registration_endpoint,
                registration_redirect_uris(&discovered.issuer, callback_path),
                &discovered.issuer,
                requested_scope,
                allow_test_loopback_http,
                policy,
            )
            .await?;
            Ok((client, true))
        }
    }
}

fn build_authorization_url(
    endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    challenge: &str,
    resource: &str,
    state: &str,
    scope: Option<&str>,
) -> anyhow::Result<String> {
    let mut url = validate_https_endpoint(endpoint, "authorization endpoint")?;
    // The browser and copyable fallback must receive the same usable request.
    // Check nested URL values before form encoding hides their query keys.
    for value in [url.as_str(), resource, client_id, redirect_uri] {
        require_public_browser_url(value)?;
    }
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("code_challenge", challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("resource", resource)
            .append_pair("state", state);
        if let Some(scope) = scope {
            pairs.append_pair("scope", scope);
        }
    }
    Ok(url.into())
}

/// The three things a login sends or saves about the resource (#3489), each
/// built from the discovered metadata here rather than at the call site in
/// [`run_oauth_flow_cancellable`], so no request can name a different
/// identifier from the others and each is testable without a browser.
impl DiscoveredOAuthMeta {
    /// The URL the browser is sent to: asks for `requested_resource`.
    fn authorization_url(
        &self,
        client_id: &str,
        redirect_uri: &str,
        challenge: &str,
        state: &str,
        scope: Option<&str>,
    ) -> anyhow::Result<String> {
        build_authorization_url(
            &self.authorization_endpoint,
            client_id,
            redirect_uri,
            challenge,
            self.requested_resource(),
            state,
            scope,
        )
    }

    /// The token-endpoint form that redeems an authorization code: asks for the
    /// same `requested_resource` the authorization URL did (RFC 8707).
    fn code_exchange_form(
        &self,
        code: String,
        redirect_uri: &str,
        verifier: &str,
    ) -> Vec<(String, String)> {
        vec![
            ("grant_type".into(), "authorization_code".into()),
            ("code".into(), code),
            ("redirect_uri".into(), redirect_uri.into()),
            ("code_verifier".into(), verifier.into()),
            ("resource".into(), self.requested_resource().into()),
        ]
    }

    /// What a successful login saves, so a refresh reads back the approval and
    /// asks for the same identifier. The login stays bound to `resource`.
    fn saved_meta(&self) -> MetaFile {
        MetaFile {
            resource: self.resource.clone(),
            approved_resource: self.approved_resource.clone(),
            issuer: self.issuer.clone(),
            authorization_endpoint: Some(self.authorization_endpoint.clone()),
            token_endpoint: self.token_endpoint.clone(),
            code_challenge_methods_supported: self.code_challenge_methods_supported.clone(),
            authorization_response_iss_parameter_supported: self
                .authorization_response_iss_parameter_supported,
            extra: self
                .extra
                .iter()
                .filter(|(key, _)| !META_FILE_FIELDS.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        }
    }
}

/// The keys `MetaFile` defines. The authorization server's unrecognised
/// metadata is kept in `extra`, and a key it names like one of these would be
/// read back as that field, so the server could choose the `resource` a
/// refresh asks for.
const META_FILE_FIELDS: [&str; 7] = [
    "resource",
    "approved_resource",
    "issuer",
    "authorization_endpoint",
    "token_endpoint",
    "code_challenge_methods_supported",
    "authorization_response_iss_parameter_supported",
];

/// Run the full MCP OAuth 2.1 authorization-code + PKCE flow for `server_name`.
///
/// `server_url` is the MCP endpoint URL — used for OAuth metadata discovery when
/// no `<name>.meta.json` is present.
///
/// On success writes a Newt-owned hidden credential generation. Hermes' flat
/// records remain read-only interoperability input and are never overwritten.
pub async fn run_oauth_flow(
    server_name: &str,
    server_url: &str,
    configured: &ConfiguredOAuth,
    policy: &OAuthHopPolicy,
    show_url: bool,
) -> anyhow::Result<()> {
    run_oauth_flow_cancellable(
        server_name,
        server_url,
        configured,
        policy,
        None,
        &LoginProgress::with_authorization_link(show_url),
    )
    .await
}

/// Where a login stood when it failed (#3448). A bulk login used to report
/// fifteen different failures as one sentence; the phase says which part of
/// the flow to look at.
#[cfg_attr(not(feature = "rich-tui"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoginPhase {
    /// Reading and locking the credentials already saved for the server.
    Prepare,
    /// Protected-resource and issuer metadata, and the client registration.
    Discovery,
    /// The browser authorization and its loopback callback.
    Callback,
    /// Exchanging the authorization code at the token endpoint.
    TokenExchange,
    /// Publishing the new credential generation.
    Save,
    /// The login is saved; connecting with it and listing tools.
    Reconnect,
}

#[cfg_attr(not(feature = "rich-tui"), allow(dead_code))]
impl LoginPhase {
    const ALL: [Self; 6] = [
        Self::Prepare,
        Self::Discovery,
        Self::Callback,
        Self::TokenExchange,
        Self::Save,
        Self::Reconnect,
    ];
}

impl std::fmt::Display for LoginPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Prepare => "reading saved credentials",
            Self::Discovery => "discovery and client registration",
            Self::Callback => "browser authorization",
            Self::TokenExchange => "token exchange",
            Self::Save => "saving the login",
            Self::Reconnect => "login saved, reconnect",
        })
    }
}

/// The phase a running login has reached, read by its caller when it fails.
/// The flow's own errors keep their text; the phase rides beside them.
#[derive(Debug, Clone, Default)]
pub(crate) struct LoginProgress(std::sync::Arc<LoginState>);

#[derive(Debug, Default)]
struct LoginState {
    phase: std::sync::atomic::AtomicU8,
    callback_deadline: std::sync::OnceLock<std::time::Instant>,
    authorization_link: std::sync::OnceLock<newt_core::agent_identity::Secret>,
    show_url: bool,
}

const CALLBACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

impl LoginProgress {
    pub(crate) fn with_authorization_link(show_url: bool) -> Self {
        Self(std::sync::Arc::new(LoginState {
            show_url,
            ..LoginState::default()
        }))
    }

    #[cfg_attr(not(feature = "rich-tui"), allow(dead_code))]
    pub(crate) fn pending_authorization_link(&self) -> Option<&str> {
        if self.phase() != LoginPhase::Callback
            || *self.0.callback_deadline.get()? <= std::time::Instant::now()
        {
            return None;
        }
        Some(self.0.authorization_link.get()?.expose())
    }

    pub(crate) fn pending_label(&self, now: std::time::Instant) -> String {
        if self.phase() == LoginPhase::Callback {
            if let Some(deadline) = self.0.callback_deadline.get() {
                let left = deadline.saturating_duration_since(now);
                let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
                return format!(
                    "browser sign-in pending · {}:{:02} left when opened",
                    seconds / 60,
                    seconds % 60
                );
            }
        }
        self.phase().to_string()
    }

    fn enter(&self, phase: LoginPhase) {
        self.0
            .phase
            .store(phase as u8, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg_attr(not(feature = "rich-tui"), allow(dead_code))]
    pub(crate) fn phase(&self) -> LoginPhase {
        LoginPhase::ALL[usize::from(self.0.phase.load(std::sync::atomic::Ordering::Relaxed))]
    }
}

/// A pre-registered client cannot be used with this issuer: its shared
/// `/callback` path needs the RFC 9207 `iss` response parameter, and the
/// issuer does not advertise it. No local permission supplies that.
#[derive(Debug)]
pub(crate) struct StaticClientNeedsIssuerParameter {
    pub(crate) issuer: String,
}

impl std::fmt::Display for StaticClientNeedsIssuerParameter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "authorization server `{}` does not advertise the RFC 9207 `iss` response parameter; \
             a static OAuth client on the shared `/callback` path needs it to defend against \
             authorization-server mix-up",
            self.issuer
        )
    }
}

impl std::error::Error for StaticClientNeedsIssuerParameter {}

/// The token endpoint refused the authorization code. `code` is the OAuth
/// error code when it is one of the safe ones; never the response body.
#[derive(Debug)]
pub(crate) struct TokenExchangeRefused {
    pub(crate) status: reqwest::StatusCode,
    pub(crate) code: Option<String>,
}

impl std::fmt::Display for TokenExchangeRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Token exchange failed: HTTP {}", self.status)?;
        match &self.code {
            Some(code) => write!(f, " — OAuth error `{code}`"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for TokenExchangeRefused {}

/// Operator-pinned OAuth settings for one server (Claude's `oauth` object,
/// newt's `oauth_*` TOML fields).
#[derive(Debug, Clone, Default)]
pub struct ConfiguredOAuth {
    /// Pre-registered public PKCE client; skips dynamic registration.
    pub client_id: Option<String>,
    /// Pinned requested scopes, replacing the discovered set.
    pub scopes: Option<String>,
    /// Fixed port of the static client's registered loopback callback.
    pub callback_port: Option<u16>,
    /// Approved protected-resource identifier when the server's metadata
    /// advertises a `resource` other than its URL (#3489). The metadata must
    /// still equal it exactly.
    pub resource: Option<String>,
    /// Fixed path of the loopback callback to register, for a server that only
    /// accepts a fixed `redirect_uri` path. Dynamic registration only.
    pub callback_path: Option<String>,
}

impl ConfiguredOAuth {
    pub fn from_entry(entry: &newt_mcp_config::mcp::McpServerEntry) -> Self {
        Self {
            client_id: entry.oauth_client_id.clone(),
            scopes: entry.oauth_scopes.clone(),
            callback_port: entry.oauth_callback_port,
            resource: entry.oauth_resource.clone(),
            callback_path: entry.oauth_callback_path.clone(),
        }
    }
}

/// Steps 1–2 of the flow: OAuth discovery and client selection — everything
/// that decides the authorization URL before a listener binds or a browser
/// opens. Returns the discovered metadata, the client and the scope to request.
async fn select_oauth_client(
    server_url: &str,
    allow_test_loopback_http: bool,
    stored_client: Option<ClientFile>,
    prior_token: Option<&TokenFile>,
    prior_meta: Option<&MetaFile>,
    configured: &ConfiguredOAuth,
    policy: &OAuthHopPolicy,
) -> anyhow::Result<(DiscoveredOAuthMeta, ClientFile, Option<String>)> {
    validate_configured_oauth(configured)?;
    // A static client never registers, so discovery must not demand a dynamic
    // registration endpoint or match a saved client; issuer, PKCE and network
    // checks still apply.
    let is_static = configured.client_id.is_some();
    let discovery_client = stored_client
        .as_ref()
        .filter(|client| client.issuer.is_some() || client_is_portable_cimd(client))
        .filter(|_| !is_static);

    // ── 1. OAuth server metadata ──────────────────────────────────────────
    // Explicit authentication always rediscovers: RFC 9728 allows the resource
    // to change AS metadata, and stale cached issuer state must not silently win.
    let discovered = discover_oauth_meta_within_budget_for_client(
        server_url,
        allow_test_loopback_http,
        discovery_client,
        !is_static,
        policy,
        configured,
        &DiscoveryBudget::new(OAUTH_DISCOVERY_BUDGET),
    )
    .await?;
    // Pinned scopes (Claude's `oauth.scopes`) are the requested set, not a
    // hint: they replace the discovered and previously granted scopes.
    let requested_scope = match &configured.scopes {
        Some(pinned) => Some(pinned.clone()),
        None => {
            let prior_scope = prior_scope_for_binding(
                prior_token,
                prior_meta,
                &discovered.resource,
                &discovered.issuer,
            );
            merge_scopes(discovered.scope.as_deref(), prior_scope.as_deref())
        }
    };
    // ── 2. Client registration ────────────────────────────────────────────
    // A static public client ID supplied by the operator (e.g. Claude's
    // `oauth.clientId`) short-circuits dynamic client registration: the
    // authorization server already knows this pre-registered public PKCE
    // client, so newt builds the client file directly and skips DCR.
    let client = match configured.client_id.as_deref() {
        Some(client_id) => static_public_client(client_id, configured.callback_port, &discovered)?,
        None => {
            resolve_client_registration(
                stored_client,
                &discovered,
                requested_scope.as_deref(),
                configured.callback_path.as_deref(),
                allow_test_loopback_http,
                policy,
            )
            .await?
            .0
        }
    };
    Ok((discovered, client, requested_scope))
}

/// Interactive variant using the terminal owner's existing cancellation flag.
pub(crate) async fn run_oauth_flow_cancellable(
    server_name: &str,
    server_url: &str,
    configured: &ConfiguredOAuth,
    policy: &OAuthHopPolicy,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    progress: &LoginProgress,
) -> anyhow::Result<()> {
    prepare_login(
        server_name,
        server_url,
        configured,
        policy,
        cancel,
        progress,
        true,
    )
    .await?
    .await
}

pub(crate) async fn prepare_oauth_flow(
    server_name: &str,
    server_url: &str,
    configured: &ConfiguredOAuth,
    policy: &OAuthHopPolicy,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    progress: &LoginProgress,
) -> anyhow::Result<impl std::future::Future<Output = anyhow::Result<()>> + Send + 'static> {
    prepare_login(
        server_name,
        server_url,
        configured,
        policy,
        cancel,
        progress,
        false,
    )
    .await
}

async fn prepare_login(
    server_name: &str,
    server_url: &str,
    configured: &ConfiguredOAuth,
    policy: &OAuthHopPolicy,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    progress: &LoginProgress,
    foreground_output: bool,
) -> anyhow::Result<impl std::future::Future<Output = anyhow::Result<()>> + Send + 'static> {
    progress.enter(LoginPhase::Prepare);
    check_login_cancel(cancel.as_deref())?;
    validate_browser_resource(server_url)?;
    let dir = {
        let home = platform_home_dir()
            .ok_or_else(|| anyhow::anyhow!("neither HOME nor USERPROFILE is set"))?;
        let d = home.join(".hermes").join("mcp-tokens");
        std::fs::create_dir_all(&d)?;
        d
    };

    // Validate the Hermes compatibility paths and case-fold identity before any
    // discovery or browser side effect.
    let _ = portable_credential_paths(&dir, server_name)?;
    let _ = credential_lock_path(&dir, server_name)?;

    let (initial_snapshot, initial_hermes_cursor, stored_client, prior_token, prior_meta): (
        CredentialSnapshot,
        HermesCursor,
        Option<ClientFile>,
        Option<TokenFile>,
        Option<MetaFile>,
    ) = {
        let transaction = acquire_credential_lock(&dir, server_name)?;
        let had_manifest = credential_manifest_path(&dir, server_name).exists();
        if let Err(error) = migrate_legacy_credentials(&dir, server_name, &transaction) {
            if had_manifest {
                return Err(error).with_context(|| {
                    format!(
                        "validating {title} MCP credential generation",
                        title = newt_core::build_info::agent_title()
                    )
                });
            }
            tracing::warn!(
                "ignoring unusable legacy MCP credentials for `{server_name}` during explicit re-authentication: {error:#}"
            );
        }
        let before = credential_snapshot(&dir, server_name)?;
        let records = match read_credential_records(&dir, server_name) {
            Ok(records) => records,
            Err(error) if !had_manifest => {
                tracing::warn!(
                    "legacy MCP credential hints for `{server_name}` are unusable; registering fresh: {error:#}"
                );
                CredentialRecords::default()
            }
            Err(error) => return Err(error),
        };
        let snapshot = credential_snapshot(&dir, server_name)?;
        if before != snapshot {
            anyhow::bail!(
                "MCP credentials for `{server_name}` changed while authorization state was being prepared; retry `newt auth`"
            );
        }
        let cursor = match read_credential_manifest(&dir, server_name)? {
            Some(manifest) => manifest_hermes_cursor(&manifest),
            None => hermes_cursor_from_snapshot(
                &snapshot,
                &portable_credential_paths(&dir, server_name)?,
            ),
        };
        (
            snapshot,
            cursor,
            records.client,
            records.token,
            records.meta,
        )
    };
    progress.enter(LoginPhase::Discovery);
    let (discovered, client, requested_scope) = select_oauth_client(
        server_url,
        false,
        stored_client,
        prior_token.as_ref(),
        prior_meta.as_ref(),
        configured,
        policy,
    )
    .await?;
    let token_endpoint = discovered.token_endpoint.clone();
    let issuer = discovered.issuer.clone();
    let meta = discovered.saved_meta();
    let callback = callback_target(&client, configured.callback_path.as_deref())?;

    progress.enter(LoginPhase::Callback);
    // Bind the callback listener NOW (before opening the browser) so the port
    // is guaranteed to be open when the browser redirects back.
    let listener = TcpListener::bind(callback.bind_addr)
        .map_err(|error| CallbackBindFailed::new(callback.bind_addr.port(), error.kind()))?;
    let actual_port = listener.local_addr()?.port();

    // If the stored redirect_uri had no fixed port, use the OS-selected port.
    let redirect_uri = if callback.bind_addr.port() == 0 {
        let mut actual = reqwest::Url::parse(&callback.redirect_uri)?;
        actual
            .set_port(Some(actual_port))
            .map_err(|()| anyhow::anyhow!("cannot set callback port"))?;
        actual.into()
    } else {
        callback.redirect_uri
    };

    // ── 3. PKCE ───────────────────────────────────────────────────────────
    let pkce = gen_pkce()?;
    let state = random_state()?;

    // ── 4. Authorization URL ──────────────────────────────────────────────
    let auth_url = discovered.authorization_url(
        &client.client_id,
        &redirect_uri,
        &pkce.challenge,
        &state,
        requested_scope.as_deref(),
    )?;

    check_login_cancel(cancel.as_deref())?;

    // ── 5. Open browser ───────────────────────────────────────────────────
    println!("\nMCP OAuth: authorization required for `{server_name}`.");
    if let Some(approved) = &discovered.approved_resource {
        println!(
            "{}",
            approved_resource_notice(approved, &issuer, server_url)
        );
    }
    println!(
        "{}",
        authorization_link_notice(&issuer, &auth_url, progress.0.show_url)
    );
    static CALLBACK_HINT_SHOWN: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if let Some(note) =
        callback_path_note_once(server_name, configured, &client, &CALLBACK_HINT_SHOWN)
    {
        println!("{note}");
    }

    // Best-effort browser open — failure is not fatal; the user can paste.
    let deadline = *progress
        .0
        .callback_deadline
        .get_or_init(|| std::time::Instant::now() + CALLBACK_TIMEOUT);
    let _ = open_browser(&auth_url);
    if !foreground_output {
        let _ = progress
            .0
            .authorization_link
            .set(newt_core::agent_identity::Secret::new(auth_url));
    }

    // ── 6. Wait for callback ──────────────────────────────────────────────
    println!("\nWaiting for authorization callback on port {actual_port}…");

    let server_name = server_name.to_owned();
    let policy = policy.clone();
    let progress = progress.clone();
    Ok(async move {
        // Hand the already-bound listener to the blocking callback waiter via a
        // tokio blocking task so we don't freeze the async runtime.
        let expected_callback_path = callback.path;
        let expected_state = state.clone();
        let expected_issuer = issuer.clone();
        let issuer_parameter_advertised = discovered.authorization_response_iss_parameter_supported;
        let callback_cancel = cancel.clone();
        let callback = tokio::task::spawn_blocking(move || {
            wait_for_oauth_callback_until(
                listener,
                expected_callback_path,
                expected_state,
                expected_issuer,
                issuer_parameter_advertised,
                callback_cancel,
                deadline,
            )
        });
        let code = active_callback_code(callback, cancel.as_deref()).await?;

        progress.enter(LoginPhase::TokenExchange);
        // ── 7. Token exchange ─────────────────────────────────────────────────
        if foreground_output {
            println!("Authorization code received — exchanging for tokens…");
        }

        let token_url =
            validate_discovery_hop_with_policy(&token_endpoint, "token endpoint", false, &policy)?;
        let token_http = fenced_client_for_url_with_policy(&token_url, false, &policy).await?;
        let mut token_form = discovered.code_exchange_form(code, &redirect_uri, &pkce.verifier);
        let token_request = apply_client_authentication(
            token_http.post(token_url.clone())?,
            &client,
            &mut token_form,
        )?;
        let exchange = token_request.form(&token_form);
        check_login_cancel(cancel.as_deref())?;
        let resp = exchange.send().await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = bounded_response_body(resp).await.unwrap_or_default();
            return Err(TokenExchangeRefused {
                status,
                code: safe_oauth_error_code_of(&body),
            }
            .into());
        }

        let body = bounded_response_body(resp).await?;
        let tok = parse_token_response(&body)?;

        check_login_cancel(cancel.as_deref())?;

        progress.enter(LoginPhase::Save);
        // ── 8. Persist ────────────────────────────────────────────────────────
        let transaction = acquire_credential_lock(&dir, &server_name)?;
        check_login_cancel(cancel.as_deref())?;
        ensure_credential_snapshot(&dir, &server_name, &initial_snapshot)?;
        let token = updated_token_file(
            &tok.access_token,
            tok.refresh_token.as_deref(),
            tok.expires_in,
            &tok.extra,
            &discovered.resource,
            &discovered.issuer,
        );
        check_login_cancel(cancel.as_deref())?;
        publish_credential_generation(
            &dir,
            &server_name,
            &CredentialBundle {
                token,
                meta,
                client,
            },
            initial_hermes_cursor,
            &transaction,
        )
        .with_context(|| format!("persisting OAuth credential generation for `{server_name}`"))?;

        if foreground_output {
            println!(
                "Saved credentials privately for `{}`.",
                server_name.escape_debug()
            );
        }
        Ok(())
    })
}

/// The listener may have accepted a code just before the operator cancelled the job.
async fn active_callback_code(
    callback: tokio::task::JoinHandle<anyhow::Result<String>>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> anyhow::Result<String> {
    let code = callback.await??;
    check_login_cancel(cancel)?;
    Ok(code)
}

fn authorization_link_notice(issuer: &str, auth_url: &str, show_url: bool) -> String {
    let host = reqwest::Url::parse(issuer)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown issuer".into());
    if show_url {
        format!("Opening your browser for {host}…\n{auth_url}")
    } else {
        format!(
            "Opening your browser for {host}…\nUse Show sign-in link in the picker or `newt auth --show-url <server>` to display the link."
        )
    }
}

fn callback_path_note_once(
    server_name: &str,
    configured: &ConfiguredOAuth,
    client: &ClientFile,
    shown: &std::sync::atomic::AtomicBool,
) -> Option<String> {
    callback_path_note(server_name, configured, client).filter(|_| {
        configured.callback_path.is_some()
            || !shown.swap(true, std::sync::atomic::Ordering::Relaxed)
    })
}

/// What a login says about the callback path. A rejected `redirect_uri` is a
/// page in the browser that newt never sees, so a login with no path pinned
/// says what to try. A login on a pinned path says so, because the pin gives up
/// newt's per-issuer callback separation for this server. A static client gets
/// nothing: a pin does not apply to it.
fn callback_path_note(
    server_name: &str,
    configured: &ConfiguredOAuth,
    client: &ClientFile,
) -> Option<String> {
    match configured.callback_path.as_deref() {
        Some(path) => Some(format!(
            "Callback path (oauth_callback_path): `{path}`. {title}'s per-issuer callback \
             separation is off for `{server_name}`; the `state` check and, when the server \
             returns it, `iss` remain.",
            title = newt_core::build_info::agent_title()
        )),
        None if client_is_static(client) => None,
        None => Some(format!(
            "(If the browser reports `redirect_uri not allowed for this client`, this server may \
             accept only a fixed callback path. `oauth_callback_path = \"/callback\"` on \
             `{server_name}`'s entry (in mcp.toml, or in config.toml where the server is \
             defined) registers that path instead, at the cost of {agent}'s per-issuer callback \
             separation; then run `newt auth {server_name}` again.)",
            agent = newt_core::build_info::agent_name()
        )),
    }
}

fn check_login_cancel(cancel: Option<&std::sync::atomic::AtomicBool>) -> anyhow::Result<()> {
    anyhow::ensure!(
        !cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)),
        "MCP login cancelled"
    );
    Ok(())
}

#[path = "callback_listener.rs"]
mod callback_listener;
use callback_listener::wait_for_oauth_callback_until;

#[cfg(test)]
fn wait_for_oauth_callback(
    listener: std::net::TcpListener,
    expected_callback_path: String,
    expected_state: String,
    expected_issuer: String,
    issuer_parameter_advertised: bool,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> anyhow::Result<String> {
    wait_for_oauth_callback_until(
        listener,
        expected_callback_path,
        expected_state,
        expected_issuer,
        issuer_parameter_advertised,
        cancel,
        std::time::Instant::now() + CALLBACK_TIMEOUT,
    )
}

#[cfg(test)]
fn urlencoding_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{b:02X}"));
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "oauth_flow_tests.rs"]
mod tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:48 EST | Date: 2026-12-25
