//! #2955. The runtime and the advertised closed schema must agree even
//! when the full JSON Schema implementation is a test-only reference.

use super::*;

fn tool(root: &Path, field: Value, reads: &[&str]) -> Result<Tool, String> {
    let doc = MANIFEST
        .replace(
            "items: {type: array, items: {type: integer}}",
            &format!("path: {field}"),
        )
        .replace("[items]", "[path]")
        .replace(
            "  net: none",
            &format!("  fs_read: {{only: {}}}", json!(reads)),
        );
    bind(root, &doc, "pass", &Caveats::top())
}

fn parity(tool: &Tool, cases: &[(Value, bool)]) {
    let reference = jsonschema::validator_for(&tool.schema).unwrap();
    for (value, expected) in cases {
        let args = json!({"path":value});
        assert_eq!(
            reference.is_valid(&args),
            *expected,
            "{args} against {}",
            tool.schema
        );
        assert_eq!(
            tool.validate(&args),
            *expected,
            "{args} against {}",
            tool.schema
        );
    }
    for args in [json!({}), json!({"path":cases[0].0,"extra":0}), json!(null)] {
        assert!(!reference.is_valid(&args));
        assert!(!tool.validate(&args));
    }
}

#[test]
fn scalar_constraints_match_the_schema_without_rounding_large_integers() {
    let root = tempfile::tempdir().unwrap();
    let check =
        |field, cases: &[(Value, bool)]| parity(&tool(root.path(), field, &[]).unwrap(), cases);
    check(
        json!({"type":"string","description":"two characters","minLength":2.0,"maxLength":2,"default":"aa"}),
        &[
            (json!("é🦀"), true),
            (json!("e\u{301}"), true),
            (json!("é"), false),
            (json!("abc"), false),
            (json!(true), false),
        ],
    );
    check(
        json!({"type":"boolean","enum":[false]}),
        &[
            (json!(false), true),
            (json!(true), false),
            (json!(0), false),
        ],
    );
    check(
        json!({"type":"number","minimum":-1.5,"maximum":2}),
        &[
            (json!(-1.5), true),
            (json!(-2), false),
            (json!(1.75), true),
            (json!(2.0), true),
            (json!(2.01), false),
            (json!("1"), false),
        ],
    );
    check(
        json!({"type":"integer","minimum":-2.5,"maximum":10}),
        &[
            (json!(-2.0), true),
            (json!(-3), false),
            (json!(1.5), false),
            (json!(10), true),
            (json!(11), false),
        ],
    );
    const EXACT: u64 = 9_007_199_254_740_993;
    check(
        json!({"type":"integer","minimum":EXACT,"maximum":EXACT}),
        &[
            (json!(EXACT), true),
            (json!(EXACT - 1), false),
            (json!(EXACT + 1), false),
            (json!(9_007_199_254_740_992.0), false),
        ],
    );
    check(
        json!({"type":"number","enum":[1.0,-2,EXACT]}),
        &[
            (json!(1), true),
            (json!(-2.0), true),
            (json!(EXACT), true),
            (json!(EXACT - 1), false),
        ],
    );
}

#[test]
fn nested_arrays_named_objects_and_dicts_match_the_advertised_schema() {
    let root = tempfile::tempdir().unwrap();
    let closed = json!({"type":"object","properties":{"n":{"type":"integer"},"note":{"type":"string"}},"required":["n"]});
    let array = json!({"type":"array","items":closed,"minItems":1,"maxItems":2});
    let bound = tool(root.path(), array, &[]).unwrap();
    assert_eq!(
        bound.schema["properties"]["path"]["items"]["additionalProperties"],
        false
    );
    parity(
        &bound,
        &[
            (json!([{"n":1}]), true),
            (json!([{"n":1.0,"note":"ok"},{"n":2}]), true),
            (json!([]), false),
            (json!([{"n":1},{"n":2},{"n":3}]), false),
            (json!([{}]), false),
            (json!([{"n":1,"other":false}]), false),
            (json!([{"n":false}]), false),
            (json!({}), false),
        ],
    );
    let dict = tool(
        root.path(),
        json!({"type":"object","enum":[{"k":[1.0,null,false]}]}),
        &[],
    )
    .unwrap();
    parity(
        &dict,
        &[
            (json!({"k":[1,null,false]}), true),
            (json!({"k":[2,null,false]}), false),
            (json!({"k":[1,null,false],"more":0}), false),
            (json!([]), false),
        ],
    );
}

#[test]
fn exact_files_and_directories_always_intersect_the_authors_constraints() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("a+b")).unwrap();
    for file in ["a", "bb", "ccc"] {
        std::fs::write(root.join(file), "").unwrap();
    }
    let limits =
        json!({"type":"string","enum":["a","bb","a+b/f","outside"],"minLength":2,"maxLength":7});
    let exact = tool(&root, limits.clone(), &["a", "bb", "ccc"]).unwrap();
    assert_eq!(exact.schema["properties"]["path"]["enum"], json!(["bb"]));
    let both = tool(&root, limits.clone(), &["a", "bb", "ccc", "a+b"]).unwrap();
    parity(
        &both,
        &[
            (json!("bb"), true),
            (json!("a+b/f"), true),
            (json!("a"), false),
            (json!("ccc"), false),
            (json!("a+b/other"), false),
            (json!("outside"), false),
            (json!("abb/f"), false),
        ],
    );
    assert!(tool(&root, limits, &["a", "ccc"]).is_err());
}

#[test]
fn malformed_constraints_and_user_patterns_are_rejected_at_bind() {
    let root = tempfile::tempdir().unwrap();
    for field in [
        json!({"type":"boolean","enum":false}),
        json!({"type":"string","minLength":null}),
        json!({"type":"string","maxLength":1.2}),
        json!({"type":"string","pattern":".*"}),
        json!({"type":"number","minimum":"0"}),
        json!({"type":"integer","maximum":false}),
        json!({"type":"array","items":{"type":"string"},"minItems":-1}),
        json!({"type":"array","items":{"type":"string"},"maxItems":"1"}),
        json!({"type":"object","properties":{"k":{"type":"boolean"}},"required":["k","k"]}),
        json!({"type":"object","properties":{},"additionalProperties":true}),
        json!({"type":"boolean","description":false}),
        json!({"type":"boolean","unknown":true}),
    ] {
        assert!(tool(root.path(), field.clone(), &[]).is_err(), "{field}");
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:36 EST | Date: 2026-12-26
