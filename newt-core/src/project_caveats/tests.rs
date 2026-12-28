use super::*;
use serde_json::json;

/// #2960. Only the selected phases, arguments and original project apply.
#[test]
fn approved_phases_and_root_are_fixed_for_a_request() {
    let project = tempfile::tempdir().unwrap();
    let mut selection = Selection::DEVELOPER;
    let issued = selection.bind_with(project.path(), |phase| {
        vec![format!("first {}", phase.as_str())]
    });
    let repeat = selection.bind_with(project.path(), |phase| {
        vec![format!("first {}", phase.as_str())]
    });
    let next = selection.bind_with(project.path(), |phase| {
        vec![format!("second {}", phase.as_str())]
    });
    assert_eq!(issued.id().unwrap(), repeat.id().unwrap());
    assert_ne!(issued.id().unwrap(), next.id().unwrap());
    selection.set("lint", false).unwrap();
    let narrowed = selection.bind_with(project.path(), |phase| {
        vec![format!("first {}", phase.as_str())]
    });
    assert_ne!(issued.id().unwrap(), narrowed.id().unwrap());
    let root = project.path().to_str().unwrap();
    let lint = json!({"phase":"lint"});
    assert_eq!(issued.commands(root, &lint).unwrap(), ["first lint"]);
    assert!(narrowed.commands(root, &lint).is_none());
    assert!(issued.commands(".", &lint).is_none());
    for args in [
        json!({"phase":"setup"}),
        json!({"phase":"test","dir":"."}),
        json!({"phase":"test","command":"extra"}),
        json!({"phase":"test","action":"other"}),
    ] {
        assert!(issued.commands(root, &args).is_none());
    }
}

#[test]
fn preset_intersects_the_delegated_roots_and_preserves_denials() {
    let project = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let file = project.path().join("allowed");
    std::fs::write(&file, "").unwrap();
    let member = file.canonicalize().unwrap().to_string_lossy().into_owned();
    let mut held = Caveats::top();
    held.fs_write = Scope::only([member.clone(), other.path().display().to_string()]);
    let bound = Selection::DEVELOPER.bind_with(project.path(), |_| vec![]);
    let limited = bound.clamp(held);
    assert_eq!(limited.fs_write, Scope::only([member]));
    assert_eq!(
        limited.fs_read,
        Scope::only([project.path().canonicalize().unwrap().display().to_string()])
    );
    assert_eq!(limited.net, Scope::none());
    assert_eq!(limited.exec, Scope::none());
    assert!(!bound.permits_tool("lifecycle"));
    let review = Selection::REVIEW.bind_with(project.path(), |_| vec![]);
    let limited = bound.clamp(review.clamp(limited));
    assert_eq!(limited.fs_write, Scope::none());
}

#[test]
fn removing_prerequisites_never_silently_restores_dependencies() {
    let mut selection = Selection::DEVELOPER;
    selection.set("read", false).unwrap();
    assert!(selection.set("test", true).is_err());
    assert!(selection.set("write", true).is_err());
    selection.set("read", true).unwrap();
    assert_eq!(selection, Selection::REVIEW);
    selection.set("write", true).unwrap();
    assert!(!selection.enabled("check"));
    selection.set("web", true).unwrap();
    assert!(selection.enabled("web"));
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:42 EST | Date: 2026-12-27
