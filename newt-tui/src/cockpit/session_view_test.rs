//! Replay the same session events without opening a terminal or a model.

use super::session::{Phase, Session, Signal};
use crate::chat::InputSurface;
use crate::rich_input::{Edit, MountedEditor, RichSurface};
use crate::session_view::{MemberInbox, MemberLine, SessionView};
use crate::session_worker::{RemoteSurface, SurfaceRequest};
use ratatui::{backend::TestBackend, Terminal};
use std::sync::{mpsc::sync_channel, Arc, Mutex};

/// #3809. A backend change and a conversation rename travel together.
/// Stream uses the active model token. Both rich layouts keep the draft.
#[test]
fn the_same_turn_projects_into_three_presentations() {
    let (sender, events) = sync_channel(1);
    let mut worker = RemoteSurface::new(sender);
    let mut rich = RichSurface::new(None).unwrap();
    let mut editor = MountedEditor::new(Edit::Emacs, None, vec![], "check again");
    let mut session = Session::new(false);
    session.transition(Phase::Ready);
    for (model, endpoint, used, name) in [
        ("first", "local", 100, "Task"),
        ("second", "remote", 200, "Renamed"),
    ] {
        let view = SessionView::new(model, endpoint, Some((used, Some(512))), name);
        worker.set_runtime_context(view.clone());
        let SurfaceRequest::SetRuntimeContext(next) = events.try_recv().unwrap() else {
            panic!("expected a runtime update");
        };
        assert_eq!(next, view);
        assert_eq!(
            crate::prompt::expand_prompt_tokens("$MODEL", "", &next.model, false),
            model
        );
        rich.set_runtime_context(next);
        assert_eq!(rich.chrome().gauge, Some((used, Some(512))));
        for sticky in [false, true] {
            session.signal(Signal::Configure {
                sticky,
                header: Default::default(),
                percent: 40,
                preview: 3,
                color: newt_core::ColorMode::Never,
            });
            let chrome = rich.chrome();
            let height = session.measure(96, 24, editor.wanted_rows(96, 24, &chrome));
            assert_eq!(session.pinned(), sticky);
            let mut term = Terminal::new(TestBackend::new(96, height)).unwrap();
            term.draw(|f| {
                let area = session.paint(f, chrome.model, false).unwrap();
                editor.draw_in(f, area, chrome, false);
            })
            .unwrap();
            let cells: String = term
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            for text in [name, model, endpoint, "check again"] {
                assert!(cells.contains(text), "missing {text} in {cells}");
            }
            assert_eq!(editor.draft(), "check again");
        }
        assert!(events.try_recv().is_err());
    }
}

/// #3809. A selected member can receive text without giving the surface a
/// launcher, the model client or an approval callback.
#[test]
fn the_selected_member_receives_only_its_own_lines() {
    use crate::flock_view::{Routed, Switch};
    #[derive(Debug, Default)]
    struct Inbox(Mutex<Vec<(u64, String)>>);
    impl MemberInbox for Inbox {
        fn deliver(&self, line: MemberLine<'_>) -> bool {
            self.0
                .lock()
                .unwrap()
                .push((line.member, line.text.to_owned()));
            true
        }
    }
    let mut switch = Switch::default();
    let (roster, flock, _) = crate::flock_view::tests::setup();
    let authority = crate::commands::flock::test_authority();
    flock.start(Some("writer"), &authority).unwrap();
    flock.start(Some("reviewer"), &authority).unwrap();
    let id = flock.id_of("reviewer").unwrap();
    switch.switch_in(&crate::session_view::SessionMembers::new(roster), id);
    let inbox = Arc::new(Inbox::default());
    let (sender, events) = sync_channel(1);
    RemoteSurface::new(sender).set_flock(inbox.clone());
    let SurfaceRequest::SetFlock(mailbox) = events.try_recv().unwrap() else {
        panic!("expected the member inbox");
    };
    assert_eq!(switch.route(Some(mailbox.as_ref()), "/help"), Routed::Main);
    assert_eq!(switch.route(Some(mailbox.as_ref()), "!date"), Routed::Main);
    assert_eq!(
        switch.route(Some(mailbox.as_ref()), "check it"),
        Routed::Sent
    );
    assert_eq!(*inbox.0.lock().unwrap(), [(id, "check it".to_owned())]);
}

/// #3809. Refreshing a status view must leave each model identity and
/// the host's lifecycle events intact. Stop targets the selected row.
#[test]
fn member_updates_keep_their_identity_and_their_event_owner() {
    use crate::session_view::SessionMembers;
    use newt_core::agentic::roster::{MemberState, Roster, RosterEvent};
    let roster = Roster::monotonic();
    let (sender, events) = sync_channel(1);
    RemoteSurface::new(sender).set_agents(SessionMembers::new(roster.clone()));
    let SurfaceRequest::SetAgents(members) = events.try_recv().unwrap() else {
        panic!("expected the session member view");
    };
    members.ask_if_live();
    assert!(!roster.take_ask());
    let writer = roster.start("writer", Some("first"), "edit");
    let reviewer = roster.start("reviewer", Some("second"), "review");
    let original = members.active();
    assert_eq!(original.members.len(), 2);
    writer.set_model("replacement");
    assert_eq!(
        members.row(writer.id()).unwrap().model.as_deref(),
        Some("replacement")
    );
    assert_eq!(
        members.row(reviewer.id()).unwrap().model.as_deref(),
        Some("second")
    );
    assert_eq!(
        original
            .members
            .iter()
            .find(|r| r.id == writer.id())
            .unwrap()
            .model
            .as_deref(),
        Some("first")
    );
    members.ask_if_live();
    assert!(roster.take_ask());
    members.stop(reviewer.id());
    assert!(!writer.stop_requested());
    assert!(reviewer.stop_requested());
    reviewer.finish(MemberState::Done, "done");
    assert_eq!(members.active().members.len(), 1);
    assert!(matches!(
        roster.drain_events().as_slice(),
        [
            RosterEvent::Started(_),
            RosterEvent::Started(_),
            RosterEvent::Ended(_, _)
        ]
    ));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:26 EST | Date: 2026-12-25
