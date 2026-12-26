//! #749. Share the current run's inference budget across seats and retries.
//! A child is handed only a reservation. Missing evidence spends that
//! reservation in full, even if the child disappeared or was cancelled.

use super::{MemberEnd, Seat, ShepherdRunner, Step};
use crate::agentic::roster::Member;
use crate::{Caveats, CountBound, TurnEndReason};
use newt_policy::CountBoundExt as _;
use std::collections::BTreeMap;
use std::sync::PoisonError;

#[derive(Default)]
pub(super) struct Spent {
    team: u64,
    steps: BTreeMap<String, PerStep>,
}

#[derive(Default)]
struct PerStep {
    all: u64,
    seats: BTreeMap<String, u64>,
}

fn remaining(limit: CountBound, used: u64) -> CountBound {
    match limit {
        CountBound::AtMost(n) => CountBound::AtMost(n.saturating_sub(used)),
        CountBound::Unlimited => CountBound::Unlimited,
    }
}

impl Spent {
    /// Reserve before spawning. The accounting lock never crosses an await.
    fn reserve(&mut self, step: &Step<'_>, seat: Seat<'_>) -> CountBound {
        let used = self.steps.entry(step.id.into()).or_default();
        let role = used.seats.entry(seat.role.into()).or_default();
        let available = remaining(step.team_calls, self.team)
            .meet(&remaining(step.step_calls, used.all))
            .meet(&remaining(seat.caveats.max_calls, *role));
        if let CountBound::AtMost(n) = available {
            // A headless RunAllowance counts u32 attempts.
            let reserved = n.min(u64::from(u32::MAX));
            self.team = self.team.saturating_add(reserved);
            used.all = used.all.saturating_add(reserved);
            *role = role.saturating_add(reserved);
            CountBound::AtMost(reserved)
        } else {
            CountBound::Unlimited
        }
    }

    fn refund(&mut self, step: &Step<'_>, seat: Seat<'_>, unused: u64) {
        let used = self.steps.get_mut(step.id).expect("reserved step");
        let role = used.seats.get_mut(seat.role).expect("reserved seat");
        self.team -= unused;
        used.all -= unused;
        *role -= unused;
    }
}

fn refused(reason: &str, observed: MemberEnd) -> MemberEnd {
    MemberEnd {
        end: Some(TurnEndReason::RunAllowance),
        error: Some(reason.into()),
        ..observed
    }
}

impl ShepherdRunner {
    pub(super) async fn metered_member(
        &self,
        step: &Step<'_>,
        seat: Seat<'_>,
        member: &mut Member,
    ) -> MemberEnd {
        let max_calls = self
            .spent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reserve(step, seat);
        if !max_calls.permits_one_more(0) {
            return refused(
                "max_calls exhausted before this seat could start",
                MemberEnd::default(),
            );
        }
        let CountBound::AtMost(allowed) = max_calls else {
            return self.host.run(seat, member).await;
        };
        let grant = Caveats {
            max_calls,
            ..seat.caveats.clone()
        };
        let end = self
            .host
            .run(
                Seat {
                    caveats: &grant,
                    ..seat
                },
                member,
            )
            .await;
        let Some(used) = end
            .model_calls
            .map(u64::from)
            .filter(|used| *used <= allowed)
        else {
            // Charge the reservation. Retain any tool and write counts the
            // host observed, even when it cannot establish usage.
            return refused(
                "max_calls could not be reconciled with the member's attempt journal",
                end,
            );
        };
        self.spent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .refund(step, seat, allowed - used);
        end
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 19:04 EST | Date: 2026-12-25
