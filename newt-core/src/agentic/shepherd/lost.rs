//! Telling a move from a loss (#3370).
//!
//! Asked to move a group of functions out of a large file, a coder deleted
//! the lines beside them too: a `#[cfg(test)] #[path = "..."] mod ..._tests;`
//! declaration went with the block and arrived nowhere. The acceptance
//! command passed (fewer tests still compile), the reviewer approved, and the
//! step landed with a test file no longer part of the build. So the harness
//! reads it from the change itself: a line a move step removes must be added
//! somewhere by the same change.
//!
//! Three things a move does change are allowed for: a visibility written in
//! front of a moved item, a line the formatter wraps again because of it, and
//! imports the source file no longer needs.

use std::collections::HashMap;

/// A line a change removes and adds nowhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lost {
    /// The file it was removed from.
    pub from: String,
    /// The line, trimmed.
    pub line: String,
}

/// Lines listed for the coder at most.
const SHOWN: usize = 12;

/// `line` without a leading visibility: `pub(super) fn f` is `fn f` moved.
fn bare(line: &str) -> &str {
    let line = line.trim();
    let Some(rest) = line.strip_prefix("pub") else {
        return line;
    };
    let rest = match rest.strip_prefix('(') {
        Some(scoped) => match scoped.split_once(')') {
            Some((_, rest)) => rest,
            None => return line,
        },
        None => rest,
    };
    // `pub` must have ended a word: `publish()` is not a visibility.
    if rest.starts_with(char::is_whitespace) {
        rest.trim_start()
    } else {
        line
    }
}

/// The names and numbers in `line`: what a wrapped line keeps of the line it
/// was.
fn words(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
}

/// The lines `diff` removes that it adds nowhere, in the order it removes
/// them. `diff` is a unified diff of one step's whole change.
pub(crate) fn lost(diff: &str) -> Vec<Lost> {
    let mut removed: Vec<(String, String)> = Vec::new();
    let mut added: Vec<String> = Vec::new();
    let (mut from, mut in_hunk, mut in_use) = (None::<String>, false, false);
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            from = rest
                .strip_prefix("a/")
                .and_then(|rest| rest.split_once(" b/"))
                .map(|(path, _)| path.to_string());
            (in_hunk, in_use) = (false, false);
        } else if line.starts_with("@@") {
            (in_hunk, in_use) = (true, false);
        } else if !in_hunk {
            // File headers: `--- a/x`, `+++ b/x`, `index ...`.
        } else if let Some(text) = line.strip_prefix('+') {
            added.push(bare(text).to_string());
        } else if let Some(text) = line.strip_prefix('-') {
            let text = bare(text);
            // An import the source no longer needs is not code that moved.
            // A braced import runs to the line that closes it.
            let import = in_use || text.starts_with("use ");
            if text.starts_with("use ") {
                in_use = !text.contains(';');
            } else if in_use && text.contains(';') {
                in_use = false;
            }
            if let (false, Some(from)) = (import, &from) {
                removed.push((from.clone(), text.to_string()));
            }
        } else {
            in_use = false;
        }
    }
    // Each added line answers for one removed line that reads the same.
    let mut left: HashMap<&str, usize> = HashMap::new();
    for line in &added {
        *left.entry(line.as_str()).or_default() += 1;
    }
    let mut unmatched = Vec::new();
    for (from, line) in &removed {
        match left.get_mut(line.as_str()) {
            Some(count) if *count > 0 => *count -= 1,
            _ => unmatched.push((from, line)),
        }
    }
    // A removed line the formatter wrapped again is added as other lines:
    // its words are all among the words of the added lines nothing matched.
    let mut spare: HashMap<&str, usize> = HashMap::new();
    for (line, count) in &left {
        for word in words(line) {
            *spare.entry(word).or_default() += count;
        }
    }
    unmatched
        .into_iter()
        .filter(|(_, line)| {
            let mut names = words(line).peekable();
            // A brace or a bare `)` says nothing by itself.
            names.peek().is_some()
                && !words(line).all(|word| match spare.get_mut(word) {
                    Some(count) if *count > 0 => {
                        *count -= 1;
                        true
                    }
                    _ => false,
                })
        })
        .map(|(from, line)| Lost {
            from: from.clone(),
            line: line.clone(),
        })
        .collect()
}

/// What a coder is told about lines its move lost.
pub(crate) fn reason(lost: &[Lost]) -> String {
    let mut listed = String::new();
    for Lost { from, line } in lost.iter().take(SHOWN) {
        listed.push_str(&format!("  {from}: {line}\n"));
    }
    if lost.len() > SHOWN {
        listed.push_str(&format!("  ... and {} more\n", lost.len() - SHOWN));
    }
    format!(
        "lines lost, not moved: this change removes {} line(s) and adds them nowhere.\n{listed}A \
         move takes only the code it names. Put each of these lines back where it was, or move \
         it with the code it belongs to. Touch no other line of the source file.",
        lost.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The live case: the block's neighbour, a test module declaration, was
    /// deleted with it and arrived nowhere.
    const DROPPED_TEST_MODULE: &str = "\
diff --git a/src/agentic/mod.rs b/src/agentic/mod.rs
--- a/src/agentic/mod.rs
+++ b/src/agentic/mod.rs
@@ -10,12 +10,4 @@
+mod execution_nudges;
+use execution_nudges::*;
-#[cfg(test)]
-#[path = \"mod_tests/exec_grounding_tests.rs\"]
-mod exec_grounding_tests;
-/// Whether the blocker looks unverified.
-fn looks_like_unverified_run_command_blocker(content: &str) -> bool {
-    content.contains(\"blocked\")
-}
 fn stays() {}
diff --git a/src/agentic/execution_nudges.rs b/src/agentic/execution_nudges.rs
new file mode 100644
--- /dev/null
+++ b/src/agentic/execution_nudges.rs
@@ -0,0 +1,6 @@
+use super::*;
+
+/// Whether the blocker looks unverified.
+pub(super) fn looks_like_unverified_run_command_blocker(content: &str) -> bool {
+    content.contains(\"blocked\")
+}
";

    #[test]
    fn a_dropped_test_module_declaration_is_lost() {
        let lost = lost(DROPPED_TEST_MODULE);
        let lines: Vec<&str> = lost.iter().map(|l| l.line.as_str()).collect();
        assert_eq!(
            lines,
            [
                "#[cfg(test)]",
                "#[path = \"mod_tests/exec_grounding_tests.rs\"]",
                "mod exec_grounding_tests;",
            ]
        );
        assert!(lost.iter().all(|l| l.from == "src/agentic/mod.rs"));
        let reason = reason(&lost);
        assert!(reason.contains("mod exec_grounding_tests;"), "{reason}");
        assert!(reason.contains("removes 3 line(s)"), "{reason}");
    }

    #[test]
    fn a_clean_move_with_a_new_visibility_loses_nothing() {
        let clean = DROPPED_TEST_MODULE
            .replace("-#[cfg(test)]\n", "")
            .replace("-#[path = \"mod_tests/exec_grounding_tests.rs\"]\n", "")
            .replace("-mod exec_grounding_tests;\n", "");
        assert_eq!(lost(&clean), []);
    }

    /// `pub(super)` makes a long signature wrap: the one removed line comes
    /// back as several, and that is still the same line.
    #[test]
    fn a_line_the_formatter_wrapped_again_is_not_lost() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,0 @@
-fn openai_chat_wire_messages(messages: &[Message], replay: bool) -> Vec<Value> {
-    Vec::new()
-}
diff --git a/src/wire.rs b/src/wire.rs
new file mode 100644
--- /dev/null
+++ b/src/wire.rs
@@ -0,0 +1,6 @@
+pub(super) fn openai_chat_wire_messages(
+    messages: &[Message],
+    replay: bool,
+) -> Vec<Value> {
+    Vec::new()
+}
";
        assert_eq!(lost(diff), []);
    }

    #[test]
    fn imports_the_source_no_longer_needs_are_not_lost() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,9 +1,1 @@
-use std::collections::HashMap;
-use crate::wire::{
-    Message,
-    Value,
-};
-fn gone_for_good() -> usize {
-    41
-}
 fn stays() {}
";
        let lost = lost(diff);
        let lines: Vec<&str> = lost.iter().map(|l| l.line.as_str()).collect();
        assert_eq!(lines, ["fn gone_for_good() -> usize {", "41"]);
    }

    /// Two copies removed and one added is one lost: lines are counted.
    #[test]
    fn a_line_is_matched_once() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,2 +1,0 @@
-#[cfg(test)]
-#[cfg(test)]
diff --git a/src/b.rs b/src/b.rs
--- a/src/b.rs
+++ b/src/b.rs
@@ -0,0 +1,1 @@
+#[cfg(test)]
";
        assert_eq!(lost(diff).len(), 1);
    }

    #[test]
    fn publish_is_not_a_visibility() {
        assert_eq!(bare("publish(x);"), "publish(x);");
        assert_eq!(bare("pub fn f()"), "fn f()");
        assert_eq!(
            bare("pub(in crate::a) const N: usize = 1;"),
            "const N: usize = 1;"
        );
    }
}
