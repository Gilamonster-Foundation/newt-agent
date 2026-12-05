//! Whole named items moved into a child module by a program (#3383).
//!
//! A shepherd step that moves code is carried out here, not by a model: live,
//! a coder asked to move 273 lines retyped them, dropped a doc comment and
//! rewrote a function body, and the planner's line numbers cut two doc
//! comments in half. So items are addressed by name, and every byte of them
//! is copied.
//!
//! Unlike [`extract`](super::extract), nothing here builds the result. The
//! step's own gates judge it afterwards (copied, lost lines, its acceptance
//! command, its reviewer), so this takes every kind of item and rewrites only
//! what the move itself changes: visibility and relative paths, each to the
//! form that names the same thing one module deeper.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use tree_sitter::Node;

use super::extract::{validate_macro, Extracted};

/// Item kinds a name can select. An `impl` is selected by the type it is for.
const NAMED: &[&str] = &[
    "function_item",
    "struct_item",
    "enum_item",
    "union_item",
    "trait_item",
    "type_item",
    "const_item",
    "static_item",
];

type Edits = Vec<(Range<usize>, String)>;

/// What `visibility` becomes one module deeper, and what the parent re-exports
/// the item as: `(replacement for the modifier, the parent's `use` prefix)`.
/// A private item is visible to its module and everything under it, which is
/// exactly `pub(super)` from the child.
fn deeper(visibility: Option<&str>, item: &str) -> Result<(Option<String>, String), String> {
    let spelled = visibility.map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "));
    Ok(match spelled.as_deref() {
        None | Some("pub(self)") => (Some("pub(super)".into()), String::new()),
        Some("pub") => (None, "pub ".into()),
        Some("pub(crate)") => (None, "pub(crate) ".into()),
        Some("pub(super)") => (Some("pub(in super::super)".into()), "pub(super) ".into()),
        Some(other) if other.starts_with("pub(in crate") => (None, format!("{other} ")),
        Some(other) => {
            return Err(format!(
            "{item}: visibility `{other}` is relative to the module it is in and cannot be moved"
        ))
        }
    })
}

fn visibility<'a>(node: Node<'a>) -> Option<Node<'a>> {
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .find(|n| n.kind() == "visibility_modifier");
    found
}

/// Give `node` (an item, a field or a method) the visibility it needs in the
/// child. Returns the parent's `use` prefix for it.
fn widen(
    node: Node<'_>,
    source: &str,
    item: &str,
    edits: &mut Edits,
    handled: &mut BTreeSet<usize>,
) -> Result<String, String> {
    let modifier = visibility(node);
    let (replacement, prefix) = deeper(modifier.map(|m| &source[m.byte_range()]), item)?;
    match (modifier, replacement) {
        (Some(modifier), Some(text)) => {
            handled.insert(modifier.id());
            edits.push((modifier.byte_range(), text));
        }
        (Some(modifier), None) => {
            handled.insert(modifier.id());
        }
        (None, Some(text)) => {
            edits.push((node.start_byte()..node.start_byte(), format!("{text} ")));
        }
        (None, None) => {}
    }
    Ok(prefix)
}

/// The members of a moved item that were private to the parent module: the
/// fields of a struct or union, and what an inherent `impl` declares.
fn widen_members(
    node: Node<'_>,
    source: &str,
    item: &str,
    edits: &mut Edits,
    handled: &mut BTreeSet<usize>,
) -> Result<(), String> {
    let Some(body) = node.child_by_field_name("body") else {
        return Ok(());
    };
    match (node.kind(), body.kind()) {
        ("struct_item" | "union_item", "field_declaration_list") => {
            for field in body.named_children(&mut body.walk()) {
                if field.kind() == "field_declaration" {
                    widen(field, source, item, edits, handled)?;
                }
            }
        }
        ("struct_item", "ordered_field_declaration_list") => {
            // `struct Pair(A, pub B);`: a modifier belongs to the type after it.
            let mut cursor = body.walk();
            let mut modifier: Option<Node<'_>> = None;
            if cursor.goto_first_child() {
                loop {
                    let child = cursor.node();
                    if child.kind() == "visibility_modifier" {
                        modifier = Some(child);
                    } else if cursor.field_name() == Some("type") {
                        let (replacement, _) =
                            deeper(modifier.map(|m| &source[m.byte_range()]), item)?;
                        if let Some(modifier) = modifier.take() {
                            handled.insert(modifier.id());
                            if let Some(text) = replacement {
                                edits.push((modifier.byte_range(), text));
                            }
                        } else if let Some(text) = replacement {
                            edits
                                .push((child.start_byte()..child.start_byte(), format!("{text} ")));
                        }
                    }
                    if !cursor.goto_next_sibling() {
                        break;
                    }
                }
            }
        }
        ("impl_item", "declaration_list") if node.child_by_field_name("trait").is_none() => {
            for member in body.named_children(&mut body.walk()) {
                if matches!(member.kind(), "function_item" | "const_item" | "type_item") {
                    widen(member, source, item, edits, handled)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Everything else a move changes inside `node`: `super::x` is one module
/// further away. Refuses what cannot be carried: `self::` paths, macros whose
/// meaning depends on where they stand, and nested modules, whose own `super`
/// must not be touched.
fn rebase(
    node: Node<'_>,
    source: &str,
    item: &str,
    edits: &mut Edits,
    handled: &BTreeSet<usize>,
) -> Result<(), String> {
    let text = &source[node.byte_range()];
    match node.kind() {
        "mod_item" => return Err(format!("{item}: holds a nested module and cannot be moved")),
        "macro_definition" => validate_macro("macro_rules", item)?,
        "macro_invocation" => {
            if let Some(callee) = node.child_by_field_name("macro") {
                let name = callee.child_by_field_name("name").unwrap_or(callee);
                validate_macro(&source[name.byte_range()], item)?;
            }
        }
        "identifier"
            if node.next_sibling().is_some_and(|next| next.kind() == "!")
                && node.parent().is_some_and(|p| p.kind() == "token_tree") =>
        {
            validate_macro(text, item)?;
        }
        "visibility_modifier" => {
            if !handled.contains(&node.id()) && (text.contains("super") || text.contains("self")) {
                return Err(format!(
                    "{item}: visibility `{text}` is relative to the module it is in and cannot be moved"
                ));
            }
            return Ok(());
        }
        _ => {}
    }
    if node.child_count() == 0 {
        if text == "super" {
            edits.push((node.byte_range(), "super::super".into()));
        } else if text == "self" && node.next_sibling().is_some_and(|next| next.kind() == "::") {
            // `super::x` would name the same thing, but the line would no
            // longer hold the word it held, and the step's lost-line gate
            // would turn a correct move down.
            return Err(format!("{item}: a `self::` path cannot be moved"));
        }
        return Ok(());
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        rebase(child, source, item, edits, handled)?;
    }
    Ok(())
}

/// The type an `impl` is for, as a bare name: `Probe` for
/// `impl<T> fmt::Display for crate::net::Probe<T>`.
fn impl_name<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    let text = &source[node.child_by_field_name("type")?.byte_range()];
    let path = text.split('<').next()?.trim();
    let name = path.rsplit("::").next()?.trim();
    (!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .then_some(name)
}

/// Macros whose value depends on the file they stand in. A module that moves
/// into its own file keeps its module path, so only these change.
const FILE_BOUND: &[&str] = &[
    "include",
    "include_str",
    "include_bytes",
    "file",
    "line",
    "column",
];

/// The first [`FILE_BOUND`] macro called anywhere under `node`.
fn file_bound_macro<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    let text = &source[node.byte_range()];
    let called = match node.kind() {
        "macro_invocation" => node.child_by_field_name("macro").map(|callee| {
            let name = callee.child_by_field_name("name").unwrap_or(callee);
            &source[name.byte_range()]
        }),
        "identifier" if node.next_sibling().is_some_and(|next| next.kind() == "!") => Some(text),
        _ => None,
    };
    if let Some(name) = called.filter(|name| FILE_BOUND.contains(name)) {
        return Some(name);
    }
    let mut cursor = node.walk();
    let found = node
        .children(&mut cursor)
        .find_map(|child| file_bound_macro(child, source));
    found
}

/// The top-level inline module `name` of `root`, with the comments and
/// attributes above it.
fn inline_module<'a>(root: Node<'a>, source: &str, name: &str) -> Vec<(Vec<Node<'a>>, Node<'a>)> {
    let mut pending = Vec::new();
    let mut found = Vec::new();
    for node in root.named_children(&mut root.walk()) {
        if matches!(
            node.kind(),
            "attribute_item" | "line_comment" | "block_comment"
        ) {
            pending.push(node);
            continue;
        }
        let attached = std::mem::take(&mut pending);
        if node.kind() == "mod_item"
            && node.child_by_field_name("body").is_some()
            && node
                .child_by_field_name("name")
                .is_some_and(|n| &source[n.byte_range()] == name)
        {
            found.push((attached, node));
        }
    }
    found
}

/// An inline module moved into its own file: `mod tests { … }` becomes
/// `mod tests;` and what stood between the braces becomes the file. Nothing
/// inside changes: the module keeps its name and its place in the tree, so
/// every path in it means what it meant. `None` when `source` has no inline
/// module of that name.
///
/// The body is copied as it stands, indentation and all: the formatter the
/// step runs brings the code to the margin and leaves string literals alone.
fn extract_module(source: &str, root: Node<'_>, module: &str) -> Option<Result<Extracted, String>> {
    let found = inline_module(root, source, module);
    let (attached, node) = match found.as_slice() {
        [] => return None,
        [one] => one,
        _ => {
            return Some(Err(format!(
                "more than one inline module is named `{module}`"
            )))
        }
    };
    if attached
        .iter()
        .any(|a| source[a.byte_range()].trim_start().starts_with("#[path"))
    {
        return Some(Err(format!(
            "`{module}` carries a `#[path]` attribute, which already says where its file is"
        )));
    }
    if let Some(name) = file_bound_macro(*node, source) {
        return Some(Err(format!(
            "{module}: `{name}!` depends on the file it stands in and cannot be moved"
        )));
    }
    let (name, body) = (
        node.child_by_field_name("name")?,
        node.child_by_field_name("body")?,
    );
    let inner = &source[body.start_byte() + 1..body.end_byte() - 1];
    let mut child = inner
        .strip_prefix('\n')
        .unwrap_or(inner)
        .trim_end()
        .to_string();
    child.push('\n');
    let mut parent = source.to_owned();
    parent.replace_range(name.end_byte()..body.end_byte(), ";");
    for (label, candidate) in [("source", &parent), ("new file", &child)] {
        match crate::ast_outline::parse_rust(candidate) {
            Ok(tree) if !tree.root_node().has_error() => {}
            _ => {
                return Some(Err(format!(
                    "the {label} would not parse after the move; nothing was changed"
                )))
            }
        }
    }
    Some(Ok(Extracted {
        source: parent,
        child,
    }))
}

/// Move every top-level item named in `names` (and every `impl` for a type so
/// named) out of `source` into the text of a child module `module`. One name
/// that is `module` itself, where `source` holds an inline module of that
/// name, moves that module into its own file instead ([`extract_module`]).
///
/// # Errors
/// When a name selects nothing, or an item cannot be carried unchanged in
/// meaning. Nothing is produced then.
pub(crate) fn extract_items(
    source: &str,
    names: &[String],
    module: &str,
) -> Result<Extracted, String> {
    let wanted: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    if wanted.is_empty() {
        return Err("a move needs at least one item name".into());
    }
    let declaration = format!("mod {module};");
    if module.is_empty()
        || !module
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        || crate::ast_outline::parse_rust(&declaration)?
            .root_node()
            .has_error()
    {
        return Err(format!("`{module}` is not a plain Rust module name"));
    }
    let tree = crate::ast_outline::parse_rust(source)?;
    let root = tree.root_node();
    if root.has_error() {
        return Err("the source file does not parse as Rust".into());
    }
    if names.len() == 1 && names[0] == module {
        if let Some(moved) = extract_module(source, root, module) {
            return moved;
        }
    }
    // Named any other way, an inline module is not something this can move:
    // say how to name it, since the planner cannot guess the form.
    if let Some(inline) = wanted
        .iter()
        .find(|name| !inline_module(root, source, name).is_empty())
    {
        return Err(format!(
            "`{inline}` is an inline module: it moves into a file of its own name, alone, as \
             `MOVE <file> => {inline}: {inline}`"
        ));
    }
    let mut found = BTreeSet::new();
    let mut pending: Vec<Node<'_>> = Vec::new();
    let mut cuts: Vec<Range<usize>> = Vec::new();
    let mut child = String::from("#[allow(unused_imports)]\nuse super::*;\n");
    // The parent's `use` lines: plain ones grouped by visibility, and one line
    // each for an item under `#[cfg]`, which must carry the same condition.
    let mut plain: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    let mut conditional = String::new();
    for node in root.named_children(&mut root.walk()) {
        let text = &source[node.byte_range()];
        if node.kind() == "attribute_item"
            || matches!(node.kind(), "line_comment" | "block_comment")
                && !text.starts_with("//!")
                && !text.starts_with("/*!")
        {
            pending.push(node);
            continue;
        }
        let attached = std::mem::take(&mut pending);
        let declared = node
            .child_by_field_name("name")
            .map(|n| &source[n.byte_range()]);
        if declared == Some(module) {
            return Err(format!("the source already declares `{module}`"));
        }
        let name = match node.kind() {
            "impl_item" => impl_name(node, source),
            kind if NAMED.contains(&kind) => declared,
            _ => None,
        };
        let Some(name) = name.and_then(|name| wanted.get(name).copied()) else {
            continue;
        };
        found.insert(name);
        let (mut edits, mut handled) = (Edits::new(), BTreeSet::new());
        let prefix = if node.kind() == "impl_item" {
            None
        } else {
            Some(widen(node, source, name, &mut edits, &mut handled)?)
        };
        widen_members(node, source, name, &mut edits, &mut handled)?;
        for part in attached.iter().copied().chain([node]) {
            rebase(part, source, name, &mut edits, &handled)?;
        }
        let start = attached.first().map_or(node.start_byte(), Node::start_byte);
        let mut moved = source[start..node.end_byte()].to_owned();
        edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
        for (range, text) in edits {
            moved.replace_range(range.start - start..range.end - start, &text);
        }
        child.push('\n');
        child.push_str(&moved);
        child.push('\n');
        if let Some(prefix) = prefix {
            let conditions: String = attached
                .iter()
                .map(|a| source[a.byte_range()].trim())
                .filter(|a| a.starts_with("#[cfg("))
                .map(|a| format!("{a}\n"))
                .collect();
            if conditions.is_empty() {
                plain.entry(prefix).or_default().insert(name);
            } else {
                conditional.push_str(&format!(
                    "{conditions}#[allow(unused_imports)]\n{prefix}use {module}::{name};\n"
                ));
            }
        }
        cuts.push(start..node.end_byte());
    }
    let missing: Vec<String> = wanted
        .iter()
        .filter(|name| !found.contains(*name))
        .map(|name| format!("`{name}`"))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "no top-level item named {} (a function, type, trait, constant, static, or an \
             `impl` for a type of that name)",
            missing.join(", ")
        ));
    }
    let mut wiring = format!("mod {module};\n");
    for (prefix, names) in &plain {
        let names: Vec<&str> = names.iter().copied().collect();
        wiring.push_str(&format!(
            "#[allow(unused_imports)]\n{prefix}use {module}::{{{}}};\n",
            names.join(", ")
        ));
    }
    wiring.push_str(&conditional);
    // The wiring stands where the first moved item stood: after any
    // `macro_rules!` the moved code uses, and never after a test module.
    let mut parent = source.to_owned();
    for (index, range) in cuts.iter().enumerate().rev() {
        parent.replace_range(
            range.clone(),
            if index == 0 { wiring.trim_end() } else { "" },
        );
    }
    for (label, candidate) in [("source", &parent), ("new module", &child)] {
        if crate::ast_outline::parse_rust(candidate)?
            .root_node()
            .has_error()
        {
            return Err(format!(
                "the {label} would not parse after the move; nothing was changed"
            ));
        }
    }
    Ok(Extracted {
        source: parent,
        child,
    })
}

/// Every name a move can select at the top level of `source`.
fn top_level(source: &str) -> BTreeSet<String> {
    let Ok(tree) = crate::ast_outline::parse_rust(source) else {
        return BTreeSet::new();
    };
    let root = tree.root_node();
    let mut names = BTreeSet::new();
    for node in root.named_children(&mut root.walk()) {
        let inline = node.kind() == "mod_item" && node.child_by_field_name("body").is_some();
        let name = match node.kind() {
            "impl_item" => impl_name(node, source),
            kind if NAMED.contains(&kind) || inline => node
                .child_by_field_name("name")
                .map(|n| &source[n.byte_range()]),
            _ => None,
        };
        names.extend(name.map(str::to_string));
    }
    names
}

/// The one file of `files` (`(path, text)`) whose top level declares every
/// item in `names`, for a step that did not say which file it means. `None`
/// when no file declares any of them: the step lists something else.
///
/// # Errors
/// When the items are spread over files, or more than one file declares them
/// all. The step must then name its file.
pub(crate) fn holder(
    files: impl Iterator<Item = (String, String)>,
    names: &[String],
) -> Result<Option<String>, String> {
    let mut whole: Vec<String> = Vec::new();
    // The file that declares most of them, with the names it lacks.
    let mut best: Option<(usize, String, Vec<String>)> = None;
    for (path, text) in files {
        if !names.iter().any(|name| text.contains(name.as_str())) {
            continue;
        }
        let declared = top_level(&text);
        let missing: Vec<String> = names
            .iter()
            .filter(|name| !declared.contains(*name))
            .cloned()
            .collect();
        let held = names.len() - missing.len();
        if missing.is_empty() {
            whole.push(path);
        } else if held > best.as_ref().map_or(0, |(most, ..)| *most) {
            best = Some((held, path, missing));
        }
    }
    match (whole.as_slice(), best) {
        ([one], _) => Ok(Some(one.clone())),
        ([], None) => Ok(None),
        ([], Some((_, path, missing))) => Err(format!(
            "`{path}` declares some of these items but has no top-level item named {}",
            missing
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )),
        (several, _) => Err(format!(
            "more than one file declares these items ({}); name the file: \
             MOVE <file> => <module>: <items>",
            several.join(", ")
        )),
    }
}

/// [`holder`] over the Rust files of the checkout at `dir`, as git sees them.
///
/// # Errors
/// As [`holder`].
pub(crate) fn locate(dir: &Path, names: &[String]) -> Result<Option<String>, String> {
    let files = ignore::WalkBuilder::new(dir)
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "rs"))
        .filter_map(|entry| {
            let text = std::fs::read_to_string(entry.path()).ok()?;
            let path = entry.path().strip_prefix(dir).ok()?;
            Some((path.to_string_lossy().into_owned(), text))
        });
    holder(files, names)
}

/// Where Rust looks for the child module `module` of the file `source`: a
/// child of `a/b.rs` is `a/b/<module>.rs`, and a child of a `mod.rs`, a
/// `lib.rs` or a `main.rs` stands beside it.
fn child_of(source: &Path, module: &str) -> PathBuf {
    let home = match source.file_name().and_then(|name| name.to_str()) {
        Some("mod.rs" | "lib.rs" | "main.rs") => {
            source.parent().unwrap_or(Path::new("")).to_owned()
        }
        _ => source.with_extension(""),
    };
    home.join(format!("{module}.rs"))
}

/// Carry out [`extract_items`] on the files of the checkout at `dir`: `source`
/// (a path inside it) loses the items and a new child module file gains them.
/// Returns the new file's path, relative to `dir`.
///
/// # Errors
/// When the move is refused or a file could not be read or written. The
/// checkout is then as it was.
pub(crate) fn move_items(
    dir: &Path,
    source: &str,
    module: &str,
    names: &[String],
) -> Result<String, String> {
    let relative = Path::new(source);
    if relative.extension().is_none_or(|e| e != "rs")
        || relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!("`{source}` is not a Rust file inside the checkout"));
    }
    let io = |error: std::io::Error| format!("{source}: {error}");
    let (root, path) = (dir.canonicalize().map_err(io)?, dir.join(relative));
    if !path.canonicalize().map_err(io)?.starts_with(&root) {
        return Err(format!("`{source}` is not a file inside the checkout"));
    }
    let child = child_of(relative, module);
    let home = child.parent().unwrap_or(Path::new("")).to_owned();
    if dir.join(&child).exists() {
        return Err(format!("`{}` already exists", child.display()));
    }
    let before = std::fs::read_to_string(&path).map_err(io)?;
    let moved = extract_items(&before, names, module)?;
    std::fs::create_dir_all(dir.join(&home)).map_err(io)?;
    std::fs::write(dir.join(&child), moved.child).map_err(io)?;
    if let Err(error) = std::fs::write(&path, moved.source) {
        let _ = std::fs::remove_file(dir.join(&child));
        return Err(io(error));
    }
    Ok(child.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    /// #3383: a type moves with its docs, its fields and every `impl` for it,
    /// byte for byte, and each private part stays visible to the parent module.
    #[test]
    fn a_type_moves_with_its_impls_and_keeps_its_visibility() {
        let source = "\
//! Parent docs
use std::fmt;

const LIMIT: usize = 4;

/// A probe.
#[derive(Debug, Clone)]
pub struct Probe {
    /// Kept private.
    name: String,
    pub count: usize,
    pub(crate) limit: usize,
}

struct Pair(u8, pub u8);

impl Probe {
    /// Docs stay.
    fn new(name: &str) -> Self {
        Self { name: name.into(), count: 0, limit: LIMIT }
    }
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for Probe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, \"{}\", self.name)
    }
}

fn stays() -> Probe {
    Probe::new(\"x\")
}

#[cfg(test)]
mod tests;
";
        let moved = extract_items(source, &names(&["Probe", "Pair"]), "probe").unwrap();
        for kept in [
            "/// A probe.\n#[derive(Debug, Clone)]\npub struct Probe {",
            "    /// Kept private.\n    pub(super) name: String,\n    pub count: usize,\n    pub(crate) limit: usize,",
            "pub(super) struct Pair(pub(super) u8, pub u8);",
            "    /// Docs stay.\n    pub(super) fn new(name: &str) -> Self {",
            "    pub fn name(&self) -> &str {\n        &self.name\n    }",
            "impl fmt::Display for Probe {\n    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {",
        ] {
            assert!(moved.child.contains(kept), "{kept}\n---\n{}", moved.child);
        }
        assert!(moved
            .child
            .starts_with("#[allow(unused_imports)]\nuse super::*;\n"));
        // The wiring stands where the first item stood, before the test module.
        assert_eq!(
            moved.source,
            "\
//! Parent docs
use std::fmt;

const LIMIT: usize = 4;

mod probe;
#[allow(unused_imports)]
use probe::{Pair};
#[allow(unused_imports)]
pub use probe::{Probe};







fn stays() -> Probe {
    Probe::new(\"x\")
}

#[cfg(test)]
mod tests;
"
        );
    }

    /// #3383: every line a move removes from the source stands in the new
    /// module, so the shepherd's lost-line gate passes what this produces.
    #[test]
    fn no_line_is_lost() {
        let source = "/// Docs.\n#[inline]\npub(super) fn first() -> u8 {\n    super::other() + LIMIT\n}\n\nconst LIMIT: u8 = 1;\n";
        let moved = extract_items(source, &names(&["first"]), "child").unwrap();
        assert!(moved.child.contains(
            "/// Docs.\n#[inline]\npub(in super::super) fn first() -> u8 {\n    super::super::other() + LIMIT\n}"
        ));
        assert!(moved.source.contains("pub(super) use child::{first};"));
        assert!(moved.source.contains("const LIMIT: u8 = 1;"));
    }

    /// #3383: both halves of a `#[cfg]` pair move under one name, and each
    /// re-export carries its own condition.
    #[test]
    fn conditional_items_keep_their_condition_on_the_way_back() {
        let source =
            "#[cfg(unix)]\nfn home() -> u8 { 1 }\n#[cfg(not(unix))]\nfn home() -> u8 { 2 }\n";
        let moved = extract_items(source, &names(&["home"]), "os").unwrap();
        assert!(moved
            .child
            .contains("#[cfg(unix)]\npub(super) fn home() -> u8 { 1 }"));
        assert!(moved
            .child
            .contains("#[cfg(not(unix))]\npub(super) fn home() -> u8 { 2 }"));
        assert!(moved
            .source
            .contains("#[cfg(unix)]\n#[allow(unused_imports)]\nuse os::home;"));
        assert!(moved
            .source
            .contains("#[cfg(not(unix))]\n#[allow(unused_imports)]\nuse os::home;"));
    }

    /// #3383: a refusal names the item and changes nothing.
    #[test]
    fn refuses_what_cannot_be_carried() {
        for (source, item, why) in [
            ("fn f() {}", "g", "no top-level item named `g`"),
            ("fn f() { line!(); }", "f", "`line!`"),
            ("fn f() { mod inner {} }", "f", "nested module"),
            ("fn f() { self::g(); }", "f", "`self::` path"),
            ("fn f() { m!(self::g()); }", "f", "`self::` path"),
            ("pub(in super::x) fn f() {}", "f", "pub(in super::x)"),
            ("fn f() {} mod child;", "f", "already declares `child`"),
            ("fn f() {", "f", "does not parse"),
        ] {
            let error = extract_items(source, &names(&[item]), "child")
                .err()
                .unwrap_or_else(|| panic!("{source} must be refused"));
            assert!(error.contains(why), "{source}: {error}");
        }
        assert!(extract_items("fn f() {}", &names(&["f"]), "Not-A-Module").is_err());
    }

    /// #3383: twenty of the fifty-three files over 2,000 lines hold an inline
    /// test module, often half the file. It moves into its own file with
    /// nothing inside it changed: not a path, not a visibility, not a byte of
    /// a string literal.
    #[test]
    fn an_inline_module_moves_into_its_own_file_unchanged() {
        let source = "\
fn real() -> u8 { 1 }

/// Tests stay tests.
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    macro_rules! check { ($e:expr) => { assert!($e) }; }

    #[test]
    fn it_works() {
        let text = \"line one
    indented in a string\";
        check!(super::real() == 1 && !text.is_empty());
    }
}

fn after() {}
";
        let moved = extract_items(source, &names(&["tests"]), "tests").unwrap();
        assert_eq!(
            moved.source,
            "fn real() -> u8 { 1 }\n\n/// Tests stay tests.\n#[cfg(test)]\nmod tests;\n\nfn after() {}\n"
        );
        assert!(moved
            .child
            .starts_with("    #![allow(clippy::unwrap_used)]\n    use super::*;\n"));
        // Byte for byte: the string keeps its indentation, `super` its meaning.
        assert!(moved
            .child
            .contains("let text = \"line one\n    indented in a string\";"));
        assert!(moved
            .child
            .contains("check!(super::real() == 1 && !text.is_empty());"));
        assert!(moved.child.contains("macro_rules! check"));
        assert!(moved.child.ends_with("    }\n"));
    }

    /// #3383: an inline module is refused when moving it would change what it
    /// means, and when it is named in a way this cannot carry out.
    #[test]
    fn an_inline_module_is_refused_when_its_meaning_would_change() {
        for (source, items, module, why) in [
            (
                "mod tests { const T: &str = include_str!(\"fixture.txt\"); }",
                vec!["tests"],
                "tests",
                "`include_str!` depends on the file",
            ),
            (
                "#[path = \"elsewhere.rs\"] mod tests { fn t() {} }",
                vec!["tests"],
                "tests",
                "`#[path]` attribute",
            ),
            (
                "mod tests { fn t() {} } fn helper() {}",
                vec!["tests", "helper"],
                "tests",
                "is an inline module",
            ),
            (
                "mod tests { fn t() {} }",
                vec!["tests"],
                "unit_tests",
                "MOVE <file> => tests: tests",
            ),
            (
                "#[cfg(unix)] mod os { } #[cfg(windows)] mod os { }",
                vec!["os"],
                "os",
                "more than one inline module",
            ),
        ] {
            let error = extract_items(source, &names(&items), module)
                .err()
                .unwrap_or_else(|| panic!("{source} must be refused"));
            assert!(error.contains(why), "{source}: {error}");
        }
        // A module that is already a file is not an inline module.
        let error = extract_items("mod tests; fn f() {}", &names(&["tests"]), "tests")
            .err()
            .unwrap();
        assert!(error.contains("already declares `tests`"), "{error}");
    }

    /// #3383: a step that names no file means the one file that declares
    /// its items; anything less certain is said, not guessed.
    #[test]
    fn finds_the_file_a_step_did_not_name() {
        let files = || {
            [
                (
                    "src/probe.rs",
                    "struct Probe;\nimpl Probe {}\nfn send() {}\n",
                ),
                ("src/other.rs", "fn send() {}\nfn unrelated() { Probe; }\n"),
                ("src/twin.rs", "fn twin() {}\n"),
                ("src/twin2.rs", "fn twin() {}\n"),
            ]
            .into_iter()
            .map(|(path, text)| (path.to_string(), text.to_string()))
        };
        assert_eq!(
            holder(files(), &names(&["Probe", "send"])),
            Ok(Some("src/probe.rs".to_string()))
        );
        // Prose in the parentheses names nothing in the tree: not a move.
        assert_eq!(holder(files(), &names(&["pure", "no"])), Ok(None));
        let partial = holder(files(), &names(&["Probe", "send", "gone"])).unwrap_err();
        assert!(
            partial.contains("`src/probe.rs`") && partial.contains("`gone`"),
            "{partial}"
        );
        let twins = holder(files(), &names(&["twin"])).unwrap_err();
        assert!(twins.contains("name the file"), "{twins}");
    }

    /// #3383: the new file stands where the compiler looks for the module.
    #[test]
    fn the_child_stands_where_the_compiler_looks() {
        for (source, child) in [
            ("src/probe.rs", "src/probe/part.rs"),
            ("src/deep/mod.rs", "src/deep/part.rs"),
            ("src/lib.rs", "src/part.rs"),
            ("src/main.rs", "src/part.rs"),
        ] {
            assert_eq!(child_of(Path::new(source), "part"), Path::new(child));
        }
    }

    /// #3383: a path that leaves the checkout is refused before any file is read.
    #[test]
    fn refuses_a_source_outside_the_checkout() {
        for outside in ["../x.rs", "/etc/x.rs", "src/probe.txt"] {
            let error = move_items(Path::new("."), outside, "part", &names(&["a"])).unwrap_err();
            assert!(error.contains("inside the checkout"), "{outside}: {error}");
        }
    }
}
