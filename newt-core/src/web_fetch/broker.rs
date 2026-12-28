//! Prepare an operator-selected, credential-free HTTPS request. The broker
//! checks live evidence after DNS and before attaching any authorization.

use super::{
    admit, check_net, pinned_builder, screened_addresses, Caveats, FetchResult, Scope,
    TokioResolver, Url, WebFetchError,
};

pub(crate) fn validate(grant: &Caveats, destination: &Url) -> FetchResult<()> {
    admit(grant)?;
    if destination.scheme() != "https"
        || !destination.username().is_empty()
        || destination.password().is_some()
        || destination.fragment().is_some()
    {
        return Err(WebFetchError::denied("invalid broker destination"));
    }
    let host = destination
        .host_str()
        .ok_or_else(|| WebFetchError::denied("missing broker host"))?;
    check_net(&grant.net, host)
}

pub(crate) async fn prepare(
    grant: &Caveats,
    destination: &Url,
) -> FetchResult<reqwest::RequestBuilder> {
    validate(grant, destination)?;
    let host = destination
        .host_str()
        .ok_or_else(|| WebFetchError::denied("missing broker host"))?;
    let port = destination
        .port_or_known_default()
        .ok_or_else(|| WebFetchError::denied("missing broker port"))?;
    // Use only the configured system resolver. The broker has no public
    // fallback, ambient proxy, redirects, private-space exception or retry.
    let resolver = TokioResolver::builder_tokio()
        .and_then(|builder| builder.build())
        .map_err(|_| WebFetchError::denied("system resolver unavailable"))?;
    let pinned = screened_addresses(grant, &Scope::none(), &resolver, host, port).await?;
    if pinned.is_empty() {
        return Err(WebFetchError::denied("no permitted broker address"));
    }
    let client = pinned_builder(host, &pinned)
        .no_proxy()
        .https_only(true)
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| WebFetchError::denied("broker transport unavailable"))?;
    Ok(client.get(destination.clone()))
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:08 EST | Date: 2026-12-25
