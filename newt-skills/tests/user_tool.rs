//! User tool manifests are data. A folder cannot choose another tool's name.
use newt_skills::{discover_user_tools, SkillScope, UserTool};
use std::{fs, path::Path};

const DOC: &str = "---
name: parse
description: Parse a report.
parameters:
  type: object
  properties:
    path: { type: string }
  required: [path]
caveats:
  exec: { only: [python3] }
  fs_read: { only: [reports] }
  net: none
---
Read one report.
";

fn install(root: &Path, name: &str, doc: &str) {
    let dir = root.join(name);
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("TOOL.md"), doc).unwrap();
    fs::write(dir.join("run.py"), "raise RuntimeError('must not run')").unwrap();
}

/// #2955. A drop-in needs a closed declaration with one executable entry.
#[test]
fn parse_declarations_without_turning_omissions_into_grants() {
    let tool = UserTool::parse(DOC).unwrap();
    assert_eq!(tool.name, "parse");
    assert_eq!(tool.description, "Parse a report.");
    assert_eq!(tool.parameters["required"][0].as_str(), Some("path"));
    let empty = SkillScope::Only(Default::default());
    assert_eq!(tool.caveats.fs_write, empty);
    assert_eq!(tool.caveats.net, empty);
    assert_eq!(
        tool.caveats.fs_read,
        SkillScope::Only(["reports".into()].into())
    );
    for invalid in [
        DOC.replace("parse", "../parse"),
        DOC.replace("parse", "other__parse"),
        DOC.replace("parse", &"a".repeat(60)),
        DOC.replace("parse", ".parse"),
        DOC.replace("net: none", "network: all"),
        DOC.replace("exec: { only: [python3] }", "exec: all"),
        DOC.replace("net: none", "net: { only: [], unknown: true }"),
        DOC.replace("description: Parse a report.", "description: ''"),
        DOC.replace("caveats:", "caveats_typo:"),
    ] {
        assert!(UserTool::parse(&invalid).is_err(), "{invalid}");
    }
}

/// #2955. Discovery captures source without importing, executing or following links.
#[test]
fn discover_only_one_regular_text_runner_and_capture_it() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    assert!(discover_user_tools(root).is_empty());
    install(root, "parse", DOC);
    install(root, ".shadow", DOC);
    install(root, "other", DOC);
    install(root, "both", &DOC.replace("parse", "both"));
    fs::write(root.join("both/run"), "#!/bin/sh\n").unwrap();
    install(root, "large", &DOC.replace("parse", "large"));
    fs::write(root.join("large/run.py"), vec![b' '; 128 * 1024]).unwrap();
    install(root, "empty", &DOC.replace("parse", "empty"));
    fs::write(root.join("empty/run.py"), "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        install(root, "linked", &DOC.replace("parse", "linked"));
        fs::remove_file(root.join("linked/run.py")).unwrap();
        symlink("../parse/run.py", root.join("linked/run.py")).unwrap();
        install(root, "multi", &DOC.replace("parse", "multi"));
        fs::hard_link(root.join("multi/run.py"), root.join("same")).unwrap();
    }
    let tools = discover_user_tools(root);
    assert_eq!(tools.len(), 1);
    fs::write(root.join("parse/run.py"), "print('changed')").unwrap();
    assert_eq!(tools[0].entrypoint, "run.py");
    assert_eq!(tools[0].document, DOC);
    assert_eq!(tools[0].runner, "raise RuntimeError('must not run')");
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
