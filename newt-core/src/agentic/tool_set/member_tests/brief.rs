//! A role names the most a member can hold. Every brief can shrink that set.
use super::*;

/// #2955. A stale role can list tools it no longer has authority to use.
/// Discovery, promotion and a direct retry must agree with the next request.
#[test]
fn brief_omits_tools_after_their_last_grant_is_removed() {
    let role = [
        "read_file",
        "list_dir",
        "grep",
        "write_file",
        "edit_file",
        "run_command",
        "web_fetch",
        "lifecycle",
        "tool_search",
    ]
    .map(String::from);
    let none = Caveats {
        fs_read: Scope::none(),
        fs_write: Scope::none(),
        exec: Scope::none(),
        net: Scope::none(),
        ..Caveats::top()
    };
    let exposure = ExposureSettings::default().for_member(Some(&role), &none);
    let (tools, policy) = derive_with(&exposure);
    assert_eq!(names(&tools), ["tool_search"]);
    for name in &role[..role.len() - 1] {
        assert!(policy.is_operator_hidden(name), "{name}");
        assert!(!exposure.operator_visible(name), "{name}");
    }
}

/// #2955. A custom role cannot turn the coder or reviewer into a network client.
#[test]
fn brief_seat_ceilings_outlive_the_role_frontmatter() {
    let profile = RoleProfile::parse("Operator's custom role.").unwrap();
    for reviewer in [false, true] {
        let grant = seat_caveats(&Caveats::top(), &profile, reviewer);
        assert_eq!(grant.net, Scope::none());
        if reviewer {
            assert_eq!(grant.fs_write, Scope::none());
        }
    }
}

/// #2955. Revoking a capability while a job runs also removes a promotion
/// queued in the previous round. A subsequent turn uses a new job.
#[test]
fn brief_closes_queued_calls_and_ends_even_while_clones_exist() {
    let role = ["read_file", "tool_search", "write_file"].map(String::from);
    let grant = Caveats::top();
    let mut member = ExposureSettings::default()
        .for_member(Some(&role), &grant)
        .with_member_discovery();
    let job = member.start_brief(&grant, None).unwrap();
    let (mut wire, hidden) = derive_with(&member);
    let original = job.0.receipt().unwrap();
    assert_eq!(original.tools.len(), 3);
    assert_eq!(names(&wire), ["tool_search"]);
    assert!(hidden.is_hidden("write_file"));
    let _ = hidden.promote("write_file");
    let _ = hidden.promote("read_file");
    job.0.retain(&role[..1]);
    job.0.retain(&role);
    hidden.append_promoted(&mut wire);
    assert_eq!(names(&wire), ["read_file"]);
    let message = hidden.promote("write_file").message("write_file").unwrap();
    assert!(message.contains("not available"), "{message}");
    assert!(!hidden.is_operator_hidden("read_file"));
    let narrower = job.0.receipt().unwrap();
    assert_eq!(narrower.tools.len(), 1);
    assert_ne!(narrower.id, original.id);
    assert_eq!(narrower.tools["read_file"], original.tools["read_file"]);
    drop(job);
    assert!(hidden.is_operator_hidden("read_file"));
    let _new = member.start_brief(&grant, None).unwrap();
    let (_, fresh) = derive_with(&member);
    assert!(hidden.is_operator_hidden("read_file"));
    assert!(!fresh.is_operator_hidden("read_file"));
    assert!(!fresh.is_operator_hidden("write_file"));
}

/// #2955. A schema alone cannot identify a minted capability. The same
/// read tool on a different grant, or another exact target, has a new ID.
#[test]
fn brief_identity_binds_the_effective_ceiling_and_definition() {
    let mint = |root: &str, path: &str| {
        let grant = Caveats {
            fs_read: Scope::only([root.to_owned()]),
            ..Caveats::top()
        };
        let mut policy = ExposureSettings::default()
            .for_member(None, &grant)
            .with_member_writes(
                crate::agentic::tools::exposure::MemberWrites::new([path.to_owned()]).unwrap(),
            );
        let job = policy.start_brief(&grant, None).unwrap();
        let _ = derive_with(&policy);
        job.0.receipt().unwrap()
    };
    let a = mint("one", "a.rs");
    let b = mint("two", "a.rs");
    let c = mint("one", "b.rs");
    assert_eq!(a, mint("one", "a.rs"));
    assert_ne!(a.id, b.id);
    assert_ne!(a.id, c.id);
    assert_ne!(a.tools["read_file"], b.tools["read_file"]);
    assert_ne!(a.tools["write_file"], c.tools["write_file"]);
    assert_eq!(a.tools["read_file"], c.tools["read_file"]);
}

/// #2955. A second role assignment cannot remove an existing ceiling.
#[test]
fn a_more_permissive_role_cannot_reopen_a_held_brief() {
    let initial = Caveats {
        exec: Scope::none(),
        net: Scope::none(),
        ..Caveats::top()
    };
    let limited = ExposureSettings::default()
        .for_member(None, &initial)
        .for_member(None, &Caveats::top());
    assert!(!limited.operator_visible("run_command"));
    assert!(!limited.operator_visible("web_fetch"));
    assert_eq!(limited.attenuate(Caveats::top()), initial);
}

/// #2955. A search-first request cannot add a discovery tool to a role
/// whose operator expressly withheld it.
#[test]
fn a_discovery_first_brief_still_respects_the_operator() {
    let role = ["read_file".to_owned()];
    let mut member = ExposureSettings::default()
        .for_member(Some(&role), &Caveats::top())
        .with_member_discovery();
    let _job = member.start_brief(&Caveats::top(), None).unwrap();
    let (tools, _) = derive_with(&member);
    assert_eq!(names(&tools), ["read_file"]);
}

/// #2955. A Build receipt has the same workspace prerequisites on the
/// wire as at execution. A file-only grant never supplies those roots.
#[test]
fn exec_none_offers_only_the_usable_host_approved_command() {
    use crate::agentic::shepherd::MemberBuildGrant;
    let command = "cargo check --lib";
    let check =
        MemberBuildGrant::for_seat("/work", &Roles::bundled().coder, false, Some(command)).unwrap();
    for (read, write, allowed) in [
        ("/work", "/work", true),
        ("/work", "/work/src/parser.rs", false),
        ("/other", "/work", false),
    ] {
        let grant = Caveats {
            exec: Scope::none(),
            fs_read: Scope::only([read.to_owned()]),
            fs_write: Scope::only([write.to_owned()]),
            net: Scope::none(),
            ..Caveats::top()
        };
        let role = ["run_command", "tool_search"].map(String::from);
        let mut policy = ExposureSettings::default().for_member(Some(&role), &grant);
        let job = policy.start_brief(&grant, Some(&check)).unwrap();
        let (defs, hidden) = derive_with(&policy);
        let offered = defs
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["function"]["name"] == "run_command");
        assert_eq!(offered.is_some(), allowed);
        assert_eq!(
            job.0.receipt().unwrap().tools.contains_key("run_command"),
            allowed
        );
        assert_eq!(hidden.is_operator_hidden("run_command"), !allowed);
        if let Some(def) = offered {
            assert_eq!(
                def["function"]["parameters"]["properties"]["command"]["enum"],
                serde_json::json!([command])
            );
        }
        if !allowed {
            assert!(hidden
                .promote("run_command")
                .message("run_command")
                .unwrap()
                .contains("not available"));
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:56 EST | Date: 2026-12-27
