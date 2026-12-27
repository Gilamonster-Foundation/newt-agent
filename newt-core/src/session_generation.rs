//! Carry the operator's session through async calls and blocking boundaries.
//! An absent session uses generation zero. The grant cannot select its clock.

use newt_policy::generation::SessionClock;

tokio::task_local! {
    static ACTIVE: Option<SessionClock>;
}

/// Capture the live counter when handing work to another thread.
#[must_use]
pub fn clock() -> Option<SessionClock> {
    ACTIVE.try_with(Clone::clone).ok().flatten()
}

/// The generation to present to a local tool gate.
#[must_use]
pub fn current() -> u64 {
    clock().as_ref().map_or(0, SessionClock::current)
}

pub fn scope_sync<R>(clock: Option<SessionClock>, run: impl FnOnce() -> R) -> R {
    ACTIVE.sync_scope(clock, run)
}

pub(crate) fn scope<F: std::future::Future>(
    clock: Option<SessionClock>,
    run: F,
) -> impl std::future::Future<Output = F::Output> {
    ACTIVE.scope(clock, run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use newt_policy::caveats::{Caveats, CaveatsExt, CountBound, Scope};
    use newt_policy::generation::SessionGeneration;

    #[tokio::test]
    async fn a_worker_observes_revocation_and_the_scope_does_not_leak() {
        let mut session = SessionGeneration::default();
        let initial = session.current();
        let key = Caveats::top().for_generation(initial);
        scope(Some(session.clock()), async {
            assert!(key.permits_generation(current()));
            let worker = clock();
            session.advance();
            assert!(!key.permits_generation(current()));
            let seen = tokio::task::spawn_blocking(move || scope_sync(worker, current))
                .await
                .unwrap();
            assert_eq!(seen, session.current());
        })
        .await;
        assert_eq!(current(), 0);
        assert!(!key.permits_generation(current()));
    }

    proptest::proptest! {
        #[test]
        fn narrowing_a_session_is_a_meet_on_every_axis(
            epoch in 1u64..u64::MAX,
            limit in 0u64..1000, allowed in proptest::bool::ANY,
            originally_limited in proptest::bool::ANY
        ){
            let scope = |item:&str| if allowed {Scope::only([item.to_owned()])}else{Scope::none()};
            let parent=Caveats {
                fs_read:scope("read"), fs_write:scope("write"),
                exec:scope("git"), net:scope("example.test"),
                max_calls:CountBound::AtMost(limit),
                valid_for_generation: if originally_limited {Scope::only([epoch-1])} else {Scope::All}
            };
            let bound = parent.for_generation(epoch);
            proptest::prop_assert!(bound.leq(&parent));
            proptest::prop_assert_eq!(parent.leq_at(&bound,epoch),!originally_limited);
            proptest::prop_assert!(!bound.leq_at(&bound,epoch-1));
            proptest::prop_assert_eq!(bound.max_calls,parent.max_calls);
            proptest::prop_assert_eq!(bound.permits_generation(epoch),!originally_limited);
            for g in [epoch-1,epoch,epoch+1] {
                let granted = allowed && g==epoch && !originally_limited;
                proptest::prop_assert_eq!(bound.permits_fs_read_at("read",g),granted);
                proptest::prop_assert_eq!(bound.permits_fs_write_at("write",g),granted);
                proptest::prop_assert_eq!(bound.permits_exec_at("git",g),granted);
                proptest::prop_assert_eq!(bound.permits_net_at("example.test",g),granted);
            }
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:35 EST | Date: 2026-12-25
