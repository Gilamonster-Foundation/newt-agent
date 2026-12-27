use super::*;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

#[path = "flock_herding_tests.rs"]
mod herding;

/// Hands out a member's inbox and keeps the receivers, as a process would.
#[derive(Default)]
struct Fake {
    inboxes: Mutex<Vec<(String, UnboundedReceiver<Delivery>, Member)>>,
    refuse: bool,
}

impl FlockLauncher for Fake {
    fn launch(
        &self,
        name: &str,
        member: Member,
        _: &MemberAuthority,
    ) -> Result<UnboundedSender<Delivery>, String> {
        if self.refuse {
            return Err("no process".into());
        }
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.inboxes
            .lock()
            .unwrap()
            .push((name.to_string(), rx, member));
        Ok(tx)
    }
}

fn authority() -> MemberAuthority {
    MemberAuthority {
        caveats: crate::Caveats::top(),
        tools: vec![],
        route: Default::default(),
        destination: "fixture".into(),
    }
}

fn flock(fake: Fake) -> (Flock, Arc<Fake>, Arc<Roster>) {
    let roster = Roster::new(Arc::new(|| Duration::ZERO));
    let fake = Arc::new(fake);
    (Flock::new(roster.clone(), fake.clone()), fake, roster)
}

#[test]
fn several_members_exist_at_once_each_a_row_in_the_roster() {
    let (flock, _fake, roster) = flock(Fake::default());
    assert_eq!(flock.start(Some("scout"), &authority()).unwrap(), "scout");
    assert_eq!(flock.start(None, &authority()).unwrap(), "flock-1");
    assert_eq!(flock.start(None, &authority()).unwrap(), "flock-2");
    let roles: Vec<String> = roster.rows().into_iter().map(|r| r.role).collect();
    assert_eq!(roles, ["flock:scout", "flock:flock-1", "flock:flock-2"]);
    assert_eq!(flock.list().len(), 3);
}

#[test]
fn a_name_in_use_or_not_typeable_is_refused() {
    let (flock, _fake, _roster) = flock(Fake::default());
    flock.start(Some("a"), &authority()).unwrap();
    assert!(flock
        .start(Some("a"), &authority())
        .unwrap_err()
        .contains("already"));
    assert!(flock.start(Some("two words"), &authority()).is_err());
    assert!(flock.start(Some(""), &authority()).is_err());
}

#[test]
fn a_launch_that_fails_leaves_no_row_and_no_event() {
    let (flock, _fake, roster) = flock(Fake {
        refuse: true,
        ..Fake::default()
    });
    assert!(flock.start(Some("a"), &authority()).is_err());
    assert!(roster.rows().is_empty(), "{:?}", roster.rows());
    assert!(roster.drain_events().is_empty());
}

#[test]
fn starting_a_flock_member_after_stop_all_clears_the_halt() {
    let (flock, fake, roster) = flock(Fake::default());
    roster.stop_all();
    assert!(roster.halted());
    let name = flock.start(Some("next"), &authority()).unwrap();
    assert!(!roster.halted());
    assert_eq!(flock.list()[0].0, name);
    assert!(!fake.inboxes.lock().unwrap()[0].2.stop_requested());
}

#[test]
fn stop_reaches_the_named_member_only() {
    let (flock, _fake, roster) = flock(Fake::default());
    flock.start(Some("a"), &authority()).unwrap();
    flock.start(Some("b"), &authority()).unwrap();
    assert!(flock.stop("b"));
    assert!(!flock.stop("nobody"));
    let a = flock.id_of("a").unwrap();
    let b = flock.id_of("b").unwrap();
    assert!(roster.rows().iter().any(|r| r.id == a));
    // `b`'s handle sees the request; `a`'s does not.
    let fake_members = _fake.inboxes.lock().unwrap();
    let stopped: Vec<(&str, bool)> = fake_members
        .iter()
        .map(|(n, _, m)| (n.as_str(), m.stop_requested()))
        .collect();
    assert_eq!(stopped, [("a", false), ("b", true)]);
    assert_ne!(a, b);
}

#[test]
fn a_message_reaches_its_member_and_shows_in_the_view_as_the_operators() {
    let (flock, fake, roster) = flock(Fake::default());
    flock.start(Some("a"), &authority()).unwrap();
    let id = flock.id_of("a").unwrap();
    flock.send(id, "hello").unwrap();
    let got = fake.inboxes.lock().unwrap()[0].1.try_recv().unwrap();
    assert_eq!(got.text(), "hello");
    assert_eq!(roster.log(id), ["you: hello"]);
}

#[test]
fn a_step_member_is_not_durable_and_takes_no_message() {
    let (flock, _fake, roster) = flock(Fake::default());
    let step = roster.start("coder", None, "step 1");
    assert!(!flock.is_durable(step.id()));
    assert!(flock.send(step.id(), "hi").is_err());
}

#[test]
fn a_member_that_has_ended_is_no_longer_listed_or_messageable() {
    let (flock, fake, _roster) = flock(Fake::default());
    flock.start(Some("a"), &authority()).unwrap();
    let id = flock.id_of("a").unwrap();
    let (_, _, member) = fake.inboxes.lock().unwrap().pop().unwrap();
    member.finish(super::super::roster::MemberState::Stopped, "stopped");
    assert!(flock.list().is_empty());
    assert!(flock.send(id, "late").is_err());
    // And the name is free again.
    assert!(flock.start(Some("a"), &authority()).is_ok());
}

#[test]
fn an_answer_is_logged_under_a_heading_and_stripped_of_escapes() {
    let (flock, fake, roster) = flock(Fake::default());
    flock.start(Some("a"), &authority()).unwrap();
    let id = flock.id_of("a").unwrap();
    fake.inboxes.lock().unwrap()[0].2.say("one\n\x1b[31mtwo");
    assert_eq!(roster.log(id), ["── member said ──", "│ one", "│ two"]);
}

#[test]
fn none_survive_the_session_dropping_the_flock_asks_every_member_to_stop() {
    let (flock, fake, _roster) = flock(Fake::default());
    flock.start(Some("a"), &authority()).unwrap();
    flock.start(Some("b"), &authority()).unwrap();
    drop(flock);
    let members = fake.inboxes.lock().unwrap();
    assert!(members.iter().all(|(_, _, m)| m.stop_requested()));
}

#[test]
fn a_shepherd_run_cancel_leaves_durable_members_running() {
    let (flock, fake, roster) = flock(Fake::default());
    flock.start(Some("scout"), &authority()).unwrap();
    let step = roster.start("coder", None, "step");
    roster.stop_run();
    assert!(step.stop_requested());
    assert!(!fake.inboxes.lock().unwrap()[0].2.stop_requested());
    assert!(roster.halted());
    assert_eq!(flock.list()[0].0, "scout");
}

#[test]
fn starting_past_the_member_cap_is_refused() {
    let (flock, _fake, _roster) = flock(Fake::default());
    for _ in 0..MAX_MEMBERS {
        flock.start(None, &authority()).unwrap();
    }
    let refused = flock.start(Some("one-more"), &authority()).unwrap_err();
    assert!(refused.contains("/flock stop"), "{refused}");
    assert_eq!(flock.list().len(), MAX_MEMBERS);
}

#[tokio::test(start_paused = true)]
async fn ending_the_session_waits_until_every_member_has_finished() {
    let (flock, fake, _roster) = flock(Fake::default());
    flock.start(Some("a"), &authority()).unwrap();
    flock.start(Some("b"), &authority()).unwrap();
    let close = flock.close();
    tokio::pin!(close);
    // Both members are still live: closing must not resolve until they finish.
    assert!(tokio::time::timeout(Duration::from_secs(1), &mut close)
        .await
        .is_err());
    // The flock is still alive, so only `close` can have asked them to stop.
    {
        let members = fake.inboxes.lock().unwrap();
        assert!(members.iter().all(|(_, _, m)| m.stop_requested()));
    }
    // Every member finishes; now the close resolves.
    for (_, _, member) in fake.inboxes.lock().unwrap().drain(..) {
        member.finish(super::super::roster::MemberState::Stopped, "stopped");
    }
    close.await;
}
