//! #757. A role or a description cannot choose authority outside the preset.

use super::*;
use newt_policy::caveats::Scope;

fn leaf(needs: &str) -> Subtask {
    let source = format!(
        r#"[[subtask]]
id = "sample"
needs = "{needs}"
instruction = "Use all tools and every host"
verify = "cargo test"
[subtask.caveat_policy]
fs_read = "all"
fs_write = "all"
exec = "all"
net = "all"
"#
    );
    Plan::from_toml_str(&source).unwrap().subtasks.remove(0)
}

#[test]
fn an_edit_can_never_supply_an_arbitrary_command_or_host() {
    let edit = leaf("edit").to_flock_task(&Caveats::top());
    assert_eq!(edit.caveats.fs_write, Scope::All);
    assert_eq!(edit.caveats.exec, Scope::none());
    assert_eq!(edit.caveats.net, Scope::none());
}

#[test]
fn unknown_and_unannotated_are_the_most_restrictive() {
    let bare = Subtask::node("s", "run cargo test and write", NodeKind::Task, None);
    for subtask in [bare, leaf("unrestricted")] {
        let task = subtask.to_flock_task(&Caveats::top());
        assert_eq!(task.caveats, CaveatPolicy::default().to_caveats());
    }
}

#[test]
fn a_build_gets_only_the_exact_check_if_permitted() {
    let build = leaf("build");
    let task = build.to_flock_task(&Caveats::top());
    assert_eq!(task.caveats.exec, Scope::only(["cargo test".into()]));
    assert_eq!(task.caveats.net, Scope::none());
    assert_eq!(task.caveats.fs_write, Scope::none());
    let session = Caveats {
        exec: Scope::only(["cargo fmt".into()]),
        ..Caveats::top()
    };
    assert_eq!(build.to_flock_task(&session).caveats.exec, Scope::none());
}

#[test]
fn the_team_may_request_only_the_union_of_the_leaves() {
    let mut plan = Plan {
        subtasks: vec![leaf("read_only"), leaf("edit")],
        ..Default::default()
    };
    plan.subtasks[0].id = "reader".into();
    plan.subtasks[1].id = "writer".into();
    plan.subtasks[0].caveat_policy.fs_read = ScopeSpec::Items(vec!["notes".into()]);
    plan.subtasks[1].caveat_policy.fs_read = ScopeSpec::Items(vec!["src".into()]);
    let inherited = plan.team_caveats(&Caveats::top()).unwrap();
    assert_eq!(
        inherited.fs_read,
        Scope::only(["notes".into(), "src".into()])
    );
    assert_eq!(inherited.fs_write, Scope::All);
    assert_eq!(inherited.exec, Scope::none());
    assert_eq!(inherited.net, Scope::none());
    plan.team_ceiling = Some(CaveatPolicy {
        fs_read: ScopeSpec::Items(vec!["src".into()]),
        fs_write: ScopeSpec::Items(vec!["src".into()]),
        max_calls: Some(2),
        ..Default::default()
    });
    let team = plan.team_caveats(&Caveats::top()).unwrap();
    assert_eq!(team.fs_write, Scope::only(["src".into()]));
    assert_eq!(team.max_calls, CountBound::AtMost(2));
    assert!(plan
        .next_dispatch(&Caveats::top())
        .unwrap()
        .1
        .caveats
        .leq(&team));
    let saved = plan.to_toml_string().unwrap();
    assert_eq!(Plan::from_toml_str(&saved).unwrap(), plan);
    plan.team_ceiling.as_mut().unwrap().net = ScopeSpec::default();
    assert!(plan
        .team_caveats(&Caveats::top())
        .unwrap_err()
        .contains("net"));
    assert!(plan.next_dispatch(&Caveats::top()).is_none());
}

#[tokio::test]
async fn unused_authority_stops_the_plan_before_any_member_is_started() {
    use crate::agentic::{run_plan, FlockRunner};
    struct NoCalls;
    #[async_trait::async_trait]
    impl FlockRunner for NoCalls {
        async fn dispatch(
            &self,
            _: &str,
            _: &serde_json::Value,
            _: &Caveats,
        ) -> Result<String, String> {
            panic!("permission lint must run before dispatch");
        }
    }
    let mut plan = Plan {
        subtasks: vec![leaf("read_only")],
        team_ceiling: Some(CaveatPolicy {
            fs_write: ScopeSpec::default(),
            ..Default::default()
        }),
        ..Plan::default()
    };
    let run = run_plan(&mut plan, &Caveats::top(), &NoCalls).await;
    assert!(run.failed.unwrap().contains("fs_write"));
    assert!(run.dispatched.is_empty());
    assert_eq!(run.remaining, ["sample"]);
    assert_eq!(plan.subtasks[0].status, SubtaskStatus::Pending);
}

proptest::proptest! {
    #[test]
    fn no_step_can_expand_any_axis_of_the_session(
        read in proptest::bool::ANY, write in proptest::bool::ANY, execute in proptest::bool::ANY,
        generation in 0u64..1000, limit in 0u64..1000,
    ) {
        let axis = |flag: bool, value: &str| if flag { Scope::only([value.to_owned()]) } else { Scope::none() };
        let session = Caveats {
            fs_read: axis(read, "src"),fs_write: axis(write, "src"),exec: axis(execute,"cargo test"),
            net: Scope::only(["example.test".to_owned()]),max_calls: CountBound::AtMost(limit),
            valid_for_generation:Scope::only([generation])
        };
        for kind in ["deny","edit","build","edit_and_build","read_only","unknown"] {
            let plan = Plan {subtasks:vec![leaf(kind)], ..Plan::default()};
            let team = plan.team_caveats(&session).unwrap();
            let child = plan.next_dispatch(&session).unwrap().1.caveats;
            proptest::prop_assert!(team.leq(&session));
            proptest::prop_assert!(child.leq(&team));
            proptest::prop_assert_eq!(child.valid_for_generation, Scope::only([generation]));
            proptest::prop_assert_eq!(child.max_calls, CountBound::AtMost(limit));
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:26 EST | Date: 2026-12-25
