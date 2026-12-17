//! Memory measurements supplied by a router-side provider. Newt never derives
//! a weight or KV estimate from model names or parameter counts.

use super::{display_router_state, fetch_llamacpp_models, BackendKind, ProbeResponseShape};
use crate::confined_exec::{ConstrainedExecutor, ExecOrigin, ExecRequest, NetGrant};
use crate::{Caveats, Scope};
use anyhow::{anyhow, ensure};
use newt_policy::caveats::{spawn_net_scope, ScopeExt};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};

#[derive(Debug, Deserialize)]
pub struct FootprintReport {
    pub mem_available_gib: f64,
    pub pool_gib: f64,
    pub reserve_gib: f64,
    pub overhead_gib: f64,
    pub budget_gib: f64,
    pub models_max: usize,
    pub loaded: Vec<String>,
    pub models: Vec<ModelFootprint>,
    pub groups: Vec<FootprintGroup>,
}

#[derive(Debug, Deserialize)]
pub struct ModelFootprint {
    pub id: String,
    pub status: String,
    pub ctx: u64,
    pub kv_type: String,
    pub source: String,
    pub fit_gib: f64,
    pub kv_gib: f64,
    pub extras_gib: f64,
    pub resident_gib: f64,
    pub estimated: bool,
    pub tier: String,
    pub fits_now: bool,
    pub fits_alone: bool,
}

#[derive(Debug, Deserialize)]
pub struct FootprintGroup {
    pub models: Vec<String>,
    pub tiers: Vec<String>,
    pub allowed_now: bool,
    pub total_gib: f64,
    pub headroom_gib: f64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LoadPlan {
    AlreadyLoaded,
    Fits,
    Evict(Vec<String>),
    AloneOnly(Vec<String>),
    TooBig,
    /// No safe decision from an incomplete or changing residency snapshot.
    Unavailable,
}

impl FootprintReport {
    /// Co-residency at the configured budget, independent of current occupants.
    pub fn partners<'a>(&'a self, target: &'a ModelFootprint) -> impl Iterator<Item = &'a str> {
        self.models
            .iter()
            .filter(move |other| {
                self.models_max > 1
                    && target.fits_alone
                    && other.fits_alone
                    && other.id != target.id
                    && other.resident_gib + target.resident_gib <= self.budget_gib
            })
            .map(|other| other.id.as_str())
    }

    pub fn summary(&self) -> String {
        format!(
            "{:.1} GiB free · {:.1} budget · {}/{} slots used",
            self.mem_available_gib,
            self.budget_gib,
            self.loaded.len(),
            self.models_max
        )
    }

    pub fn columns(&self, model: &ModelFootprint) -> [String; 5] {
        let marker = match self.plan(&model.id) {
            LoadPlan::AlreadyLoaded => "[loaded]".into(),
            LoadPlan::Fits => "fits".into(),
            LoadPlan::Evict(names) => format!("evict {}", names.join(", ")),
            LoadPlan::AloneOnly(_) => "alone only".into(),
            LoadPlan::TooBig => "too big for router (solo mode)".into(),
            LoadPlan::Unavailable => format!("{} · fit unknown", model.status),
        };
        [
            format!("{:.1} GiB", model.resident_gib),
            model.tier.clone(),
            model.ctx.to_string(),
            format!("{:.1} GiB", model.kv_gib),
            marker,
        ]
    }

    /// At a given eviction count, the largest residents release the most
    /// memory. The first feasible prefix therefore minimizes the number of
    /// evictions and maximizes headroom among plans of that length.
    pub fn plan(&self, id: &str) -> LoadPlan {
        use std::collections::HashSet;
        let Some(target) = self.models.iter().find(|model| model.id == id) else {
            return LoadPlan::Unavailable;
        };
        let loaded: HashSet<_> = self.loaded.iter().map(String::as_str).collect();
        let mut seen = HashSet::new();
        let mut residents = Vec::new();
        for model in &self.models {
            if !seen.insert(model.id.as_str())
                || model.id.is_empty()
                || !model.resident_gib.is_finite()
                || model.resident_gib <= 0.0
                || !matches!(model.status.as_str(), "unloaded" | "loaded")
                || loaded.contains(model.id.as_str()) != (model.status == "loaded")
            {
                return LoadPlan::Unavailable;
            }
            if model.status == "loaded" {
                residents.push(model);
            }
        }
        if residents.len() != self.loaded.len()
            || loaded.len() != residents.len()
            || self.models_max == 0
            || !self.budget_gib.is_finite()
            || !self.mem_available_gib.is_finite()
            || self.mem_available_gib < 0.0
            || !self.reserve_gib.is_finite()
            || self.reserve_gib < 0.0
        {
            return LoadPlan::Unavailable;
        }
        if loaded.contains(id) {
            return LoadPlan::AlreadyLoaded;
        }
        if !target.fits_alone || target.resident_gib > self.budget_gib {
            return LoadPlan::TooBig;
        }
        residents.sort_by(|a, b| {
            b.resident_gib
                .total_cmp(&a.resident_gib)
                .then(a.id.cmp(&b.id))
        });
        let mut room = (self.mem_available_gib - self.reserve_gib).min(
            self.budget_gib
                - residents
                    .iter()
                    .map(|model| model.resident_gib)
                    .sum::<f64>(),
        );
        let mut evict = Vec::new();
        for evicted in 0..=residents.len() {
            // The provider rounds to tenths of a GiB. Tolerate only arithmetic
            // roundoff at an exact boundary, never an extra tenth of a GiB.
            if residents.len() - evicted < self.models_max
                && target.resident_gib - room <= f64::EPSILON * self.budget_gib * 4.0
            {
                if !evict.is_empty() {
                    return if self.partners(target).next().is_some() {
                        LoadPlan::Evict(evict)
                    } else {
                        LoadPlan::AloneOnly(evict)
                    };
                }
                if target.fits_now {
                    return LoadPlan::Fits;
                }
            }
            if let Some(victim) = residents.get(evicted) {
                room += victim.resident_gib;
                evict.push(victim.id.clone());
            }
        }
        LoadPlan::Unavailable
    }
}

#[derive(Debug, Serialize)]
pub struct RoughModel {
    pub id: String,
    pub state: String,
    pub size_bytes: Option<u64>,
}

impl RoughModel {
    pub fn columns(&self) -> String {
        let size = self
            .rough_gib()
            .map_or_else(|| "size unknown".into(), |n| format!("{n:.1} GiB"));
        format!("{size} rough  [{}]", self.state)
    }

    pub fn rough_gib(&self) -> Option<f64> {
        self.size_bytes.map(|b| b as f64 / (1u64 << 30) as f64)
    }
}

#[derive(Debug)]
pub enum FootprintView {
    /// Original bytes preserve additional provider fields for JSON consumers.
    Provider {
        report: FootprintReport,
        json: Vec<u8>,
    },
    Rough {
        models: Vec<RoughModel>,
        warning: Option<String>,
    },
}

/// The caller supplies the effective grants for this invocation. Configuring
/// a provider command does not grant it any additional authority.
pub async fn probe(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: Option<&str>,
    kind: BackendKind,
    command: Option<&str>,
    workspace: &Path,
    grants: &Caveats,
) -> anyhow::Result<FootprintView> {
    let result = match command {
        Some(command) => Some(run_provider(command, workspace, grants).await),
        None => None,
    };
    read_footprints(client, endpoint, api_key, kind, result).await
}

async fn run_provider(
    command: &str,
    workspace: &Path,
    grants: &Caveats,
) -> anyhow::Result<Vec<u8>> {
    const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
    let commands = crate::approve::split_command(command).map_err(anyhow::Error::msg)?;
    let [argv] = commands.as_slice() else {
        anyhow::bail!("expected a single provider command")
    };
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| anyhow!("empty provider command"))?;
    ensure!(
        grants.exec.permits(program),
        "provider executable is outside the exec grant"
    );
    let mut caveats = grants.clone();
    caveats.net = spawn_net_scope(&grants.net);
    caveats.fs_write = Scope::none();
    let net = if caveats.net == Scope::none() {
        NetGrant::DenyAll
    } else {
        NetGrant::Unrestricted
    };
    let request = ExecRequest::new(
        ExecOrigin::AgentInfluenced,
        program,
        args,
        workspace,
        caveats,
    )
    .net_grant(net)
    .timeout(Duration::from_secs(8))
    .keep_output_tail(OUTPUT_LIMIT + 1);
    let output = ConstrainedExecutor::run_async(request).await?;
    ensure!(!output.timed_out, "provider timed out");
    ensure!(
        output.success,
        "provider exited unsuccessfully (code {:?})",
        output.code
    );
    ensure!(
        output.stdout.len() <= OUTPUT_LIMIT,
        "provider output exceeded size limit"
    );
    Ok(output.stdout)
}

pub(super) async fn read_footprints(
    client: &reqwest::Client,
    endpoint: &str,
    api_key: Option<&str>,
    kind: BackendKind,
    provider: Option<anyhow::Result<Vec<u8>>>,
) -> anyhow::Result<FootprintView> {
    let warning = if let Some(result) = provider {
        match result.and_then(|json| Ok((serde_json::from_slice(&json)?, json))) {
            Ok((report, json)) => return Ok(FootprintView::Provider { report, json }),
            Err(error) => Some(format!(
                "Footprint provider failed: {}",
                error.to_string().lines().next().unwrap_or("unknown error")
            )),
        }
    } else {
        None
    };
    if kind == BackendKind::Ollama {
        let tags = super::fetch_ollama_tags(client, endpoint, api_key).await?;
        let warm = super::api_for(kind)
            .warm_models(client, endpoint, api_key)
            .await;
        let models = super::parse_ollama_ps(&tags)
            .into_iter()
            .map(|model| RoughModel {
                state: match &warm {
                    Some(names) if names.contains(&model.name) => "loaded",
                    Some(_) => "unloaded",
                    None => "unknown",
                }
                .into(),
                id: model.name,
                size_bytes: model.size_bytes.filter(|&n| n > 0),
            })
            .collect();
        return Ok(FootprintView::Rough { models, warning });
    }
    let list = match fetch_llamacpp_models(client, endpoint, api_key).await {
        Ok(list) if list["data"].is_array() || list.is_array() => list,
        _ => super::openai_models_json(client, endpoint, api_key).await?,
    };
    let entries = list["data"]
        .as_array()
        .or_else(|| list.as_array())
        .ok_or(ProbeResponseShape("data"))?;
    let models = entries
        .iter()
        .filter_map(|entry| {
            let id = entry["id"].as_str().or_else(|| entry["model"].as_str())?;
            let state = display_router_state(entry);
            let loaded_size = entry["meta"]["size"]
                .as_u64()
                .filter(|&n| state == "loaded" && n > 0);
            Some(RoughModel {
                id: id.into(),
                state,
                size_bytes: loaded_size
                    .or_else(|| entry["size"].as_u64())
                    .filter(|&n| n > 0),
            })
        })
        .collect();
    Ok(FootprintView::Rough { models, warning })
}
