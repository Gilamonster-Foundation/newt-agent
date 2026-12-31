//! #3831. A new guard needs a mutation. A retired guard cannot leave a stale row.

#[path = "common/mutation_table.rs"]
mod table;

use std::{collections::BTreeSet, fs, path::Path};
use table::MUTATIONS;

fn pins_match(markers: &BTreeSet<&str>, rows: &BTreeSet<&str>) -> bool {
    markers == rows && rows.len() >= 10
}

#[test]
fn removing_a_marker_or_a_row_does_not_pass() {
    let all: BTreeSet<_> = MUTATIONS.iter().map(|m| m.expect_red).collect();
    let mut fewer = all.clone();
    fewer.pop_first().unwrap();
    assert!(!pins_match(&all, &fewer));
    assert!(!pins_match(&fewer, &all));
}

/// Include the whole source trees so a new file with only a marker is caught.
fn visit(dir: &Path, markers: &mut BTreeSet<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            visit(&path, markers);
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "rs") {
            let text = fs::read_to_string(&path).unwrap();
            let mut lines = text.lines();
            while let Some(line) = lines.next() {
                if let Some(name) = line.trim().strip_prefix("// GUARD: ") {
                    let next = lines.next().unwrap().trim();
                    assert!(
                        next.starts_with(&format!("fn {name}(")),
                        "misplaced guard {name} in {path:?}"
                    );
                    assert!(markers.insert(name.to_owned()), "duplicate marker {name}");
                }
            }
        }
    }
}

#[test]
fn every_guard_and_only_a_guard_has_a_mutation() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut markers = BTreeSet::new();
    for dir in [
        "newt-policy/src",
        "newt-tty/src",
        "newt-ocap/src",
        "newt-core/src",
    ] {
        visit(&root.join(dir), &mut markers);
    }
    let markers: BTreeSet<_> = markers.iter().map(String::as_str).collect();
    let mut rows = BTreeSet::new();
    for mutation in MUTATIONS {
        let contents = fs::read_to_string(root.join(mutation.file)).unwrap();
        assert_ne!(mutation.from, mutation.to, "{}", mutation.defect);
        assert_eq!(
            contents.matches(mutation.from).count(),
            1,
            "{}",
            mutation.defect
        );
        assert!(
            rows.insert(mutation.expect_red),
            "duplicate guard {}",
            mutation.expect_red
        );
    }
    assert!(
        pins_match(&markers, &rows),
        "markers {markers:?}, rows {rows:?}"
    );
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:48 EST | Date: 2026-12-25
