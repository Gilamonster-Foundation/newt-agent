use super::*;

/// #3377: only a successful push to the PR's repo/branch and this task
/// worktree can bind the immutable head. A fresh task inherits no merge rights.
#[cfg(feature = "confine")]
#[test]
fn broker_merge_evidence_is_task_bound() {
    use crate::git_staging::Outcome;
    let session = WorktreeSession::default();
    let task = Path::new("task");
    let other = Path::new("other");
    let url = "https://github.com/o/r/pull/7";
    let pr = Outcome::PrCreated { url: url.into() };
    let push = |oid: &str| Outcome::Pushed {
        oid: oid.into(),
        owner: "o".into(),
        name: "r".into(),
        branch: "topic".into(),
    };
    session.record_broker_create(task, "o/r", "topic", &pr);
    assert!(session.merge_head(task, url).is_none());
    session.record_broker_push(task, &Outcome::DryRunChecked);
    session.record_broker_create(task, "o/r", "topic", &pr);
    assert!(session.merge_head(task, url).is_none());
    session.record_broker_push(task, &push("first"));
    session.record_broker_create(task, "o/different", "topic", &pr);
    session.record_broker_create(task, "o/r", "different", &pr);
    session.record_broker_create(other, "o/r", "topic", &pr);
    assert!(session.merge_head(task, url).is_none());
    assert!(session.merge_head(other, url).is_none());
    session.record_broker_create(task, "o/r", "topic", &pr);
    session.record_broker_push(task, &push("second"));
    assert_eq!(session.merge_head(task, url).as_deref(), Some("first"));
    assert!(session
        .merge_head(task, "https://github.com/o/r/pull/8")
        .is_none());
    session.lift();
    assert!(session.merge_head(task, url).is_none());
}
#[cfg(unix)]
use crate::agentic::tools::git_fixture::read_caveats;

// Invocation-local metadata seam: None simulates invalidated reciprocal links.
tokio::task_local! {
    pub(crate) static TASK_ROOT: std::cell::RefCell<Option<PathBuf>>;
}

pub(crate) fn policy_fixture(original: PathBuf, worktree: PathBuf) -> AdoptedWorktree {
    let common = original.join(".git");
    AdoptedWorktree {
        original,
        worktree,
        task_branch: Some("task".into()),
        admin: common.join("worktrees/task"),
        common,
        protected_branch: Some("main".into()),
        relocate_workspace_access: false,
    }
}

pub(crate) fn fixture(nested: bool) -> (tempfile::TempDir, AdoptedWorktree, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let original = temp.path().join("main");
    let worktree = if nested {
        original.join(".worktrees/task")
    } else {
        temp.path().join("task")
    };
    let common = original.join(".git");
    let admin = common.join("worktrees/task");
    let unrelated = temp.path().join("other");
    for dir in [&worktree, &admin, &unrelated, &common.join("objects")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&worktree, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let policy = policy_fixture(
        original.canonicalize().unwrap(),
        worktree.canonicalize().unwrap(),
    );
    (temp, policy, unrelated.canonicalize().unwrap())
}

/// #2733: removing the original root alone must not leave an ancestor grant
/// authorizing Python writes there; nested task worktrees still work.
#[test]
fn adoption_removes_ancestor_authority_but_keeps_task_and_disjoint_roots() {
    for nested in [false, true] {
        let (temp, policy, unrelated) = fixture(nested);
        let mut session = Caveats::top();
        session.fs_write = Scope::only([
            temp.path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            unrelated.to_string_lossy().into_owned(),
        ]);
        let narrowed = policy.attenuate(&session);
        assert!(!newt_policy::caveats::permits_path(
            &narrowed.fs_write,
            policy.original.join("source.rs").to_str().unwrap()
        ));
        assert!(newt_policy::caveats::permits_path(
            &narrowed.fs_write,
            policy.worktree.join("source.rs").to_str().unwrap()
        ));
        assert!(newt_policy::caveats::permits_path(
            &narrowed.fs_write,
            unrelated.to_str().unwrap()
        ));
        assert_eq!(narrowed.fs_read, session.fs_read);
    }
}

/// #2733: full access must also become a positive task-worktree fence.
#[test]
fn adoption_narrows_all_and_preserves_explicit_git_admin_only() {
    let (_temp, policy, _) = fixture(false);
    let narrowed = policy.attenuate(&Caveats::top());
    assert!(!newt_policy::caveats::permits_path(
        &narrowed.fs_write,
        policy.original.to_str().unwrap()
    ));
    let mut git = narrowed;
    git.fs_write = Scope::only(
        [
            policy.worktree.clone(),
            policy.admin.clone(),
            policy.common.join("objects"),
        ]
        .iter()
        .map(|p| p.to_string_lossy().into_owned()),
    );
    assert_eq!(policy.attenuate(&git).fs_write, git.fs_write);
    assert!(!newt_policy::caveats::permits_path(
        &git.fs_write,
        policy.common.join("HEAD").to_str().unwrap()
    ));
}

pub(crate) fn link(policy: &AdoptedWorktree) {
    std::fs::write(
        policy.worktree.join(".git"),
        format!("gitdir: {}\n", policy.admin.display()),
    )
    .unwrap();
    std::fs::write(policy.admin.join("commondir"), "../..\n").unwrap();
    std::fs::write(
        policy.admin.join("gitdir"),
        format!("{}\n", policy.worktree.join(".git").display()),
    )
    .unwrap();
}

/// #2733: only a new linked checkout of the same repository can be adopted;
/// existing worktrees and failed commands leave the session alone.
#[cfg(unix)]
#[test]
fn verified_creation_requires_new_matching_git_metadata() {
    let (temp, policy, _) = fixture(false);
    let candidate = Creation::before(
        &policy.original,
        &policy.worktree,
        &read_caveats(&[temp.path()]),
    )
    .unwrap();
    assert!(candidate.verify().is_none());
    let candidate = Creation::before(
        &policy.original,
        &policy.worktree,
        &read_caveats(&[temp.path()]),
    )
    .unwrap();
    link(&policy);
    // #2766: use the linked checkout's branch, never the protected source branch.
    std::fs::write(policy.admin.join("HEAD"), "ref: refs/heads/task\n").unwrap();
    let verified = candidate.verify().unwrap();
    assert_eq!(verified.task_branch.as_deref(), Some("task"));
    assert_eq!(verified.worktree, policy.worktree);
    assert!(Creation::before(
        &policy.original,
        &policy.worktree,
        &read_caveats(&[temp.path()])
    )
    .is_none());
    assert!(verified.valid(&read_caveats(&[temp.path()])));
    std::fs::write(policy.admin.join("commondir"), "/unrelated\n").unwrap();
    assert!(!verified.valid(&read_caveats(&[temp.path()])));
}

/// #2733: forged reverse links do not establish creation evidence.
#[cfg(unix)]
#[test]
fn creation_rejects_wrong_reverse_link() {
    let (temp, policy, _) = fixture(false);
    let candidate = Creation::before(
        &policy.original,
        &policy.worktree,
        &read_caveats(&[temp.path()]),
    )
    .unwrap();
    link(&policy);
    std::fs::write(
        policy.admin.join("gitdir"),
        policy.original.join(".git").to_string_lossy().as_bytes(),
    )
    .unwrap();
    assert!(candidate.verify().is_none());
}

/// #2733: held session state survives snapshots, is not shared with other
/// sessions, and only an explicit lift/new task removes the restriction.
#[test]
fn session_retains_adoption_until_explicit_lift() {
    let (_temp, policy, _) = fixture(true);
    let first = WorktreeSession::default();
    let second = WorktreeSession::default();
    first.adopt(policy.clone());
    for _ in 0..3 {
        assert_eq!(first.snapshot().unwrap().worktree, policy.worktree);
    }
    assert!(second.snapshot().is_none());
    first.lift();
    assert!(first.snapshot().is_none());
}

/// #2733: lexical traversal and symlink aliases cannot retain write authority.
#[cfg(unix)]
#[test]
fn original_checkout_aliases_and_parent_traversal_are_blocked() {
    let (temp, policy, _) = fixture(true);
    let alias = temp.path().join("alias");
    std::os::unix::fs::symlink(&policy.original, &alias).unwrap();
    assert!(policy.blocked(&alias.join("source.rs")));
    assert!(policy.blocked(&policy.worktree.join("../../source.rs")));
    let mut c = Caveats::top();
    c.fs_write = Scope::only([alias.to_string_lossy().into_owned()]);
    assert!(!newt_policy::caveats::permits_path(
        &policy.attenuate(&c).fs_write,
        &alias.join("source.rs").to_string_lossy()
    ));
}

/// #2733: attenuation never grants a task path that the caller cannot write.
#[test]
fn adoption_preserves_deny_all_and_unrelated_only_authority() {
    let (_temp, policy, unrelated) = fixture(false);
    let mut c = Caveats::top();
    for scope in [
        Scope::none(),
        Scope::only([unrelated.to_string_lossy().into_owned()]),
    ] {
        c.fs_write = scope.clone();
        assert_eq!(policy.attenuate(&c).fs_write, scope);
    }
}

/// #2733: a new Git checkout from a different repository is not adoption.
#[cfg(unix)]
#[test]
fn creation_rejects_a_foreign_repository() {
    let (temp, policy, _) = fixture(false);
    let candidate = Creation::before(
        &policy.original,
        &policy.worktree,
        &read_caveats(&[temp.path()]),
    )
    .unwrap();
    let foreign = temp.path().join("foreign.git");
    std::fs::create_dir(&foreign).unwrap();
    link(&policy);
    std::fs::write(
        policy.admin.join("commondir"),
        foreign.to_string_lossy().as_bytes(),
    )
    .unwrap();
    assert!(candidate.verify().is_none());
}

/// #2733: platforms without held, symlink-safe metadata reads cannot mint or
/// validate adoption evidence. A plausible Git layout cannot bypass that floor.
#[cfg(not(unix))]
#[test]
fn unsupported_metadata_reads_refuse_adoption() {
    let (_temp, policy, _) = fixture(false);
    assert!(Creation::before(&policy.original, &policy.worktree, &Caveats::top()).is_none());
    link(&policy);
    assert!(!policy.valid(&Caveats::top()));
}

/// #2748: a linked original checkout can share a common directory outside its
/// own root; an explicit common-dir grant must not expose its refs/config.
#[test]
fn adoption_fences_common_metadata_outside_the_original_checkout() {
    let (temp, mut policy, _) = fixture(false);
    let common = temp.path().join("shared.git");
    std::fs::rename(&policy.common, &common).unwrap();
    policy.common = common.canonicalize().unwrap();
    policy.admin = policy.common.join("worktrees/task");
    let authority = Caveats {
        fs_write: Scope::only([
            policy.common.to_string_lossy().into_owned(),
            policy.worktree.to_string_lossy().into_owned(),
        ]),
        ..Caveats::top()
    };
    let narrowed = policy.attenuate(&authority);
    for relative in [
        "HEAD",
        "index",
        "config",
        "packed-refs",
        // #2813: task refs and lock files stay broker-owned on every OS.
        "packed-refs.lock",
        "refs/heads/main",
        "refs/heads/task",
        "refs/heads/task.lock",
        "refs/remotes/origin/task",
        "logs/refs/heads/main",
        "logs/refs/heads/task",
    ] {
        let path = policy.common.join(relative);
        assert!(policy.blocked(&path), "{relative}");
        assert!(
            !newt_policy::caveats::permits_path(&narrowed.fs_write, &path.to_string_lossy()),
            "{relative}"
        );
    }
    for path in [
        &policy.worktree,
        &policy.admin,
        &policy.common.join("objects"),
    ] {
        assert!(newt_policy::caveats::permits_path(
            &narrowed.fs_write,
            &path.to_string_lossy()
        ));
    }
}

/// #2759: nested creation is distinguished from supported sibling creation
/// where held metadata reads can admit a candidate. Non-Unix refusal is covered
/// by unsupported_metadata_reads_refuse_adoption above.
#[cfg(unix)]
#[test]
fn adoption_2759_canonical_nested_destination() {
    let (temp, policy, _) = fixture(false);
    std::fs::create_dir(policy.original.join("sub")).unwrap();
    for (destination, expected) in [
        (policy.original.join(".worktrees/task"), true),
        (policy.original.join("sub/../task"), true),
        (policy.worktree.clone(), false),
    ] {
        let candidate = Creation::before(
            &policy.original.join("sub"),
            &destination,
            &read_caveats(&[temp.path()]),
        )
        .unwrap();
        assert_eq!(candidate.nested_in_original(), expected, "{destination:?}");
    }
}

/// #2757: an approved task handoff projects only existing workspace axes,
/// never exec/net authority, deny-all, or an unrelated caller's permissions.
#[test]
fn sibling_task_handoff_preserves_caller_bounds() {
    let (_temp, mut policy, unrelated) = fixture(false);
    policy.relocate_workspace_access = true;
    let mut base = Caveats::top();
    base.exec = Scope::only(["git".into()]);
    base.net = Scope::none();
    base.fs_read = Scope::only([policy.original.to_string_lossy().into_owned()]);
    base.fs_write = base.fs_read.clone();
    let task = policy.task_authority(&base);
    assert!(newt_policy::caveats::permits_path(
        &task.fs_read,
        &policy.worktree.to_string_lossy()
    ));
    assert!(newt_policy::caveats::permits_path(
        &task.fs_write,
        &policy.worktree.to_string_lossy()
    ));
    assert_eq!(task.exec, base.exec);
    assert_eq!(task.net, base.net);
    assert!(!newt_policy::caveats::permits_path(
        &policy.attenuate(&task).fs_write,
        &policy.original.to_string_lossy()
    ));
    for scope in [
        Scope::none(),
        Scope::only([unrelated.to_string_lossy().into_owned()]),
    ] {
        base.fs_read = scope.clone();
        base.fs_write = scope;
        assert_eq!(policy.task_authority(&base), base);
    }
}

/// #2771 round 2: routing needs a reciprocal same-repository link, including
/// when the session itself starts in a linked checkout. Advisory text survives
/// malformed, removed, and foreign metadata. Portable: no Git or held-root API.
#[test]
fn relative_task_root_requires_reciprocal_repository_binding() {
    let (_temp, policy, other) = fixture(false);
    let session = WorktreeSession::default();
    session.record_task_worktree(&policy.worktree, "task");
    assert!(session.task_root(&policy.original).unwrap().is_none());
    std::fs::create_dir(policy.worktree.join(".git")).unwrap();
    assert!(session.task_root(&policy.original).unwrap().is_none());
    std::fs::remove_dir(policy.worktree.join(".git")).unwrap();
    link(&policy);
    assert_eq!(
        session.task_root(&policy.original).unwrap(),
        Some(policy.worktree.clone())
    );
    for backlink in ["", "missing", policy.common.to_str().unwrap()] {
        std::fs::write(policy.admin.join("gitdir"), backlink).unwrap();
        assert!(
            session.task_root(&policy.original).unwrap().is_none(),
            "{backlink}"
        );
        assert!(session.task_hint().is_some());
    }
    link(&policy);
    let other_admin = policy.common.join("worktrees/other");
    std::fs::create_dir(&other_admin).unwrap();
    std::fs::write(
        other.join(".git"),
        format!("gitdir: {}", other_admin.display()),
    )
    .unwrap();
    std::fs::write(other_admin.join("commondir"), "../..").unwrap();
    assert_eq!(
        session.task_root(&other).unwrap(),
        Some(policy.worktree.clone())
    );
    // A self-consistent foreign admin cannot bind to the session repository.
    let foreign = other.join("foreign");
    std::fs::create_dir(&foreign).unwrap();
    std::fs::write(
        foreign.join("gitdir"),
        policy.worktree.join(".git").to_str().unwrap(),
    )
    .unwrap();
    std::fs::write(
        policy.worktree.join(".git"),
        format!("gitdir: {}", foreign.display()),
    )
    .unwrap();
    assert!(session.task_root(&policy.original).unwrap().is_none());
    assert!(session.task_hint().is_some());
}

/// #3692: adoption must leave authority the gate can mint again. A grant the
/// operator holds is added back on every refresh; when it is an ancestor of a
/// root adoption split out (the task worktree under a held directory, or
/// `objects` under a held `.git`), the nested root failed the anchor check and
/// every later call was refused, reads included.
#[cfg(unix)]
#[test]
fn adoption_under_a_held_root_stays_mintable() {
    use newt_policy::caveats::permits_path;
    use newt_policy::DenialKind::{FsRead, FsWrite};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (main, held) = (root.join("main"), root.join("held"));
    let task = held.join("task");
    for dir in [
        &task,
        &main.join(".git/objects"),
        &main.join(".git/worktrees/task"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let policy = AdoptedWorktree {
        relocate_workspace_access: true,
        ..policy_fixture(main.clone(), task.clone())
    };
    let key = [root.join("operator/identity.pem")];
    let protection = crate::workspace_protection::WorkspaceProtection::new(&[], &key).unwrap();
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let session = Caveats {
        fs_read: Scope::only([text(&main)]),
        fs_write: Scope::only([text(&main)]),
        ..Caveats::top()
    };
    for grant in [held.clone(), main.join(".git")] {
        let grants = [(FsRead, text(&grant)), (FsWrite, text(&grant))];
        // A saved approval is in the turn's authority; a session one is not.
        for base in [
            session.clone(),
            newt_policy::widen_caveats(&session, &grants),
        ] {
            let mut current = policy.attenuate(&policy.task_authority(&base));
            for refresh in 0..2 {
                let minted = newt_policy::widen_caveats(&current, &grants);
                protection
                    .validate_caveats(&minted)
                    .unwrap_or_else(|error| panic!("{grant:?} refresh {refresh}: {error}"));
                current = policy.attenuate(&minted);
            }
            let writes = |path: &Path| permits_path(&current.fs_write, &text(path));
            assert!(writes(&task.join("file")) && writes(&main.join(".git/objects/aa")));
            assert!(!writes(&main.join("src")) && !writes(&main.join(".git/config")));
            assert!(permits_path(&current.fs_read, &text(&task.join("file"))));
        }
    }
}
