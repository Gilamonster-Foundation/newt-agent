//! Resolve public roles to configured worker routes and preview their memory budget.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroU64;

use anyhow::{anyhow, ensure, Context, Result};
use reqwest::Url;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    profiles: BTreeMap<String, Profile>,
    roles: BTreeMap<String, String>,
    budget_mib: Option<NonZeroU64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    endpoint: String,
    model: String,
    worker_peak_mib: Option<NonZeroU64>,
}

#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) endpoint: Url,
    pub(crate) model: String,
}

pub(crate) struct Catalog {
    routes: BTreeMap<String, Target>,
    budget_mib: Option<NonZeroU64>,
    peaks: HashMap<Url, NonZeroU64>,
}

#[derive(Serialize)]
pub(crate) struct Plan {
    pub(crate) required_mib: u64,
    pub(crate) budget_mib: u64,
    pub(crate) fits: bool,
    pub(crate) shortfall_mib: u64,
}

impl Catalog {
    pub(crate) fn parse(input: &str) -> Result<Self> {
        // TOML diagnostics include source snippets; configuration can contain credentials.
        let config: Config = toml::from_str(input).map_err(|error| {
            let offset = error.span().map_or(0, |span| span.start);
            anyhow!(
                "invalid catalog TOML near byte {offset}: check profiles, roles and memory fields"
            )
        })?;
        ensure!(!config.roles.is_empty(), "configure at least one role");
        let mut targets = BTreeMap::new();
        let mut peaks = HashMap::new();
        for (name, profile) in config.profiles {
            ensure!(valid_name(&name), "invalid profile name");
            ensure!(valid_name(&profile.model), "invalid served model name");
            let endpoint = chat_endpoint(&profile.endpoint)?;
            if let Some(peak) = profile.worker_peak_mib {
                if let Some(previous) = peaks.insert(endpoint.clone(), peak) {
                    ensure!(
                        previous == peak,
                        "conflicting worker peaks for a single endpoint"
                    );
                }
            }
            targets.insert(
                name,
                Target {
                    endpoint,
                    model: profile.model,
                },
            );
        }
        let mut routes = BTreeMap::new();
        for (role, profile) in config.roles {
            ensure!(valid_name(&role), "invalid role name");
            let target = targets
                .get(&profile)
                .context("role references an unknown profile")?;
            routes.insert(role, target.clone());
        }
        Ok(Self {
            routes,
            peaks,
            budget_mib: config.budget_mib,
        })
    }

    pub(crate) fn roles(&self) -> impl Iterator<Item = &str> {
        self.routes.keys().map(String::as_str)
    }

    pub(crate) fn resolve(&self, role: &str) -> Option<&Target> {
        self.routes.get(role)
    }

    /// Preview the configured workers required together, using the qualified peak for each.
    pub(crate) fn plan(&self, roles: &[String]) -> Result<Plan> {
        ensure!(!roles.is_empty(), "request at least one role");
        let budget_mib = self
            .budget_mib
            .context("configure a positive budget_mib for previews")?
            .get();
        let mut required_mib = 0_u64;
        let mut workers = HashSet::new();
        for role in roles {
            let target = self
                .resolve(role)
                .context("requested role is not in the catalog")?;
            if workers.insert(&target.endpoint) {
                let peak = self
                    .peaks
                    .get(&target.endpoint)
                    .context("requested worker has no qualified worker_peak_mib")?;
                required_mib = required_mib
                    .checked_add(peak.get())
                    .context("combined worker peaks exceed the supported range")?;
            }
        }
        Ok(Plan {
            required_mib,
            budget_mib,
            fits: required_mib <= budget_mib,
            shortfall_mib: required_mib.saturating_sub(budget_mib),
        })
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(|ch| ch.is_whitespace() || ch.is_control())
}

fn chat_endpoint(base: &str) -> Result<Url> {
    // URL parsing alone accepts implicit authority and normalizes ambiguous slashes.
    let (_, remainder) = base
        .split_once("://")
        .context("endpoint must be an absolute HTTP(S) API base")?;
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    ensure!(
        !authority.is_empty()
            && !authority.contains('@')
            && !base.contains('\\')
            && valid_name(base),
        "endpoint must contain an unambiguous host and no credentials"
    );
    let mut url = Url::parse(base).map_err(|_| anyhow!("invalid worker endpoint URL"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.query().is_none()
            && url.fragment().is_none(),
        "endpoint must be an HTTP(S) API base with no query or fragment"
    );
    ensure!(
        url.path().trim_end_matches('/').ends_with("/v1"),
        "endpoint must end in /v1"
    );
    let path = format!("{}/chat/completions", url.path().trim_end_matches('/'));
    url.set_path(&path);
    Ok(url)
}

#[cfg(test)]
#[path = "catalog_tests.rs"]
mod tests;
