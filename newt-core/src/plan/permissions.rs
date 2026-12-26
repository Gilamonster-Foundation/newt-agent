//! Permission requests for flock plans. Only typed metadata reaches this table.

use super::{CaveatPolicy, Plan, Subtask};
use crate::{Caveats, CountBound, Scope};
use newt_policy::CaveatsExt as _;
use serde::{Deserialize, Serialize};

/// A closed vocabulary shared by the authoring prompt and the plan reader.
/// Unknown tokens and steps with no permission request default to no access.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Needs {
    ReadOnly,
    Edit,
    Build,
    EditAndBuild,
    #[default]
    #[serde(other)]
    Deny,
}

impl Subtask {
    /// Earlier reviewed files use an explicit policy table as their annotation.
    /// Classify only its declared axes. Never look at the instruction or role.
    #[must_use]
    pub fn declared_needs(&self) -> Needs {
        self.needs.unwrap_or_else(|| {
            let policy = self.caveat_policy.to_caveats();
            match (
                policy.fs_write != Scope::none(),
                policy.exec != Scope::none(),
            ) {
                (true, true) => Needs::EditAndBuild,
                (true, false) => Needs::Edit,
                (false, true) => Needs::Build,
                (false, false) if policy.fs_read != Scope::none() => Needs::ReadOnly,
                _ => Needs::Deny,
            }
        })
    }

    /// A member may ask for a separately approved Build grant only for its
    /// own named check. The host keeps responsibility for the final check.
    pub(crate) fn requested_check(&self, ceiling: &Caveats) -> Option<String> {
        let check = self.verify.as_ref()?;
        (ceiling.permits_exec(check) && self.clamp().permits_exec(check)).then(|| check.clone())
    }

    /// The most a step may request. The policy and team still have to allow it.
    pub(super) fn clamp(&self) -> Caveats {
        let mut preset = CaveatPolicy::default().to_caveats();
        let kind = self.declared_needs();
        if kind != Needs::Deny {
            preset.fs_read = Scope::All;
        }
        if matches!(kind, Needs::Edit | Needs::EditAndBuild) {
            preset.fs_write = Scope::All;
        }
        // #2955. A file assignment leaves the named check with the host.
        // Apply that limit before computing the team and previewing the seats.
        if self.context.is_empty() && matches!(kind, Needs::Build | Needs::EditAndBuild) {
            if let Some(command) = self.verify.as_ref().filter(|s| !s.trim().is_empty()) {
                preset.exec = Scope::only([command.clone()]);
            }
        }
        self.caveat_policy.to_caveats().meet(&preset)
    }
}

fn union<T: Ord + Clone>(left: Scope<T>, right: Scope<T>) -> Scope<T> {
    match (left, right) {
        (Scope::Only(mut a), Scope::Only(b)) => {
            a.extend(b);
            Scope::Only(a)
        }
        _ => Scope::All,
    }
}

impl Plan {
    /// Smallest ceiling covering the policy-limited requests of dispatchable leaves.
    fn requested(&self) -> Caveats {
        let mut requests = CaveatPolicy::default().to_caveats();
        requests.max_calls = CountBound::AtMost(0);
        for leaf in self.leaves() {
            let scope = leaf.clamp();
            requests.fs_read = union(requests.fs_read, scope.fs_read);
            requests.fs_write = union(requests.fs_write, scope.fs_write);
            requests.exec = union(requests.exec, scope.exec);
            requests.net = union(requests.net, scope.net);
            if requests.max_calls.leq(&scope.max_calls) {
                requests.max_calls = scope.max_calls;
            }
        }
        requests
    }

    /// Steps whose named checks the plan would allow a coder to run.
    /// Approval and a build-capable role are still required.
    #[must_use]
    pub fn member_check_steps(&self) -> std::collections::BTreeSet<&str> {
        let Ok(team) = self.team_request() else {
            return Default::default();
        };
        self.leaves()
            .into_iter()
            .filter(|leaf| leaf.requested_check(&team).is_some())
            .map(|leaf| leaf.id.as_str())
            .collect()
    }

    /// Reject unused authority before the first dispatch. The operator can
    /// omit the team ceiling to have the harness derive it from the leaves.
    pub fn validate_team(&self) -> Result<(), String> {
        self.team_request().map(drop)
    }

    /// Bound the validated request to the actual parent of this dispatch.
    pub fn team_caveats(&self, session: &Caveats) -> Result<Caveats, String> {
        self.team_request().map(|request| session.meet(&request))
    }

    /// Plan data only. This is never a grant on its own.
    pub(crate) fn team_request(&self) -> Result<Caveats, String> {
        let requests = self.requested();
        let Some(explicit) = &self.team_ceiling else {
            return Ok(requests);
        };
        let team = explicit.to_caveats();
        let excess = [
            ("fs_read", !team.fs_read.leq(&requests.fs_read)),
            ("fs_write", !team.fs_write.leq(&requests.fs_write)),
            ("exec", !team.exec.leq(&requests.exec)),
            ("net", !team.net.leq(&requests.net)),
            ("max_calls", !team.max_calls.leq(&requests.max_calls)),
        ]
        .into_iter()
        .filter_map(|(name, extra)| extra.then_some(name))
        .collect::<Vec<_>>();
        if !excess.is_empty() {
            return Err(format!("team_ceiling exceeds the leaf requests on {}. Narrow those axes or omit team_ceiling to derive the limit.",excess.join(", ")));
        }
        Ok(team)
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:56 EST | Date: 2026-12-25
