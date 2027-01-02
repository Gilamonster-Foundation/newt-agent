use super::*;
use crate::flock_workspace::git;

fn git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "t@t"],
        vec!["config", "user.name", "t"],
        // Keep line endings verbatim so checked-out content matches on
        // Windows runners (default autocrlf would turn "\n" into "\r\n").
        vec!["config", "core.autocrlf", "false"],
    ] {
        git(p, &args).unwrap();
    }
    std::fs::write(p.join("hello.txt"), "world\n").unwrap();
    git(p, &["add", "-A"]).unwrap();
    git(p, &["commit", "-qm", "init"]).unwrap();
    dir
}

#[test]
fn plan_author_prompt_steers_to_minimal_action_only_subtasks() {
    // Keep the work plan short. Inspection and verification are already
    // part of the checks that shepherd runs for each implementation step.
    assert!(PLAN_AUTHOR_SYSTEM.contains("FEWEST"));
    assert!(PLAN_AUTHOR_SYSTEM.contains("MUST change code"));
    assert!(PLAN_AUTHOR_SYSTEM.contains("Do NOT create separate"));
    assert!(PLAN_AUTHOR_SYSTEM.contains("verifies EVERY subtask"));
}

#[test]
fn plan_author_prompt_forbids_rephrased_verify_subtasks_and_gives_a_worked_example() {
    // Regression (autopsy 2026-07-02-pr802-baseline, T2-humanize-duration x
    // qwen3-coder:30b / qwen2.5-coder:32b x2 / deepseek-r1:70b, secondary tag
    // planner-over-decomposition): the literal-verb prohibition above was not
    // enough — planners kept the anti-pattern alive by REPHRASING the forbidden
    // verbs. tmp.zfbIvGkXKX emitted 6 dependent leaves for a one-line bug fix
    // (fix-seconds-component, handle-minutes-and-seconds,
    // format-minutes-and-seconds, test-edge-cases, clean-up-code,
    // update-comments) — "Add ... tests", "Refactor ... readability", "Update
    // comments" never say the literal word "test"/"verify" — then stalled with
    // 4 leaves unreached after leaf 2 broke scope (.plan.log:79-80, "plan
    // incomplete"). A worked one-shot example is a stronger anti-pattern signal
    // than a word blocklist alone.
    assert!(PLAN_AUTHOR_SYSTEM.contains("REPHRASINGS"));
    assert!(PLAN_AUTHOR_SYSTEM.contains("is ONE subtask, not six"));
    assert!(PLAN_AUTHOR_SYSTEM.contains("fix-duration-format"));
}

#[test]
fn github_refs_parses_issue_and_pr_urls_in_prose() {
    // The exact prompt shape from the #548 exercise: a URL in surrounding prose.
    let refs = github_refs(
        "https://github.com/Gilamonster-Foundation/newt-agent/issues/548 <- take a look",
    );
    assert_eq!(
        refs,
        vec![(
            "Gilamonster-Foundation".to_string(),
            "newt-agent".to_string(),
            "issues".to_string(),
            "548".to_string(),
        )]
    );
    // PR URLs (kind = pull) and trailing punctuation on the number.
    let refs = github_refs("see https://github.com/o/r/pull/12).");
    assert_eq!(refs[0].2, "pull");
    assert_eq!(refs[0].3, "12");
    // No GitHub URL ⇒ nothing (authoring just uses the goal text).
    assert!(github_refs("implement the thing").is_empty());
}

#[test]
fn one_shot_authority_grants_fs_keeps_exec_and_net_denied() {
    use newt_policy::preset::{ScopeKeyword, ScopeSpec};
    let denied = ScopeSpec::Keyword(ScopeKeyword::None);
    let all = ScopeSpec::Keyword(ScopeKeyword::All);
    let mut plan = newt_core::plan::Plan::from_toml_str(
        "goal = \"g\"\n[[subtask]]\nid = \"a\"\ninstruction = \"do a thing\"\n",
    )
    .unwrap();
    // Authored default is fully denied on every axis.
    assert_eq!(plan.subtasks[0].caveat_policy.fs_write, denied);
    // #3584: one-shot authoring precedes operator review. A generated
    // verification command must never enter the approved file-check map.
    plan.subtasks[0].verify = Some("unreviewed command".into());
    grant_one_shot_authority(&mut plan);
    assert!(
        plan.subtasks[0].verify.is_none(),
        "generated checks need independent approval"
    );
    let pol = &plan.subtasks[0].caveat_policy;
    assert_eq!(pol.fs_read, all, "fs_read granted");
    assert_eq!(pol.fs_write, all, "fs_write granted");
    // No shell or network authority is handed out.
    assert_eq!(pol.exec, denied, "exec stays denied");
    assert_eq!(pol.net, denied, "net stays denied");
}

#[test]
fn plan_preview_lists_leaves_and_their_deps() {
    // Pure (in-memory plan, no fs): the preview shows the goal, the subtask
    // count, and the LEAVES (dispatch units) — a branch is not listed.
    let plan = newt_core::plan::Plan::from_toml_str(
        "goal = \"ship it\"\n\
         [[subtask]]\nid=\"epic\"\ninstruction=\"big\"\n\
         [[subtask]]\nid=\"a\"\ninstruction=\"do a\"\nparent=\"epic\"\n\
         [[subtask]]\nid=\"b\"\ninstruction=\"do b\"\nparent=\"epic\"\ndeps=[\"a\"]\n",
    )
    .unwrap();
    let preview = render_plan_preview(&plan);
    assert!(preview.contains("goal: ship it"), "{preview}");
    assert!(preview.contains("3 subtask(s); 2 leaf"), "{preview}");
    assert!(preview.contains("• a — do a"), "{preview}");
    assert!(preview.contains("• b — do b  (after a)"), "{preview}");
    assert!(
        !preview.contains("• epic"),
        "a branch is not a dispatch unit"
    );
    assert!(!preview.contains("will stall"), "a-leaf dep is satisfiable");
}

#[test]
fn plan_preview_flags_deps_that_will_stall() {
    // A leaf depending on a BRANCH (epic, never dispatched) or an ABSENT id
    // can never reach Done → flag it so the preview reveals an unrunnable plan.
    let plan = newt_core::plan::Plan::from_toml_str(
        "[[subtask]]\nid=\"epic\"\ninstruction=\"branch\"\n\
         [[subtask]]\nid=\"a\"\ninstruction=\"do a\"\nparent=\"epic\"\ndeps=[\"epic\"]\n\
         [[subtask]]\nid=\"b\"\ninstruction=\"do b\"\nparent=\"epic\"\ndeps=[\"ghost\"]\n",
    )
    .unwrap();
    let preview = render_plan_preview(&plan);
    assert!(
        preview.contains("epic [will stall]"),
        "branch dep: {preview}"
    );
    assert!(
        preview.contains("ghost [will stall]"),
        "absent dep: {preview}"
    );
}

#[test]
fn parse_authored_plan_maps_json_to_a_default_deny_plan() {
    // Tolerates fences/prose; maps deps/verify; authority is NOT model-granted.
    let raw = "Sure! ```json\n{\"goal\":\"g\",\"subtasks\":[\
        {\"id\":\"a\",\"instruction\":\"do a\",\"verify\":\"just check | head -n 2\"},\
        {\"id\":\"b\",\"instruction\":\"do b\",\"deps\":[\"a\"]}]}\n``` (done)";
    let plan = parse_authored_plan(raw).expect("parsed a plan");
    assert_eq!(plan.goal.as_deref(), Some("g"));
    assert_eq!(plan.subtasks.len(), 2);
    assert_eq!(plan.subtasks[1].deps, vec!["a"]);
    assert_eq!(plan.subtasks[0].verify.as_deref(), Some("just check"));
    assert!(plan.subtasks[0].parent.is_none());
    // default-DENY: the model proposes work, never authority.
    assert_eq!(
        plan.subtasks[0].caveat_policy,
        newt_core::plan::CaveatPolicy::default()
    );
}

#[test]
fn parse_authored_plan_rejects_empty_or_unparseable() {
    assert!(parse_authored_plan("no json at all").is_none());
    assert!(
        parse_authored_plan("{\"goal\":\"g\",\"subtasks\":[]}").is_none(),
        "empty subtasks → not a usable plan"
    );
    assert!(parse_authored_plan("{not json}").is_none());
    // DUPLICATE ids → rejected (they would desync the execute-time cursor into
    // an unbounded re-dispatch loop).
    assert!(
        parse_authored_plan(
            "{\"subtasks\":[{\"id\":\"a\",\"instruction\":\"x\"},{\"id\":\"a\",\"instruction\":\"y\"}]}"
        )
        .is_none(),
        "duplicate ids"
    );
    // Empty / whitespace id or instruction → rejected.
    assert!(
        parse_authored_plan("{\"subtasks\":[{\"id\":\"  \",\"instruction\":\"x\"}]}").is_none(),
        "blank id"
    );
    assert!(
        parse_authored_plan("{\"subtasks\":[{\"id\":\"a\",\"instruction\":\"\"}]}").is_none(),
        "empty instruction"
    );
}

#[tokio::test]
async fn author_plan_decomposes_a_goal_via_the_model() {
    struct PlanMock;
    #[async_trait::async_trait]
    impl Dispatcher for PlanMock {
        async fn dispatch(
            &self,
            _b: &dispatch::PoolBackend,
            _m: &str,
            _r: newt_inference::ChatRequest,
        ) -> anyhow::Result<newt_inference::ChatReply> {
            Ok(newt_inference::ChatReply {
                content: "```json\n{\"goal\":\"ship\",\"subtasks\":[\
                    {\"id\":\"a\",\"instruction\":\"do a\",\"verify\":\"cargo test\"},\
                    {\"id\":\"b\",\"instruction\":\"do b\",\"deps\":[\"a\"]}]}\n```"
                    .to_string(),
                model_id: "m".into(),
                usage: None,
            })
        }
    }
    let cfg: Config = toml::from_str(
        "[[backends]]\nname=\"x\"\nendpoint=\"http://x:11434\"\nmodel=\"m\"\ntiers=[]\n",
    )
    .unwrap();
    let pool = BackendPool::from_configs(&cfg.backends);
    let plan = author_plan(&pool, &PlanMock, "m", "ship the thing", 8, None)
        .await
        .expect("authored a plan");
    assert_eq!(plan.goal.as_deref(), Some("ship"));
    assert_eq!(plan.subtasks.len(), 2);
    assert_eq!(plan.subtasks[1].deps, vec!["a"]);
    assert_eq!(
        plan.subtasks[0].caveat_policy,
        newt_core::plan::CaveatPolicy::default()
    );
}

#[test]
fn effective_markers_composes_remove_then_add() {
    // #819: the [plan.prune] override composes with the compiled lexicon —
    // removals first (and removals beat additions), then case-normalized
    // deduped additions.
    let cfg = newt_core::PlanPruneConfig {
        disabled: false,
        add_inspect: vec!["Scrutinize".into(), "  ".into(), "verify".into()],
        add_gate: vec!["smoke".into()],
        remove: vec!["REVIEW".into(), "verify".into()],
    };
    let m = effective_markers(Some(&cfg));
    assert!(
        marker_kind_in(&m, "Review the code for style").is_none(),
        "removed builtin no longer marks"
    );
    assert!(
        marker_kind_in(&m, "verify the output").is_none(),
        "a removed verb cannot be re-added"
    );
    assert!(matches!(
        marker_kind_in(&m, "Scrutinize the module"),
        Some(MarkerKind::Inspect)
    ));
    assert!(matches!(
        marker_kind_in(&m, "smoke the build"),
        Some(MarkerKind::Gate)
    ));
    // Untouched builtins survive.
    assert!(matches!(
        marker_kind_in(&m, "inspect the parser"),
        Some(MarkerKind::Inspect)
    ));
    // None = exactly the compiled defaults.
    let d = effective_markers(None);
    assert_eq!(d.len(), ACTION_MARKERS.len());
}

#[test]
fn prune_respects_the_config_lexicon() {
    // #819: a custom Inspect verb prunes under the composed lexicon and
    // survives under the defaults — the override is config, not code.
    let cfg = newt_core::PlanPruneConfig {
        add_inspect: vec!["scrutinize".into()],
        ..Default::default()
    };
    let mut plan = marker_plan(vec![
        marker_sub("pad", "Scrutinize the module layout", &[]),
        marker_sub("work", "Add the parser", &["pad"]),
    ]);
    prune_non_actionable_subtasks_in(&mut plan, &effective_markers(Some(&cfg)));
    let ids: Vec<&str> = plan.subtasks.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["work"], "custom inspect verb pruned, dep rewired");
    assert!(plan.subtasks[0].deps.is_empty());

    let mut plan2 = marker_plan(vec![
        marker_sub("pad", "Scrutinize the module layout", &[]),
        marker_sub("work", "Add the parser", &["pad"]),
    ]);
    prune_non_actionable_subtasks_in(&mut plan2, &effective_markers(None));
    assert_eq!(plan2.subtasks.len(), 2, "defaults do not know the verb");
}

#[tokio::test]
async fn author_plan_with_disabled_prune_keeps_padding_leaves() {
    // #819: [plan.prune] disabled = true restores the pre-#803 behavior —
    // the padded inspect leaf survives authoring; with the default config
    // it is pruned. Same mock, only the config differs.
    struct PaddedPlanMock;
    #[async_trait::async_trait]
    impl Dispatcher for PaddedPlanMock {
        async fn dispatch(
            &self,
            _b: &dispatch::PoolBackend,
            _m: &str,
            _r: newt_inference::ChatRequest,
        ) -> anyhow::Result<newt_inference::ChatReply> {
            Ok(newt_inference::ChatReply {
                content: "{\"goal\":\"g\",\"subtasks\":[\
                    {\"id\":\"look\",\"instruction\":\"Inspect the module\"},\
                    {\"id\":\"work\",\"instruction\":\"Add the fix\",\"deps\":[\"look\"]}]}"
                    .to_string(),
                model_id: "m".into(),
                usage: None,
            })
        }
    }
    let cfg: Config = toml::from_str(
        "[[backends]]\nname=\"x\"\nendpoint=\"http://x:11434\"\nmodel=\"m\"\ntiers=[]\n",
    )
    .unwrap();
    let pool = BackendPool::from_configs(&cfg.backends);
    let disabled = newt_core::PlanPruneConfig {
        disabled: true,
        ..Default::default()
    };
    let kept = author_plan(&pool, &PaddedPlanMock, "m", "g", 8, Some(&disabled))
        .await
        .expect("authored");
    assert_eq!(kept.subtasks.len(), 2, "disabled ⇒ padding survives");
    let pruned = author_plan(&pool, &PaddedPlanMock, "m", "g", 8, None)
        .await
        .expect("authored");
    assert_eq!(pruned.subtasks.len(), 1, "default ⇒ padding pruned");
    assert_eq!(pruned.subtasks[0].id, "work");
    assert!(pruned.subtasks[0].deps.is_empty(), "dep rewired");
}

// ── #801: prune non-actionable (inspect / terminal-gate) subtasks ──────────
fn marker_sub(id: &str, instruction: &str, deps: &[&str]) -> newt_core::plan::Subtask {
    newt_core::plan::Subtask {
        id: id.into(),
        instruction: instruction.into(),
        deps: deps.iter().map(|s| (*s).to_string()).collect(),
        parallel_ok: false,
        context: vec![],
        verify: None,
        status: newt_core::plan::SubtaskStatus::Pending,
        result: None,
        parent: None,
        kind: newt_core::plan::NodeKind::Task,
        needs: None,
        conversation_id: None,
        artifact_ref: None,
        caveat_policy: newt_core::plan::CaveatPolicy::default(),
    }
}
fn marker_plan(subs: Vec<newt_core::plan::Subtask>) -> newt_core::plan::Plan {
    newt_core::plan::Plan {
        goal: None,
        aggregation: newt_core::plan::Aggregation::default(),
        team_ceiling: None,
        subtasks: subs,
    }
}

#[test]
fn prune_drops_inspect_and_terminal_gate_rewiring_deps() {
    // The over-decomposed plan the DGX sweep caught (30b × T2): a read-only
    // inspect leaf, the real fix, and a trailing validate gate. WOULD FAIL before
    // #801 — all three subtasks survived and the inspect/gate tripped
    // nothing-to-land.
    let mut plan = marker_plan(vec![
        marker_sub(
            "inspect-test",
            "Inspect the existing test to understand the failure",
            &[],
        ),
        marker_sub(
            "fix",
            "Modify humanize_duration to return \"1m 30s\"",
            &["inspect-test"],
        ),
        marker_sub(
            "validate",
            "Verify the tests pass with cargo test",
            &["fix"],
        ),
    ]);
    prune_non_actionable_subtasks_in(&mut plan, &effective_markers(None));
    let ids: Vec<&str> = plan.subtasks.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["fix"],
        "inspect + terminal gate pruned, fix survives"
    );
    // the fix's dep on the removed inspect (which had no deps) is rewired away,
    // so it is immediately dispatchable instead of stalled on an absent dep.
    assert!(plan.subtasks[0].deps.is_empty(), "dangling dep removed");
}

#[test]
fn prune_keeps_a_gate_a_real_leaf_depends_on() {
    // A NON-terminal gate (a survivor still depends on it) is kept — the prune
    // bites only terminal gates.
    let mut plan = marker_plan(vec![
        marker_sub("extract", "Extract the sum into a helper", &[]),
        marker_sub("check", "Validate the helper compiles", &["extract"]),
        marker_sub("use", "Rewrite summarize to call the helper", &["check"]),
    ]);
    prune_non_actionable_subtasks_in(&mut plan, &effective_markers(None));
    let ids: Vec<&str> = plan.subtasks.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["extract", "check", "use"],
        "mid-plan gate retained"
    );
}

#[test]
fn prune_leaves_an_all_marker_plan_untouched() {
    // Every subtask is a marker → zero actionable work → the empty-guard leaves
    // the plan intact for plan_sanity / re-author, never half-pruned.
    let mut plan = marker_plan(vec![
        marker_sub("a", "Inspect the module", &[]),
        marker_sub("b", "Verify the build", &["a"]),
    ]);
    prune_non_actionable_subtasks_in(&mut plan, &effective_markers(None));
    assert_eq!(plan.subtasks.len(), 2, "all-marker plan untouched");
}

#[test]
fn prune_is_a_noop_on_a_plan_of_real_work() {
    // Non-marker leading verbs ("Add", "Rename") survive unchanged — the existing
    // behaviour for a well-formed multi-leaf plan, deps intact.
    let mut plan = marker_plan(vec![
        marker_sub("a", "Add error handling to parse_port", &[]),
        marker_sub("b", "Rename the helper", &["a"]),
    ]);
    prune_non_actionable_subtasks_in(&mut plan, &effective_markers(None));
    let ids: Vec<&str> = plan.subtasks.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["a", "b"]);
    assert_eq!(plan.subtasks[1].deps, vec!["a"]);
}

#[test]
fn ground_subtask_scopes_unions_def_sites_with_declared_files() {
    // #812 (§4b: augmentation, not replacement): the derived def-site
    // LEADS the scope, and the model's declared files are APPENDED — a
    // companion target grounding cannot see (a new test file) must stay
    // in the lane, and a mis-declaring model still cannot aim the fence
    // away from the real seam. Where derivation finds nothing, the
    // declaration alone survives.
    let mut plan = marker_plan(vec![
        marker_sub("fix", "Fix `humanize_duration` in the util module", &[]),
        marker_sub("new", "Create the brand-new reporting module", &[]),
    ]);
    plan.subtasks[0].context = vec!["tests/util_test.rs".to_string(), "src/util.rs".to_string()];
    plan.subtasks[1].context = vec!["src/report.rs".to_string()];
    let def_sites = |sym: &str| -> Vec<String> {
        if sym == "humanize_duration" {
            vec!["src/util.rs:2:pub fn humanize_duration".to_string()]
        } else {
            Vec::new()
        }
    };
    ground_subtask_scopes(&mut plan, &def_sites);
    assert_eq!(
        plan.subtasks[0].context,
        vec!["src/util.rs".to_string(), "tests/util_test.rs".to_string()],
        "derived seam leads; declared companion appended; dup deduped"
    );
    assert_eq!(
        plan.subtasks[1].context,
        vec!["src/report.rs".to_string()],
        "no def-site found → the declared file survives alone"
    );
}

#[test]
fn parse_authored_plan_reads_declared_files_into_context() {
    // #812: the authored JSON's `files` array lands in Subtask.context
    // (as the untrusted fallback the def-site derivation may override);
    // absent/empty `files` still parses with an empty context.
    let raw = r#"{"goal":"g","subtasks":[
        {"id":"a","instruction":"Fix util","files":["src/util.rs","  "],"deps":[]},
        {"id":"b","instruction":"Add docs","deps":["a"]}
    ]}"#;
    let plan = parse_authored_plan(raw).expect("parses");
    assert_eq!(plan.subtasks[0].context, vec!["src/util.rs".to_string()]);
    assert!(plan.subtasks[1].context.is_empty());
}

#[test]
fn plan_sanity_flags_dangling_deps_and_passes_clean_plans() {
    // Clean: b depends on a, both defined.
    let ok = newt_core::plan::Plan::from_toml_str(
        "goal = \"g\"\n[[subtask]]\nid = \"a\"\ninstruction = \"do a\"\n\
         [[subtask]]\nid = \"b\"\ninstruction = \"do b\"\ndeps = [\"a\"]\n",
    )
    .unwrap();
    assert!(plan_sanity(&ok).is_empty(), "{:?}", plan_sanity(&ok));
    // Dangling: b depends on a `ghost` no subtask defines.
    let bad = newt_core::plan::Plan::from_toml_str(
        "goal = \"g\"\n[[subtask]]\nid = \"b\"\ninstruction = \"do b\"\ndeps = [\"ghost\"]\n",
    )
    .unwrap();
    let probs = plan_sanity(&bad);
    assert!(probs.iter().any(|p| p.contains("ghost")), "{probs:?}");
}

/// Review of slice 5 round 9 (B5): two leaves sharing an id passed the
/// structural check; the executor and the approval then bound different
/// leaves to that id. A duplicate id is a structural problem.
#[test]
fn plan_sanity_flags_duplicate_ids() {
    let dup = newt_core::plan::Plan::from_toml_str(
        "goal = \"g\"\n[[subtask]]\nid = \"a\"\ninstruction = \"do a\"\n\
         [[subtask]]\nid = \"a\"\ninstruction = \"do b\"\n",
    )
    .unwrap();
    let probs = plan_sanity(&dup);
    assert!(probs.iter().any(|p| p.contains("`a`")), "{probs:?}");
}

// -- #691: claim-check backstop (refute a subtask targeting a symbol's wrong file) --

#[test]
fn claim_check_refutes_a_subtask_targeting_the_wrong_file() {
    // The #548 shape: plan says edit `help_lines` in newt-cli/src/flock_plan.rs, but
    // it's defined in newt-tui/src/lib.rs.
    let plan = newt_core::plan::Plan::from_toml_str(
        "goal = \"g\"\n[[subtask]]\nid = \"a\"\n\
         instruction = \"In newt-cli/src/flock_plan.rs, modify the `help_lines` function\"\n",
    )
    .unwrap();
    let def_sites = |sym: &str| -> Vec<String> {
        if sym == "help_lines" {
            vec!["newt-tui/src/lib.rs:8273:fn help_lines() {".to_string()]
        } else {
            vec![]
        }
    };
    let c = plan_grounding_contradictions(&plan, def_sites);
    assert!(
        c.iter()
            .any(|p| p.contains("help_lines") && p.contains("newt-tui/src/lib.rs")),
        "must cite the real def site: {c:?}"
    );
}

#[test]
fn claim_check_refutes_an_unquoted_symbol_in_the_wrong_file() {
    // #696: the warm #548 retest's subtask named the symbol UNQUOTED ("the
    // help_lines function"), so C's old backtick-only recall missed it.
    let plan = newt_core::plan::Plan::from_toml_str(
        "goal = \"g\"\n[[subtask]]\nid = \"a\"\n\
         instruction = \"Refactor the help_lines function in newt-cli/src/flock_plan.rs\"\n",
    )
    .unwrap();
    let def_sites = |sym: &str| -> Vec<String> {
        if sym == "help_lines" {
            vec!["newt-tui/src/lib.rs:8273:fn help_lines() {".to_string()]
        } else {
            vec![]
        }
    };
    let c = plan_grounding_contradictions(&plan, def_sites);
    assert!(
        c.iter()
            .any(|p| p.contains("help_lines") && p.contains("newt-tui")),
        "unquoted symbol must now be refuted: {c:?}"
    );
}

#[test]
fn claim_check_passes_when_the_claimed_file_matches_the_def() {
    let plan = newt_core::plan::Plan::from_toml_str(
        "goal = \"g\"\n[[subtask]]\nid = \"a\"\n\
         instruction = \"In newt-tui/src/lib.rs, modify `help_lines`\"\n",
    )
    .unwrap();
    let def_sites = |_: &str| vec!["newt-tui/src/lib.rs:8273:fn help_lines() {".to_string()];
    assert!(plan_grounding_contradictions(&plan, def_sites).is_empty());
}

#[test]
fn claim_check_never_refutes_a_new_symbol_or_pathless_step() {
    // defined nowhere (to be created) → no refutation
    let p1 = newt_core::plan::Plan::from_toml_str(
        "goal = \"g\"\n[[subtask]]\nid = \"a\"\ninstruction = \"create `new_thing` in src/new.rs\"\n",
    )
    .unwrap();
    assert!(plan_grounding_contradictions(&p1, |_| vec![]).is_empty());
    // no path claimed → nothing to check
    let p2 = newt_core::plan::Plan::from_toml_str(
        "goal = \"g\"\n[[subtask]]\nid = \"a\"\ninstruction = \"refactor `help_lines`\"\n",
    )
    .unwrap();
    let def = |_: &str| vec!["newt-tui/src/lib.rs:8273:fn help_lines() {".to_string()];
    assert!(plan_grounding_contradictions(&p2, def).is_empty());
}

#[test]
fn path_tokens_extracts_file_paths_only() {
    assert_eq!(
        path_tokens("edit newt-cli/src/flock_plan.rs and call `help_lines`, not foo"),
        vec!["newt-cli/src/flock_plan.rs".to_string()]
    );
    assert!(path_tokens("just a sentence with no paths").is_empty());
}

#[test]
fn repo_context_detects_language_layout_and_skips_non_repo() {
    let repo = git_repo();
    std::fs::write(repo.path().join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    std::fs::write(repo.path().join("main.rs"), "fn main() {}\n").unwrap();
    git(repo.path(), &["add", "-A"]).unwrap();
    git(repo.path(), &["commit", "-qm", "add cargo"]).unwrap();
    let ctx = fetch_repo_context(repo.path());
    assert!(ctx.contains("Rust"), "detects Rust: {ctx}");
    assert!(
        ctx.contains("cargo test"),
        "infers the build command: {ctx}"
    );
    assert!(ctx.contains("Cargo.toml"), "lists top-level entries: {ctx}");
    // A non-repo dir contributes nothing (authoring uses the goal text alone).
    let empty = tempfile::tempdir().unwrap();
    assert!(fetch_repo_context(empty.path()).is_empty());
}

// -- #687: grounding surfaces the real definition, not an earlier-sorting decoy --

#[test]
fn grounding_surfaces_the_definition_even_when_decoys_sort_first() {
    // The #548 shape: newt-cli/flock_plan.rs mentions of `help_lines` (decoys) sort
    // before the real `fn help_lines()` in newt-tui — they must NOT bury it.
    let blocks = vec![GroundingBlock {
        term: "help_lines".to_string(),
        defs: vec![
            "newt-tui/src/lib.rs:8273:fn help_lines() -> &'static [&'static str] {".to_string(),
        ],
        mentions: vec![
            "newt-cli/src/flock_plan.rs:100:    // help_lines rolls up the dgx block".to_string(),
            "newt-cli/src/flock_plan.rs:200:    assert!(out.contains(\"help_lines\"));".to_string(),
            "newt-cli/src/flock_plan.rs:300:    let _ = help_lines_marker;".to_string(),
        ],
    }];
    let out = format_grounding_hits(&blocks);
    assert!(
        out.contains("newt-tui/src/lib.rs:8273") && out.contains("[def]"),
        "the real definition must be surfaced and marked: {out}"
    );
}

#[test]
fn grounding_never_drops_a_definition_under_the_budget() {
    // Many mentions across many terms must not crowd a definition out.
    let blocks: Vec<GroundingBlock> = (0..30)
        .map(|i| GroundingBlock {
            term: format!("sym{i}"),
            defs: vec![format!("src/a.rs:{i}:fn sym{i}() {{")],
            mentions: (0..8)
                .map(|j| format!("src/b.rs:{j}:// sym{i} mention {j}"))
                .collect(),
        })
        .collect();
    let out = format_grounding_hits(&blocks);
    assert!(
        out.contains("[def]"),
        "definitions surface under the budget: {out}"
    );
    // the first hit is a definition, never a mention.
    let first = out
        .lines()
        .find(|l| l.trim_start().starts_with("sym"))
        .unwrap();
    assert!(
        first.contains("[def]"),
        "first hit must be a definition: {first}"
    );
}

#[test]
fn empty_blocks_yield_empty_grounding() {
    assert!(format_grounding_hits(&[]).is_empty());
}

/// #3584: one-shot must discard every embedded command, including commands
/// from a file. Only the operator's lock can grant an exact build command.
#[test]
fn one_shot_lock_replaces_all_leaf_commands_and_preserves_limits() {
    use newt_policy::preset::{ScopeKeyword, ScopeSpec};
    let dir = tempfile::tempdir().unwrap();
    let mut plan = marker_plan(vec![
        marker_sub("a", "implement", &[]),
        marker_sub("b", "test", &["a"]),
    ]);
    for step in &mut plan.subtasks {
        step.verify = Some("generated".into());
        step.caveat_policy.exec = ScopeSpec::default();
        step.caveat_policy.net = ScopeSpec::default();
        step.caveat_policy.max_calls = Some(3);
    }
    let lock = PlanApproval::OneShot {
        locked_verify: Some("locked check".into()),
    };
    let default = lock
        .prepare(&mut plan, dir.path(), Some("configured".into()))
        .unwrap();
    assert!(default.is_none());
    for step in &plan.subtasks {
        assert_eq!(step.verify.as_deref(), Some("locked check"));
        assert_eq!(
            step.caveat_policy.exec,
            ScopeSpec::Keyword(ScopeKeyword::None)
        );
        assert_eq!(
            step.caveat_policy.net,
            ScopeSpec::Keyword(ScopeKeyword::None)
        );
        assert_eq!(step.caveat_policy.max_calls, Some(3));
    }
}

/// #3584: inferred checks run through the host without giving the member
/// an operator-approved build command. No check means no one-shot dispatch.
#[test]
fn one_shot_uses_config_then_repo_but_never_approves_an_inference() {
    let dir = tempfile::tempdir().unwrap();
    let mut plan = marker_plan(vec![marker_sub("a", "implement", &[])]);
    let shot = || PlanApproval::OneShot {
        locked_verify: None,
    };
    assert!(shot()
        .prepare(&mut plan, dir.path(), None)
        .unwrap_err()
        .to_string()
        .contains("--locked-verify"));
    std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
    let empty = PlanApproval::OneShot {
        locked_verify: Some("  ".into()),
    };
    assert!(empty.prepare(&mut plan, dir.path(), None).is_err());
    assert_eq!(
        shot()
            .prepare(&mut plan, dir.path(), None)
            .unwrap()
            .as_deref(),
        Some("cargo test")
    );
    assert_eq!(
        shot()
            .prepare(&mut plan, dir.path(), Some("configured".into()))
            .unwrap()
            .as_deref(),
        Some("configured")
    );
    assert!(plan.subtasks[0].verify.is_none());
}

/// #3584: plain execution preserves the reviewed plan exactly.
#[test]
fn reviewed_file_keeps_its_own_checks_and_caveats() {
    let dir = tempfile::tempdir().unwrap();
    let mut plan = marker_plan(vec![marker_sub("a", "implement", &[])]);
    plan.subtasks[0].verify = Some("reviewed".into());
    let before = plan.to_toml_string().unwrap();
    let check = PlanApproval::ReviewedFile
        .prepare(&mut plan, dir.path(), Some("fallback".into()))
        .unwrap();
    assert_eq!(check.as_deref(), Some("fallback"));
    assert_eq!(plan.to_toml_string().unwrap(), before);
}

/// #757. The model names a kind. It never supplies an authority table.
#[test]
fn model_needs_only_narrow_a_one_shot_grant() {
    let mut plan = parse_authored_plan(
        r#"{"subtasks":[
        {"id":"missing","instruction":"write the file"},
        {"id":"unknown","instruction":"write the file","needs":"all"},
        {"id":"reader","instruction":"edit and run commands","needs":"read_only"},
        {"id":"editor","instruction":"edit","needs":"edit","caveat_policy":{"net":"all"}}
    ]}"#,
    )
    .unwrap();
    grant_one_shot_authority(&mut plan);
    for (n, subtask) in plan.subtasks.iter().enumerate() {
        let child = subtask
            .to_flock_task(&newt_acp_worker::worker_session_caveats(None))
            .caveats;
        assert_eq!(child.fs_write == newt_core::Scope::All, n == 3);
        assert_eq!(child.fs_read == newt_core::Scope::All, n >= 2);
        assert_eq!(child.exec, newt_core::Scope::none());
        assert_eq!(child.net, newt_core::Scope::none());
    }
}

/// #757. A file is also a limit in one-shot mode. The independent
/// check replaces the proposed check, never the reviewed file scopes.
#[test]
fn one_shot_keeps_file_permissions_before_checking_the_team_ceiling() {
    use newt_core::plan::Plan;
    use newt_core::Scope;
    let mut plan = Plan::from_toml_str(
        r#"
[team_ceiling]
fs_write = "all"
[[subtask]]
id = "parser"
instruction = "Trim whitespace"
needs = "edit"
verify = "unreviewed"
[subtask.caveat_policy]
fs_read = "none"
fs_write = ["src/parser.rs"]
[[subtask]]
id = "empty"
instruction = "No permissions supplied"
needs = "edit"
"#,
    )
    .unwrap();
    assert!(plan.validate_team().unwrap_err().contains("fs_write"));
    PlanApproval::OneShot {
        locked_verify: Some("cargo test".into()),
    }
    .prepare(&mut plan, Path::new("."), None)
    .unwrap();
    assert!(
        plan.validate_team().is_err(),
        "one-shot broadened the validated request"
    );
    plan.team_ceiling = None;
    let session = newt_acp_worker::worker_session_caveats(None);
    let task = plan.next_dispatch(&session).unwrap().1;
    assert_eq!(task.caveats.fs_write, Scope::only(["src/parser.rs".into()]));
    assert_eq!(task.caveats.fs_read, Scope::none());
    assert_eq!(task.caveats.exec, Scope::none());
    assert_eq!(task.verify.as_deref(), Some("cargo test"));
    assert_eq!(
        plan.subtasks[1].to_flock_task(&session).caveats.fs_write,
        Scope::none()
    );
}

/// #3834 / #757. Approval needs a named assignment and exact command.
#[test]
fn a_reviewed_file_preview_names_the_assignment_and_host_check() {
    let plan = newt_core::plan::Plan::from_toml_str(
        r#"
[[subtask]]
id = "parser"
instruction = "Trim whitespace"
needs = "edit"
context = ["src/parser.rs"]
verify = "cargo test parser"
[subtask.caveat_policy]
fs_read = "all"
fs_write = "all"
"#,
    )
    .unwrap();
    let preview = render_plan_preview(&plan);
    assert!(preview.contains("src/parser.rs"), "{preview}");
    assert!(preview.contains("cargo test parser"), "{preview}");
    assert!(preview.contains("host"), "{preview}");
}

/// #757. A team may narrow a leaf's edit without a separate context list.
#[test]
fn a_preview_shows_the_effective_team_write_limit() {
    let plan = newt_core::plan::Plan::from_toml_str(
        r#"
[team_ceiling]
fs_read = "all"
fs_write = ["src/parser.rs"]
[[subtask]]
id = "parser"
instruction = "Trim whitespace"
needs = "edit"
[subtask.caveat_policy]
fs_read = "all"
fs_write = "all"
"#,
    )
    .unwrap();
    let preview = render_plan_preview(&plan);
    assert!(preview.contains("src/parser.rs"), "{preview}");
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 15:37 EST | Date: 2026-12-25
