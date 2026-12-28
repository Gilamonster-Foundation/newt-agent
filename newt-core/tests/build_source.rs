//! Exercise the source identity check in Cargo's build script.
include!("../build.rs");

/// A fresh `cargo install --git` used to stamp every build as dirty.
/// Only Cargo's empty root marker may stand in for a clean checkout.
#[test]
fn cargo_checkout_marker_preserves_the_committed_version() {
    let checkout = tempfile::tempdir().unwrap();
    let marker = checkout.path().join(".cargo-ok");
    let dirty = |status| has_source_changes(checkout.path(), status);

    assert!(dirty("?? .cargo-ok\0"));
    fs::write(&marker, "").unwrap();
    assert!(!dirty(""));
    assert!(!dirty("?? .cargo-ok\0"));
    for status in [
        "?? new.rs\0",
        "?? .cargo-ok\0?? new.rs\0",
        " M src/lib.rs\0?? .cargo-ok\0",
        "A  .cargo-ok\0",
        "?? nested/.cargo-ok\0",
        "?? .cargo-ok \0",
    ] {
        assert!(dirty(status), "{status:?}");
    }
    fs::write(&marker, "user data").unwrap();
    assert!(dirty("?? .cargo-ok\0"));

    #[cfg(unix)]
    {
        fs::remove_file(&marker).unwrap();
        let target = checkout.path().join("empty");
        fs::write(&target, "").unwrap();
        std::os::unix::fs::symlink(target, marker).unwrap();
        assert!(dirty("?? .cargo-ok\0"));
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 20:24 EST | Date: 2026-12-27
