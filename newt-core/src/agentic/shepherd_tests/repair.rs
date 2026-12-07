//! A coder repairs its own failing check before it stops (#3409 slice 2a).
use super::*;

fn role(name: &str) -> StepRole {
    let text = BUNDLED_STEP_ROLES
        .iter()
        .find(|(bundled, _)| *bundled == name)
        .unwrap()
        .1;
    StepRole {
        name: name.to_string(),
        profile: RoleProfile::parse(text).unwrap(),
        id: RawContentId::from_content(text.as_bytes()),
    }
}

fn red_green(host: FakeHost, roster: &Arc<Roster>) -> (ShepherdRunner, Arc<FakeHost>, Plan) {
    let (runner, host) = runner(host, roster);
    let runner = runner.with_step_roles(std::collections::BTreeMap::from([
        ("step-1".to_string(), role("tdd-red")),
        ("step-2".to_string(), role("tdd-green")),
    ]));
    let steps = [
        StepSpec {
            description: "Write a failing test for the feature".into(),
            verify: Some("cargo test feature".into()),
            role: Some("tdd-red".into()),
        },
        StepSpec {
            description: "Make the test pass".into(),
            verify: Some("cargo test feature".into()),
            role: Some("tdd-green".into()),
        },
    ];
    (runner, host, plan_from_steps(None, &steps))
}

both!(a_red_coder_is_not_asked_to_repair_its_failing_check);
/// #3409 2a: a coder repairs its own failing check before it stops, but a
/// red step's coder is never told to, because its check is meant to fail.
async fn a_red_coder_is_not_asked_to_repair_its_failing_check() {
    let roster = roster();
    let mut host = FakeHost::new(&roster);
    host.step_coders = vec![
        Coder::WritesFile("tests/feature_test.rs"),
        Coder::WritesFile("src/feature.rs"),
    ];
    host.exits = vec![101, 0];
    let (runner, host, mut plan) = red_green(host, &roster);
    let specs: Vec<StepSpec> = ["Write a failing test for the feature", "Make the test pass"]
        .into_iter()
        .map(|description| StepSpec {
            description: description.into(),
            verify: Some("cargo test feature".into()),
            role: None,
        })
        .collect();
    let runner = runner.with_approved_checks(approved_checks(&specs));

    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;

    assert!(run.complete, "{run:?}");
    let state = host.state.lock().unwrap();
    let coders: Vec<(bool, &str)> = state
        .seats
        .iter()
        .zip(&state.repairs)
        .filter(|((role, _, _), _)| role == "coder")
        .map(|((_, _, brief), repairs)| (*repairs, brief.as_str()))
        .collect();
    // Codex review: the loop is handed the exact check; a red step runs no
    // self-verification at all, since every nudge says to make a check pass.
    let env: Vec<_> = state
        .seats
        .iter()
        .zip(&state.verify_env)
        .filter(|((role, _, _), _)| role == "coder")
        .map(|(_, env)| env.clone())
        .collect();
    let get = |env: &[(&str, Option<String>); 3], name: &str| {
        env.iter().find(|(n, _)| *n == name).unwrap().1.clone()
    };
    assert_eq!(get(&env[0], "NEWT_SELF_VERIFY").as_deref(), Some("0"));
    assert_eq!(get(&env[0], "NEWT_MEMBER_CHECK"), None);
    for green in &env[1..] {
        assert_eq!(get(green, "NEWT_VERIFY_OUTCOMES").as_deref(), Some("1"));
        assert_eq!(get(green, "NEWT_SELF_VERIFY").as_deref(), Some("1"));
        assert_eq!(
            get(green, "NEWT_MEMBER_CHECK").as_deref(),
            Some("cargo test feature")
        );
    }
    let (red, green) = coders.split_first().unwrap();
    assert!(!red.0, "red: no repair");
    assert!(!red.1.contains("yourself before you stop"));
    assert!(!green.is_empty());
    for (repairs, brief) in green {
        assert!(repairs, "green: repairs its own check");
        assert!(brief.starts_with("Your step's check: run `cargo test feature` yourself"));
    }
}
