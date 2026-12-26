//! A step names an operator role and its coder runs as that role (#3409 slice 1b).
use super::*;

const AUDITOR: &str = "+++\ndescription = \"Reads and reports; changes nothing outside docs.\"\n\
tools = [\"read_file\", \"grep\", \"write_file\"]\n[caveats]\nfs_read = \"all\"\nfs_write = \"all\"\n\
exec = \"none\"\nnet = \"none\"\n+++\nYou are the auditor.\n";

fn named(description: &str, role: Option<&str>) -> StepSpec {
    StepSpec {
        description: description.to_string(),
        verify: Some("cargo check".to_string()),
        role: role.map(str::to_string),
    }
}

both!(a_step_that_names_a_role_runs_its_coder_as_that_role);
/// #3409 slice 1b: a step that names a role runs its coder as that role:
/// its prompt, its narrower caveats, and the trial records which role and
/// which text of it. The step that names none runs as the default coder.
async fn a_step_that_names_a_role_runs_its_coder_as_that_role() {
    let roster = roster();
    let (runner, host) = runner(FakeHost::new(&roster), &roster);
    let profile = RoleProfile::parse(AUDITOR).unwrap();
    let id = RawContentId::from_content(AUDITOR.as_bytes());
    let runner = runner.with_step_roles(std::collections::BTreeMap::from([(
        "step-1".to_string(),
        StepRole {
            name: "auditor".to_string(),
            profile,
            id,
        },
    )]));
    let steps = [
        named("Audit the docs", Some("auditor")),
        named("Write the fix", None),
    ];
    let mut plan = plan_from_steps(None, &steps);

    let run = run_plan(&mut plan, &Caveats::top(), &runner).await;

    assert!(run.complete, "{run:?}");
    let state = host.state.lock().unwrap();
    let coders: Vec<usize> = (0..state.seats.len())
        .filter(|&i| state.seats[i].0 == "coder")
        .collect();
    assert_eq!(coders.len(), 2);
    assert_eq!(state.prompts[coders[0]], "You are the auditor.");
    assert_ne!(state.prompts[coders[1]], "You are the auditor.");
    assert!(
        !state.seats[coders[0]].1.permits_exec("cargo check"),
        "the role's exec = none narrows the seat"
    );
    assert!(state.seats[coders[1]].1.permits_exec("cargo check"));
    for i in coders {
        assert!(
            !state.seats[i].1.permits_exec("cargo"),
            "the approved check never grants arbitrary cargo commands"
        );
    }
    drop(state);
    let trials = runner.trials().0;
    let roles: Vec<Option<TrialRole>> =
        trials.iter().map(|t| t.node.payload.role.clone()).collect();
    assert_eq!(
        roles,
        [
            Some(TrialRole {
                name: "auditor".to_string(),
                profile: id
            }),
            None
        ]
    );
}

/// #3409 slice 1b: a role is read once, when the run starts, from the
/// operator's directory. It takes the coder seat's backend and model. A role
/// that is missing or does not parse names its step, and nothing starts.
#[test]
fn roles_resolve_from_the_operator_directory_or_name_what_is_wrong() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("auditor.md"), AUDITOR).unwrap();
    std::fs::write(dir.path().join("broken.md"), "+++\nnot toml at all\n").unwrap();
    let mut coder = Roles::bundled().coder;
    coder.backend = Some("hosted".to_string());
    coder.model = Some("big".to_string());

    let roles = resolve_step_roles(
        &[
            named("Write the fix", None),
            named("Audit the docs", Some("auditor")),
        ],
        Some(dir.path()),
        &coder,
    )
    .unwrap();
    let auditor = &roles["step-2"];
    assert_eq!(roles.len(), 1);
    assert_eq!(auditor.name, "auditor");
    assert_eq!(auditor.id, RawContentId::from_content(AUDITOR.as_bytes()));
    assert_eq!(auditor.profile.backend.as_deref(), Some("hosted"));
    assert_eq!(auditor.profile.model.as_deref(), Some("big"));

    let error = resolve_step_roles(
        &[
            named("Audit the docs", Some("ghost")),
            named("Write the fix", Some("broken")),
        ],
        Some(dir.path()),
        &coder,
    )
    .unwrap_err();
    assert!(error.contains("Audit the docs: role `ghost`"), "{error}");
    assert!(error.contains("Write the fix: role `broken`"), "{error}");
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:26 EST | Date: 2026-12-25
