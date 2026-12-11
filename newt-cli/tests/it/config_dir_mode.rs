//! Startup creates the operator config dir 0700, whatever the umask (#3604).
#![cfg(unix)]

use crate::common;
use assert_cmd::assert::OutputAssertExt;

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;

/// Test that on a fresh install, the operator config dir is created with mode 0700
/// even when the umask is group-writable. This verifies the fix for #3604.
#[test]
fn the_first_run_creates_the_config_dir_private_under_a_group_umask() {
    let root = common::isolated_root();
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_newt"));
    common::isolate(&mut cmd, root.path());

    // SAFETY: only the async-signal-safe umask runs between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o002);
            Ok(())
        })
    };

    // Run `newt help` which reaches `dispatch` and needs no network
    cmd.arg("help").assert().success();

    let config_dir = root.path().join(".newt");
    assert!(
        config_dir.exists(),
        "config dir {} should exist after newt help",
        config_dir.display()
    );

    let metadata = std::fs::metadata(&config_dir).expect("read config dir metadata");
    let mode = metadata.permissions().mode();
    assert_eq!(
        mode & 0o077,
        0,
        "config dir {} should be 0700, not 0{:o}; mode & 0o077 = 0o{:o}",
        config_dir.display(),
        mode,
        mode & 0o077
    );
}
