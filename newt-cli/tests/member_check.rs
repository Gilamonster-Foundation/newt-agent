//! Checks for a program that embeds newt and has no fence (gilamonster-agent#138):
//! the host runs each one as `newt member-check`, behind that newt's fence.
#![cfg(unix)]

use std::path::Path;
use std::time::{Duration, Instant};

use newt_core::agentic::roster::Roster;
use newt_core::agentic::shepherd::worktree_host::{MemberProgram, WorktreeHost};
use newt_core::agentic::shepherd::MemberHost as _;

fn program(newt: &str) -> MemberProgram {
    MemberProgram {
        newt: newt.into(),
        env: vec![("NEWT_CONFIG".into(), None)],
    }
}

fn host(dir: &Path) -> WorktreeHost {
    WorktreeHost::with_program(dir.into(), program(env!("CARGO_BIN_EXE_newt"))).unwrap()
}

/// A process whose arguments hold `mark`.
fn running(mark: &str) -> bool {
    let out = std::process::Command::new("ps")
        .args(["-axo", "args"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|line| line.contains(mark) && !line.contains("member-check"))
}

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "never: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_runs_behind_the_named_newts_fence() {
    if !newt_core::confined_exec::kernel_fs_fence_available() {
        eprintln!("skipped: no kernel fence here");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let step = root.join("step");
    std::fs::create_dir(&step).unwrap();
    let step = step.to_str().unwrap();
    let host = host(&root);
    let run = Roster::monotonic();

    let passed = host
        .check(step, "echo made > inside && echo said", &run)
        .await;
    assert_eq!(passed.exit, Some(0), "{passed:?}");
    assert!(passed.output.contains("said"), "{passed:?}");
    assert!(root.join("step/inside").exists());
    let failed = host.check(step, "exit 3", &run).await;
    assert_eq!(failed.exit, Some(3), "{failed:?}");

    let outside = root.join("outside");
    let refused = host
        .check(step, &format!("echo no > '{}'", outside.display()), &run)
        .await;
    assert_ne!(refused.exit, Some(0), "{refused:?}");
    assert!(!outside.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_ends_at_its_deadline_on_a_stop_and_when_it_is_dropped() {
    if !newt_core::confined_exec::kernel_fs_fence_available() {
        eprintln!("skipped: no kernel fence here");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let step = root.to_str().unwrap();
    let pid = std::process::id();

    let mark = format!("3{pid}1");
    let late = host(&root)
        .with_deadline(Duration::from_secs(2))
        .check(step, &format!("sleep {mark}"), &Roster::monotonic())
        .await;
    assert_eq!(late.exit, None, "{late:?}");
    assert!(late.output.contains("deadline"), "{late:?}");
    eventually("the late command ended", || !running(&mark));

    let mark = format!("3{pid}2");
    let run = Roster::monotonic();
    let (host, command) = (host(&root), format!("sleep {mark}"));
    let (stopped, ()) = tokio::join!(host.check(step, &command, &run), async {
        tokio::task::block_in_place(|| eventually("it started", || running(&mark)));
        run.stop_all();
    });
    assert_eq!(stopped.exit, None, "{stopped:?}");
    eventually("the stopped command ended", || !running(&mark));

    let mark = format!("3{pid}3");
    let (command, run) = (format!("sleep {mark}"), Roster::monotonic());
    tokio::select! {
        ended = host.check(step, &command, &run) => panic!("{ended:?}"),
        () = async {
            while !running(&mark) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        } => {}
    }
    eventually("the dropped command ended", || !running(&mark));
}

/// An older newt has no `member-check`. No run starts on it.
#[test]
fn a_program_that_cannot_run_members_is_refused_up_front() {
    let dir = tempfile::tempdir().unwrap();
    for (newt, why) in [
        ("/usr/bin/false", "cannot run shepherd members"),
        ("/no/newt", "could not run"),
    ] {
        let refused = WorktreeHost::with_program(dir.path().into(), program(newt))
            .err()
            .expect(newt)
            .to_string();
        assert!(refused.contains(why), "{refused}");
    }
}
