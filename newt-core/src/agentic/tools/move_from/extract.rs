//! Pure full-file Rust extraction. Page outlines are never mutation spans.
use std::collections::BTreeSet;
use tree_sitter::Node;

pub(crate) struct Extracted {
    pub source: String,
    pub child: String,
}

pub(super) fn extract(source: &str, names: &[String], module: &str) -> Result<Extracted, String> {
    let wanted: BTreeSet<_> = names.iter().map(String::as_str).collect();
    if wanted.is_empty() || wanted.len() != names.len() {
        return Err("move_from needs unique, nonempty item names".into());
    }
    if matches!(
        module,
        "self" | "super" | "crate" | "Self" | "_" | "async" | "await" | "dyn" | "gen" | "try"
    ) || module.is_empty()
        || !module
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err("destination must have a plain Rust module name".into());
    }
    let declaration = format!("mod {module};");
    let declaration_tree = crate::ast_outline::parse_rust(&declaration)?;
    if declaration_tree.root_node().has_error() {
        return Err("destination is not a valid Rust module name".into());
    }
    let tree = crate::ast_outline::parse_rust(source)?;
    let root = tree.root_node();
    if root.has_error() {
        return Err("source must parse as a complete Rust file".into());
    }
    let mut cursor = root.walk();
    let mut pending = Vec::new();
    let mut found = BTreeSet::new();
    let mut cuts = Vec::new();
    let mut child = String::from("#[allow(unused_imports)]\nuse super::*;\n\n");
    let mut wiring = format!("\nmod {module};\n");
    for node in root.named_children(&mut cursor) {
        let text = &source[node.byte_range()];
        if node.kind() == "attribute_item"
            || matches!(node.kind(), "line_comment" | "block_comment")
                && !text.starts_with("//!")
                && !text.starts_with("/*!")
        {
            pending.push(node);
            continue;
        }
        let name = node
            .child_by_field_name("name")
            .map(|n| &source[n.byte_range()]);
        if name == Some(module) {
            return Err("destination module name already exists in the source".into());
        }
        if name.is_some_and(|name| wanted.contains(name)) {
            let name = name.unwrap();
            if node.kind() != "function_item" || !found.insert(name) {
                return Err(format!(
                    "{name}: expected one unambiguous top-level free function"
                ));
            }
            validate_node(node, source, name)?;
            for attribute in &pending {
                validate_node(*attribute, source, name)?;
            }
            let visibility = node
                .named_children(&mut node.walk())
                .find(|n| n.kind() == "visibility_modifier")
                .map(|n| &source[n.byte_range()]);
            let normalized_visibility =
                visibility.map(|text| text.split_whitespace().collect::<String>());
            let import_visibility = match normalized_visibility.as_deref() {
                None => "",
                Some("pub") => "pub ",
                Some("pub(crate)") => "pub(crate) ",
                _ => {
                    return Err(format!(
                        "{name}: visibility `{}` is not supported by move_from",
                        visibility.unwrap()
                    ))
                }
            };
            let start = pending
                .first()
                .map_or(node.start_byte(), |n| n.start_byte());
            child.push_str(&source[start..node.start_byte()]);
            if visibility.is_none() {
                child.push_str("pub(super) ");
            }
            child.push_str(text);
            child.push_str("\n\n");
            wiring.push_str(&format!(
                "#[allow(unused_imports)]\n{import_visibility}use {module}::{name};\n"
            ));
            cuts.push(start..node.end_byte());
        }
        pending.clear();
    }
    if found != wanted {
        return Err("every move_from item must name an existing top-level free function".into());
    }
    let mut parent = source.to_owned();
    for range in cuts.into_iter().rev() {
        parent.replace_range(range, "");
    }
    parent.push_str(&wiring);
    // Verify the generated syntax as well as the original, before any write.
    for candidate in [&parent, &child] {
        if crate::ast_outline::parse_rust(candidate)?
            .root_node()
            .has_error()
        {
            return Err("generated extraction did not parse; nothing was changed".into());
        }
    }
    Ok(Extracted {
        source: parent,
        child,
    })
}

// These can change meaning while the before/after compiler checks still pass.
const CONTEXT_SENSITIVE_MACROS: &[(&str, &str)] = &[
    ("file", "the source filename changes"),
    ("line", "the source line changes"),
    ("column", "the source column can change"),
    ("module_path", "the enclosing module changes"),
    ("include", "input paths depend on the source file"),
    ("include_str", "input paths depend on the source file"),
    ("include_bytes", "input paths depend on the source file"),
    ("macro_rules", "lexical expansion context may change"),
];

pub(super) fn validate_macro(name: &str, item: &str) -> Result<(), String> {
    let name = name.strip_prefix("r#").unwrap_or(name);
    if let Some((_, reason)) = CONTEXT_SENSITIVE_MACROS
        .iter()
        .find(|(blocked, _)| *blocked == name)
    {
        return Err(format!("{item}: `{name}!` cannot be moved: {reason}"));
    }
    Ok(())
}

fn validate_node(node: Node<'_>, source: &str, item: &str) -> Result<(), String> {
    match node.kind() {
        "macro_invocation" => {
            let callee = node.child_by_field_name("macro").unwrap();
            let name = callee.child_by_field_name("name").unwrap_or(callee);
            validate_macro(&source[name.byte_range()], item)?;
        }
        "macro_definition" => validate_macro("macro_rules", item)?,
        "token_tree" => {
            // Macro arguments are tokens, not Rust expressions. Inspect sibling
            // tokens (also in nested trees), never string contents or comments.
            let mut cursor = node.walk();
            let mut tokens = node
                .children(&mut cursor)
                .filter(|n| !n.is_extra())
                .peekable();
            while let Some(token) = tokens.next() {
                let spelling = &source[token.byte_range()];
                if matches!(spelling, "self" | "super")
                    && tokens.peek().is_some_and(|next| next.kind() == "::")
                {
                    tokens.next();
                    let target = tokens.peek().map_or("", |next| &source[next.byte_range()]);
                    return Err(format!(
                        "{item}: relative path `{spelling}::{target}` cannot be moved"
                    ));
                }
                if token.kind() == "identifier"
                    && tokens.peek().is_some_and(|next| next.kind() == "!")
                {
                    validate_macro(spelling, item)?;
                }
            }
        }
        "super" | "self"
            if node
                .parent()
                .is_none_or(|parent| parent.kind() != "token_tree") =>
        {
            let path = node.parent().unwrap_or(node);
            return Err(format!(
                "{item}: relative path `{}` cannot be moved",
                &source[path.byte_range()]
            ));
        }
        "attribute_item" => {
            let text = source[node.byte_range()]
                .trim_start_matches("#[")
                .trim_start();
            let name = text
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap_or("");
            if !matches!(
                name,
                "doc"
                    | "inline"
                    | "cold"
                    | "must_use"
                    | "allow"
                    | "warn"
                    | "deny"
                    | "forbid"
                    | "expect"
            ) {
                return Err(format!(
                    "{item}: attribute `{}` cannot be moved",
                    &source[node.byte_range()]
                ));
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        validate_node(child, source, item)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #3383: ordinary macros must reach the existing compiler/rollback gate.
    #[test]
    fn moves_format_macro() {
        let source = "fn greeting() -> String { format!(\"hello {}\", 42) }";
        let moved = extract(source, &["greeting".into()], "child")
            .unwrap_or_else(|error| panic!("format! must be movable: {error}"));
        assert!(moved.child.contains(source));
        assert!(moved.source.contains("use child::greeting;"));
    }

    #[test]
    fn moves_ordinary_qualified_and_nested_macros_verbatim() {
        for body in [
            "vec![1, 2, 3]",
            "matches!(Some(1), Some(_))",
            "tracing::debug!(\"message\")",
            "assert!(matches!(vec![1].first(), Some(_)))",
            "println!(\"x\")",
            "write!(out, \"{}\", 1)",
            "format!(\"super::x self::y include!()\")",
            "format!(r#\"line!() self::x\"#)",
            "vec![/* super::x file!() */ 1]",
        ] {
            let source = format!("/// Keep docs\n#[inline]\nfn example() {{ {body}; }}");
            let moved = extract(&source, &["example".into()], "child")
                .unwrap_or_else(|error| panic!("{body}: {error}"));
            assert!(moved
                .child
                .contains(&source.replace("fn example", "pub(super) fn example")));
        }
    }

    #[test]
    fn names_location_and_include_macros_even_inside_tokens() {
        for name in [
            "file",
            "line",
            "column",
            "module_path",
            "include",
            "include_str",
            "include_bytes",
        ] {
            for call in [
                format!("{name}!()"),
                format!("std::{name}!()"),
                format!("r#{name}!()"),
                format!("outer!(inner!(std::{name} /* comment */ !()))"),
                format!("outer!(r#{name}!())"),
                format!("#[doc = {name}!()]"),
            ] {
                let source = if call.starts_with("#") {
                    format!("{call} fn example() {{}}")
                } else {
                    format!("fn example() {{ {call}; }}")
                };
                let error = extract(&source, &["example".into()], "child")
                    .err()
                    .unwrap();
                assert!(
                    error.contains("example") && error.contains(&format!("{name}!")),
                    "{call}: {error}"
                );
            }
        }
    }

    #[test]
    fn names_relative_paths_in_code_and_macro_tokens() {
        for root in ["super", "self"] {
            for body in [
                format!("{root}::helper()"),
                format!("outer!({root}::helper())"),
                format!("outer!(inner!({root} /* comment */ :: helper()))"),
                format!("{root}::invoke!()"),
            ] {
                let source = format!("fn example() {{ {body}; }}");
                let error = extract(&source, &["example".into()], "child")
                    .err()
                    .unwrap();
                assert!(
                    error.contains("example") && error.contains(&format!("{root}::")),
                    "{body}: {error}"
                );
                assert!(
                    error.contains("helper") || error.contains("invoke"),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn names_macro_definitions_and_unsupported_attributes() {
        for (source, construct) in [
            (
                "fn example() { macro_rules! local { () => { 1 }; } }",
                "macro_rules!",
            ),
            (
                "fn example() { outer!(macro_rules! local { () => { 1 }; }); }",
                "macro_rules!",
            ),
            ("#[cfg(test)] fn example() {}", "#[cfg(test)]"),
            ("#[custom::attr] fn example() {}", "#[custom::attr]"),
            ("pub(in crate) fn example() {}", "pub(in crate)"),
        ] {
            let error = extract(source, &["example".into()], "child").err().unwrap();
            assert!(
                error.contains("example") && error.contains(construct),
                "{error}"
            );
        }
    }

    /// #2724: copy the full item, docs and attributes without model retyping.
    #[test]
    fn preserves_items_and_wires_visibility() {
        let source = "//! Parent docs\nconst N: u8 = 4;\n/// Exact docs\n#[inline]\nfn first() -> u8 { N }\n\npub fn second() -> u8 { first() }\n";
        let moved = extract(source, &["first".into(), "second".into()], "helpers").unwrap();
        assert!(moved
            .child
            .contains("/// Exact docs\n#[inline]\npub(super) fn first() -> u8 { N }"));
        assert!(moved.child.contains("pub fn second() -> u8 { first() }"));
        assert!(moved
            .source
            .starts_with("//! Parent docs\nconst N: u8 = 4;"));
        assert!(!moved.source.contains("fn first"));
        assert!(moved.source.contains("mod helpers;"));
        assert!(moved.source.contains("use helpers::first;"));
        assert!(moved.source.contains("pub use helpers::second;"));
    }

    /// #2724: full-file byte spans preserve CRLF, Unicode and block docs exactly.
    #[test]
    fn preserves_bytes_beyond_display_page_limit() {
        let padding = "// padding\n".repeat(30_000);
        let item = "/** café */\r\n#[must_use]\r\npub(crate) fn f() -> &'static str { \"λ\" }";
        // A non-function item separates unrelated leading comments from f.
        let source = format!("{padding}const UNUSED: u8 = 0;\n{item}\r\n");
        let moved = extract(&source, &["f".into()], "child").unwrap();
        assert!(moved.child.contains(item));
        assert_eq!(moved.source, format!("{padding}const UNUSED: u8 = 0;\n\r\n\nmod child;\n#[allow(unused_imports)]\npub(crate) use child::f;\n"));
    }

    /// #2724: ambiguous boundaries and context changes must fail before writes.
    #[test]
    fn refuses_ambiguous_or_context_sensitive_items() {
        for source in [
            "fn f() {} fn f() {}",
            "#[cfg(test)] fn f() {}",
            "#[custom] fn f() {}",
            "fn f() { include!(\"other.rs\"); }",
            "fn f() { super::g(); }",
            "fn f() { self::g(); }",
            "mod m { fn f() {} }",
            "pub(super) fn f() {}",
            "fn f() {",
            "struct f;",
        ] {
            assert!(extract(source, &["f".into()], "child").is_err(), "{source}");
        }
        assert!(extract("fn f() {}", &["f".into(), "f".into()], "child").is_err());
        assert!(extract("fn f() {}", &["f".into()], "self").is_err());
        assert!(extract("fn f() {} mod child;", &["f".into()], "child").is_err());
    }
}
