//! #3384: a shepherd member is shown its role's tools, and nothing else.

use super::*;

mod brief;
mod scoped_writes;
use crate::agentic::shepherd::{seat_caveats, Roles};
use crate::agentic::tools::exposure::WRITE_TOOL_NAMES;
use crate::agentic::tools::ExposureSettings;
use crate::agentic::{estimate_value_tokens, tool_allowed, NoMcp};
use crate::role_profile::RoleProfile;
use newt_policy::caveats::{Caveats, Scope};

/// The richest catalog a session can be handed: every optional tool on.
fn derive_with(exposure: &ExposureSettings) -> (Value, HiddenTools) {
    let git = Scope::All;
    derive_for(
        Advertise {
            save_note: true,
            recall: true,
            memory_fetch: true,
            git_read_scope: Some(&git),
            scratchpad: true,
            code_search: true,
            experiential: true,
            scheduled: true,
            devops: true,
            herdr: true,
            herding: true,
            operating_mode: true,
            plan_mode: true,
            plan_mode_active: false,
        },
        exposure,
    )
}

fn derive_for(advertise: Advertise<'_>, exposure: &ExposureSettings) -> (Value, HiddenTools) {
    derive_tool_set(&ToolSetInputs {
        mcp: &NoMcp,
        advertise,
        command_budget: Default::default(),
        shell_dialect: "",
        persona_tools: None,
        smart_harness: None,
        disposition: PromptDisposition::Act,
        exposure,
        exposure_budget_tokens: None,
        estimation: Default::default(),
        openai_compatible: false,
    })
}

fn names(tools: &Value) -> Vec<String> {
    tools
        .as_array()
        .expect("a catalog is an array")
        .iter()
        .filter_map(|def| def["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

fn everything() -> Vec<String> {
    names(&derive_with(&ExposureSettings::default()).0)
}

/// A member's exposure: the session's, narrowed by the role, as the member
/// process does it.
fn member(profile: &RoleProfile, review: bool) -> (ExposureSettings, Caveats) {
    let caveats = seat_caveats(&Caveats::top(), profile, review);
    let exposure = ExposureSettings::default().for_member(profile.tools.as_deref(), &caveats);
    (exposure, caveats)
}

fn seats() -> [(&'static str, RoleProfile, bool); 2] {
    let roles = Roles::bundled();
    [
        ("coder", roles.coder, false),
        ("reviewer", roles.reviewer, true),
    ]
}

/// The reviewer cannot write, yet was shown the editing tools.
#[test]
fn a_reviewer_is_not_shown_the_tools_that_write() {
    let roles = Roles::bundled();
    let (exposure, _) = member(&roles.reviewer, true);
    let shown = names(&derive_with(&exposure).0);
    for tool in WRITE_TOOL_NAMES.iter().chain(&["run_command", "web_fetch"]) {
        assert!(!shown.iter().any(|n| n == tool), "reviewer sees {tool}");
    }
    assert!(shown.iter().any(|n| n == "read_file"), "{shown:?}");
}

/// #3746. The lead gets a host tool. Coder and reviewer members never get
/// its schema, including when discovery would otherwise reveal more tools.
#[test]
fn herding_is_absent_from_member_context_and_requires_the_lead_host() {
    let controller = Advertise {
        herding: true,
        ..Advertise::default()
    };
    assert!(
        names(&derive_for(controller, &ExposureSettings::default()).0)
            .iter()
            .any(|t| t == "herding")
    );
    for (_, profile, review) in seats() {
        let (exposure, _) = member(&profile, review);
        for contacts in [controller, Advertise::default()] {
            let (shown, hidden) = derive_for(contacts, &exposure);
            assert!(!names(&shown).iter().any(|t| t == "herding"));
            assert!(!hidden.is_hidden("herding"));
            assert!(hidden.is_operator_hidden("herding"));
        }
    }
}

/// Surface matches authority and the role's list: over the whole catalog, a
/// tool is shown exactly when the role lists it and its caveats do not deny it.
#[test]
fn nothing_a_role_denies_or_does_not_list_is_in_its_catalog() {
    let all = everything();
    for (seat, profile, review) in seats() {
        let listed = profile
            .tools
            .as_deref()
            .expect("a bundled role lists its tools");
        let (exposure, caveats) = member(&profile, review);
        let shown = names(&derive_with(&exposure).0);
        let writes_denied = caveats.fs_write == Scope::none();
        for name in &all {
            let denied = writes_denied && WRITE_TOOL_NAMES.contains(&name.as_str());
            assert_eq!(
                shown.contains(name),
                listed.contains(name) && !denied,
                "{seat}: `{name}`"
            );
        }
        if writes_denied {
            // Nothing that writes the workspace: the Plan predicate, which
            // admits reads and harness-owned session memory.
            for name in &shown {
                assert!(
                    tool_allowed(PromptDisposition::Plan, name),
                    "{seat}: {name}"
                );
            }
        }
        if caveats.net == Scope::none() {
            assert!(!shown.iter().any(|n| n == "web_fetch"), "{seat}");
        }
    }
}

/// Selection only narrows: a name the session lacks does not appear, and a
/// tool the operator's own allow-list excludes does not come back.
#[test]
fn a_role_list_only_narrows_the_session() {
    let role: Vec<String> = ["read_file", "grep", "edit_file", "no_such_tool"]
        .map(String::from)
        .to_vec();
    let alone = ExposureSettings::default().for_member(Some(&role), &Caveats::top());
    let mut got = names(&derive_with(&alone).0);
    got.sort();
    assert_eq!(got, ["edit_file", "grep", "read_file"]);

    let operator = ExposureSettings {
        allow_list: Some(vec!["read_file".into(), "run_command".into()]),
        ..ExposureSettings::default()
    };
    let both = operator.for_member(Some(&role), &Caveats::top());
    assert_eq!(names(&derive_with(&both).0), ["read_file"]);
    assert!(names(&derive_with(&alone).0)
        .iter()
        .all(|n| n != "no_such_tool"));
}

/// A role file with no list leaves the catalog byte-identical.
#[test]
fn a_role_without_a_list_changes_nothing() {
    let plain = RoleProfile::parse("+++\nrole = \"x\"\n+++\n\n# X\n").unwrap();
    assert!(plain.tools.is_none());
    let exposure = ExposureSettings::default().for_member(plain.tools.as_deref(), &Caveats::top());
    assert_eq!(
        serde_json::to_string(&derive_with(&exposure).0).unwrap(),
        serde_json::to_string(&derive_with(&ExposureSettings::default()).0).unwrap()
    );
}

/// A renamed tool cannot silently fall out of a role.
#[test]
fn every_tool_a_bundled_role_lists_exists() {
    let all = everything();
    for (seat, profile, _) in seats() {
        for name in profile
            .tools
            .as_deref()
            .expect("a bundled role lists its tools")
        {
            assert!(
                all.contains(name),
                "{seat} lists `{name}`, which is not a tool"
            );
        }
    }
}

/// Discovery inside a member searches only the member's set, so a model cannot
/// search its way back to what was hidden.
#[test]
fn tool_search_in_a_member_names_only_its_tools() {
    let all = everything();
    for (seat, profile, review) in seats() {
        let (exposure, _) = member(&profile, review);
        let (shown, hidden) = derive_with(&exposure);
        let shown = names(&shown);
        let catalog = derive_with(&ExposureSettings::default()).0;
        for name in &all {
            let found = crate::agentic::tool_search::execute_tool_search_for_disposition(
                name,
                &catalog,
                PromptDisposition::Act,
                Some(&hidden),
            );
            let listed = found.lines().any(|l| l.starts_with(&format!("- {name} ")));
            // Search never lists itself.
            let expected = shown.contains(name) && name != "tool_search";
            assert_eq!(listed, expected, "{seat}: search for `{name}`: {found}");
        }
    }
}

/// The cost of each shard beside the session default, in the bytes and
/// estimated tokens the exposure controller counts.
#[test]
fn print_member_catalog_sizes() {
    let est = crate::tokens::TokenEstimation::default();
    // The tools a typical session offers, as the planner's size line counts.
    let line = |label: &str, exposure: &ExposureSettings| {
        let tools = derive_for(
            Advertise {
                save_note: true,
                recall: true,
                memory_fetch: true,
                scheduled: true,
                plan_mode: true,
                ..Advertise::default()
            },
            exposure,
        )
        .0;
        println!(
            "{label} tool schema: {} tools, {} bytes, {} estimated tokens",
            names(&tools).len(),
            serde_json::to_string(&tools).unwrap().len(),
            estimate_value_tokens(&tools, est)
        );
    };
    line("default", &ExposureSettings::default());
    for (seat, profile, review) in seats() {
        line(seat, &member(&profile, review).0);
    }
}

/// #3570: no pane tool is offered unless the host supplied the Herdr driver.
#[test]
fn herdr_panes_is_offered_only_when_the_host_has_it() {
    let off = Advertise::default();
    let on = Advertise {
        herdr: true,
        ..Default::default()
    };
    let exposure = ExposureSettings::default();
    let has = |a| names(&derive_for(a, &exposure).0).contains(&"herdr_panes".to_owned());
    assert!(!has(off), "offered outside Herdr or with shepherding off");
    assert!(has(on));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:57 EST | Date: 2026-12-27
