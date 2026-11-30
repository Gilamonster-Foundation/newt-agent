use super::transaction::Files;
use super::*;

/// #2724: never interpret text or a masked/nonzero exit as a checked move.
#[test]
fn check_receipt_requires_real_zero_and_confinement() {
    let mut output = ConfinedOutput {
        toolchains: Vec::new(),
        success: true,
        code: Some(0),
        stdout: Vec::new(),
        stderr: Vec::new(),
        sandbox_kind: crate::sandbox_seam::SandboxKind::None,
        timed_out: false,
    };
    assert!(checked_output(&output).is_err());
    output.sandbox_kind = crate::sandbox_seam::SandboxKind::Landlock;
    assert!(checked_output(&output).is_ok());
    output.success = false;
    output.code = Some(101);
    output.stderr = vec![b'x'; 10_000];
    let diagnostic = checked_output(&output).unwrap_err();
    assert!(diagnostic.contains("101"));
    assert!(diagnostic.len() < 6200);
    output.success = true;
    output.code = None;
    assert!(checked_output(&output).is_err());
    output.code = Some(0);
    output.timed_out = true;
    assert!(checked_output(&output).is_err());
}

/// #2724: the familiar write_file schema must disclose extraction and its keys.
#[test]
fn catalog_advertises_move() {
    let catalog = super::super::catalog::tool_definitions();
    let write = catalog
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["function"]["name"] == "write_file")
        .unwrap();
    let description = write["function"]["description"].as_str().unwrap();
    assert!(description.contains("move_from"));
    assert_eq!(
        write["function"]["parameters"]["properties"]["move_from"]["required"],
        serde_json::json!(["path", "items"])
    );
    // #2949/#2958: the sentence states the argument gate exactly as `execute`
    // enforces it, before any path lookup: content must be empty and copy_from
    // absent. The workspace here does not exist, so only the gate can answer.
    assert!(
        description.contains("content must be empty and copy_from absent"),
        "{description}"
    );
    let content = write["function"]["parameters"]["properties"]["content"]["description"]
        .as_str()
        .unwrap();
    assert!(
        content.contains("with move_from, must be empty"),
        "{content}"
    );
    let spec = serde_json::json!({ "path": "src/lib.rs", "items": ["helper"] });
    let workspace = "newt-core-test-workspace-that-does-not-exist";
    for args in [
        serde_json::json!({ "path": "src/helper.rs", "content": "// helpers\n", "move_from": spec }),
        serde_json::json!({ "path": "src/helper.rs", "content": "", "move_from": spec,
            "copy_from": { "path": "src/lib.rs", "start_line": 1, "end_line": 2 } }),
    ] {
        let refused = execute(&args, workspace, &Caveats::top(), None, &mut None)
            .err()
            .expect("the move_from gate refuses");
        assert_eq!(refused, "move_from requires empty content and no copy_from");
    }
    let past_gate = execute(
        &serde_json::json!({ "path": "src/helper.rs", "content": "", "move_from": spec }),
        workspace,
        &Caveats::top(),
        None,
        &mut None,
    )
    .err()
    .expect("the move_from gate refuses");
    assert!(past_gate.starts_with("workspace:"), "{past_gate}");
}

/// #2724/#2723: sibling grants select the build root, while missing grants
/// return the shared actionable refusal before any approval or mutation.
#[test]
fn sibling_move_requires_existing_write_authority() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let session = root.join("session");
    let sibling = root.join("sibling");
    std::fs::create_dir_all(&session).unwrap();
    std::fs::create_dir_all(sibling.join("src")).unwrap();
    std::fs::write(
        sibling.join("Cargo.toml"),
        "[package]\nname = \"sibling\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let source = sibling.join("src/lib.rs");
    let child = sibling.join("src/helpers.rs");
    let before = "fn helper() {}\n";
    std::fs::write(&source, before).unwrap();
    let args = serde_json::json!({"path":child, "content":"", "move_from":{"path":source, "items":["helper"]}});
    let mut caveats = Caveats {
        fs_read: crate::Scope::only([root.to_string_lossy().into_owned()]),
        fs_write: crate::Scope::only([session.to_string_lossy().into_owned()]),
        exec: crate::Scope::none(),
        net: crate::Scope::none(),
        ..Caveats::top()
    };
    let denied = execute(&args, session.to_str().unwrap(), &caveats, None, &mut None)
        .err()
        .unwrap();
    assert!(
        denied.contains("grant the worktree with --write <worktree>"),
        "{denied}"
    );
    for writes in [
        crate::Scope::only([sibling.to_string_lossy().into_owned()]),
        crate::Scope::All,
    ] {
        caveats.fs_write = writes;
        let admitted = execute(&args, session.to_str().unwrap(), &caveats, None, &mut None)
            .err()
            .unwrap();
        assert!(
            admitted.contains("explicit confined build authority"),
            "{admitted}"
        );
    }
    assert_eq!(std::fs::read_to_string(source).unwrap(), before);
    assert!(!child.exists());
}

/// CI-only real-resource proof grounding the mocked AST/transaction/check seam:
/// a tiny dependency-free library is checked before/after extraction, then an
/// actual compiler error restores both files. No kernel skip counts as a pass.
/// #3383: grounds the macro extraction/import assertions with a parent test
/// module that still sees the moved helper through `use super::*` under --tests.
/// Run the explicit --ignored command in docs/design/write-file-move-from.md.
#[test]
#[ignore = "CI-only: real confined cargo check; needs installed Rust and kernel build sandbox"]
fn real_move_from_fixture_compiles_and_failed_check_restores() {
    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let session = base.join("session");
    let root = base.join("sibling");
    std::fs::create_dir_all(&session).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    // Checking the session instead of the authorized sibling must fail.
    std::fs::write(session.join("Cargo.toml"), "invalid manifest").unwrap();
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"move_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n[lib]\npath = \"lib.rs\"\n").unwrap();
    let source = root.join("lib.rs");
    let child = root.join("helpers.rs");
    let before = concat!(
        "const N: u8 = 7;\n/// Exact docs\n#[inline]\n",
        "fn helper() -> String { format!(\"{N}\") }\n",
        "pub fn result() -> String { helper() }\n",
        "#[cfg(test)] mod tests { use super::*;\n",
        "#[test] fn parent_sees_helper() { assert_eq!(helper(), \"7\"); } }\n",
    );
    std::fs::write(&source, before).unwrap();
    let files = DiskFiles::open(&root, &source, &child).unwrap();
    let moved = extract::extract(before, &["helper".into()], "helpers").unwrap();
    let request = check_request(
        &root,
        &root,
        "move_fixture",
        &Caveats {
            net: newt_policy::caveats::Scope::none(),
            ..Caveats::top()
        },
    );
    let caveats = Caveats {
        fs_read: newt_policy::caveats::Scope::only([root.to_string_lossy().into_owned()]),
        fs_write: newt_policy::caveats::Scope::only([root.to_string_lossy().into_owned()]),
        exec: newt_policy::caveats::Scope::none(),
        net: newt_policy::caveats::Scope::none(),
        ..Caveats::top()
    };
    let args = serde_json::json!({"path":child, "content":"", "move_from":{"path":source, "items":["helper"]}});
    let denied = execute(&args, session.to_str().unwrap(), &caveats, None, &mut None);
    assert!(denied
        .err()
        .unwrap()
        .contains("explicit confined build authority"));
    assert_eq!(std::fs::read_to_string(&source).unwrap(), before);
    assert!(!child.exists());
    struct ApproveBuild(usize);
    impl PermissionGate for ApproveBuild {
        fn ask_dependency_fetch(
            &mut self,
            _prepared: &newt_policy::caveats::Caveats,
            _request: &newt_policy::permissions::PermissionRequest,
        ) -> newt_policy::permissions::PermissionDecision {
            newt_policy::permissions::PermissionDecision::Deny
        }
        fn ask_question(&mut self, _: &str) -> newt_policy::permissions::HumanQuestionOutcome {
            panic!("scoped fs_write needs only the Build authority prompt");
        }
        fn ask(
            &mut self,
            requests: &[newt_policy::permissions::PermissionRequest],
        ) -> newt_policy::permissions::PermissionDecision {
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0].kind,
                newt_policy::permissions::DenialKind::Build
            );
            self.0 += 1;
            newt_policy::permissions::PermissionDecision::Allow(Caveats::top())
        }
    }
    let mut gate = ApproveBuild(0);
    execute(
        &args,
        session.to_str().unwrap(),
        &caveats,
        None,
        &mut Some(&mut gate),
    )
    .unwrap();
    assert_eq!(gate.0, 1);

    assert_eq!(std::fs::read_to_string(&source).unwrap(), moved.source);
    assert_eq!(std::fs::read_to_string(&child).unwrap(), moved.child);
    let tests_request = build_tool_request(
        &root,
        &root,
        "cargo",
        ["check", "-p", "move_fixture", "--tests"],
        &caveats.net,
    );
    check(&tests_request).expect("parent tests retain access to the moved helper");
    files
        .change(transaction::File::Source, Some(&moved.source), Some(before))
        .unwrap();
    files
        .change(transaction::File::Child, Some(&moved.child), None)
        .unwrap();
    let broken = extract::Extracted {
        source: moved.source,
        child: "not Rust".into(),
    };
    let failure = transaction::run(&files, before, &broken, || check(&request)).unwrap_err();
    assert!(failure.contains("original files restored"), "{failure}");
    assert_eq!(std::fs::read_to_string(source).unwrap(), before);
    assert!(!child.exists());
}
