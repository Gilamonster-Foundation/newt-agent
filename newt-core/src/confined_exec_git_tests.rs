//! #2835: a git metadata object replaced after authority preparation never
//! lets the confined child read what the replacement points at. agent-bridle
//! now installs the fence only inside its spawn funnel, so the swap lands
//! before admission here. agent-bridle-core's own tests pause inside the funnel
//! and prove that the rules anchor on the held descriptors.
use super::*;
#[path = "../tests/support/linked_git_fixture.rs"]
mod fixture_support;

#[test]
fn metadata_replacement_never_reads_the_outside_object() {
    assert!(agent_bridle::landlock_is_supported());
    for component in [".git/worktrees/linked", ".git", "."] {
        let (_fixture, repo, linked) = fixture_support::fixture();
        crate::git_hardening::own_gitdir_grants(&linked);
        let target = repo.join(component).canonicalize().unwrap();
        let suffix = if component == "." {
            ".git/sentinel"
        } else {
            "sentinel"
        };
        let exposed = target.join(suffix);
        std::fs::write(&exposed, "inside\n").unwrap();
        let request = build_tool_request(
            &linked,
            &linked,
            "/bin/cat",
            [exposed.to_str().unwrap()],
            &Scope::All,
        );
        // Control: unswapped, the same request reads the object it was granted.
        let control = ConstrainedExecutor::run(&request).unwrap();
        assert_eq!(control.stdout, b"inside\n", "{component}");

        let outside = tempfile::tempdir().unwrap();
        let private = outside.path().join(suffix);
        std::fs::create_dir_all(private.parent().unwrap()).unwrap();
        std::fs::write(private, "outside secret\n").unwrap();
        let moved = repo.parent().unwrap().join("moved");
        std::fs::rename(&target, &moved).unwrap();
        std::os::unix::fs::symlink(outside.path(), &target).unwrap();
        let leaked = ConstrainedExecutor::run(&request)
            .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("outside secret"));
        std::fs::remove_file(&target).unwrap();
        std::fs::rename(&moved, &target).unwrap();
        assert!(
            !leaked,
            "metadata replacement leaked an outside sentinel: {component}"
        );
    }
}
