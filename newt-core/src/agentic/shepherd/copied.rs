//! Telling a copy from a move (#3370).
//!
//! Asked to move code out of a large file, coders on small models wrote it
//! into a new file and left it where it was, in every live run that tried
//! (`+52 −0`, `+142 −0`). The step's acceptance command could not see it:
//! the new file was declared nowhere, so it was never built. Its reviewer
//! approved it. So the harness reads it from the change itself: code the
//! change adds that still stands, unchanged, in another file of the tree it
//! would land.

use std::collections::{HashMap, HashSet};

/// Code a change adds that still stands in another file of its tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Copied {
    /// The file the change adds the code to.
    pub into: String,
    /// The file it still stands in.
    pub from: String,
    /// Its first and last line in `from`.
    pub at: (usize, usize),
    /// How many of the lines the change adds still stand in `from`.
    pub lines: usize,
}

/// Words that make a step a move, after which what it moves must have left
/// where it was. English verbs, so a three-Cs candidate for role data.
const MOVE_WORDS: &[&str] = &[
    "move",
    "moves",
    "moved",
    "moving",
    "extract",
    "extracts",
    "extracted",
    "extracting",
    "relocate",
    "relocates",
    "split",
    "splits",
    "splitting",
];

/// Characters a line needs to say something. Copies are judged by such
/// lines only: a brace or `Ok(())` stands in every file.
const SUBSTANTIAL: usize = 12;
/// Fewest such lines a copy has.
const MIN_LINES: usize = 6;
/// The share of a run of added lines, in tenths, that must stand elsewhere.
const MIN_SHARE: usize = 6;
/// Lines searched for at most, so that the search is one bounded command.
const MAX_SEARCHED: usize = 400;

/// Whether `task` asks for code to be moved.
pub(crate) fn moves_code(task: &str) -> bool {
    task.split(|c: char| !c.is_alphanumeric())
        .any(|word| MOVE_WORDS.iter().any(|w| word.eq_ignore_ascii_case(w)))
}

/// What a unified diff adds and removes.
#[derive(Default)]
struct Read {
    /// Each run of added lines: its file, its substantial lines trimmed, and
    /// how many lines it has in all.
    runs: Vec<(String, Vec<String>, usize)>,
    /// Every line it removes, trimmed.
    removed: HashSet<String>,
    /// Every line it adds, trimmed, by file.
    added: HashMap<String, HashSet<String>>,
}

impl Read {
    fn of(diff: &str) -> Self {
        let mut read = Self::default();
        let (mut path, mut in_hunk) = (None::<String>, false);
        // The run of added lines being read: its substantial lines, and its
        // length in all.
        let mut run = (Vec::new(), 0);
        for line in diff.lines() {
            let header = !in_hunk && (line.starts_with("--- ") || line.starts_with("+++ "));
            if let Some(rest) = line.strip_prefix("diff --git ") {
                read.close(path.as_deref(), &mut run);
                path = rest.rsplit_once(" b/").map(|(_, path)| path.to_string());
                in_hunk = false;
            } else if header {
                // The new file's name; `/dev/null` for a deleted file, to
                // which nothing is added.
                if let Some(to) = line.strip_prefix("+++ ") {
                    path = to.strip_prefix("b/").map(str::to_string);
                }
            } else if line.starts_with("@@") {
                read.close(path.as_deref(), &mut run);
                in_hunk = true;
            } else if let Some(text) = line.strip_prefix('+') {
                let text = text.trim();
                run.1 += 1;
                if let Some(path) = &path {
                    read.added
                        .entry(path.clone())
                        .or_default()
                        .insert(text.to_string());
                }
                if text.chars().count() >= SUBSTANTIAL && text.chars().any(char::is_alphanumeric) {
                    run.0.push(text.to_string());
                }
            } else {
                read.close(path.as_deref(), &mut run);
                if let Some(text) = line.strip_prefix('-') {
                    read.removed.insert(text.trim().to_string());
                }
            }
        }
        read.close(path.as_deref(), &mut run);
        read
    }

    /// End the run being read, keeping it when it has a file and a line.
    fn close(&mut self, path: Option<&str>, run: &mut (Vec<String>, usize)) {
        let (lines, total) = std::mem::take(run);
        if let Some(path) = path.filter(|_| !lines.is_empty()) {
            self.runs.push((path.to_string(), lines, total));
        }
    }

    /// A run's lines that nothing the change removes matches: a line that
    /// was moved is removed where it was.
    fn kept<'a>(&self, lines: &'a [String]) -> Vec<&'a String> {
        lines
            .iter()
            .filter(|line| !self.removed.contains(*line))
            .collect()
    }
}

/// The lines to look for in the change's tree: what [`copies`] judges by.
pub(crate) fn searched(diff: &str) -> Vec<String> {
    let read = Read::of(diff);
    let mut seen = HashSet::new();
    read.runs
        .iter()
        .map(|(_, lines, _)| read.kept(lines))
        .filter(|kept| kept.len() >= MIN_LINES)
        .flatten()
        .filter(|line| seen.insert(*line))
        .take(MAX_SEARCHED)
        .cloned()
        .collect()
}

/// The copies in `diff`, given where its [`searched`] lines stand in the
/// tree it would land: `(path, line number, the line as it stands)`.
pub(crate) fn copies(diff: &str, found: &[(String, usize, String)]) -> Vec<Copied> {
    let read = Read::of(diff);
    // Where each line stands, by file, leaving out where the change put it.
    let mut stands: HashMap<&str, HashMap<&str, Vec<usize>>> = HashMap::new();
    for (path, number, text) in found {
        let text = text.trim();
        if read
            .added
            .get(path)
            .is_some_and(|added| added.contains(text))
        {
            continue;
        }
        stands
            .entry(path.as_str())
            .or_default()
            .entry(text)
            .or_default()
            .push(*number);
    }
    let mut copies: Vec<Copied> = Vec::new();
    for (into, lines, total) in &read.runs {
        let kept = read.kept(lines);
        if kept.len() < MIN_LINES {
            continue;
        }
        // The file holding most of the run; of two holding as much, the
        // first by name, so that the answer does not depend on map order.
        let mut best: Option<(usize, &str, usize, usize)> = None;
        for (&from, at) in &stands {
            if from == into.as_str() {
                continue;
            }
            if let Some((n, first, last)) = densest(&kept, at, total + 20) {
                if best.is_none_or(|(m, other, ..)| n > m || (n == m && from < other)) {
                    best = Some((n, from, first, last));
                }
            }
        }
        let Some((n, from, first, last)) = best else {
            continue;
        };
        if n >= MIN_LINES && n * 10 >= kept.len() * MIN_SHARE {
            let copy = Copied {
                into: into.clone(),
                from: from.to_string(),
                at: (first, last),
                lines: n,
            };
            match copies
                .iter_mut()
                .find(|c| c.into == copy.into && c.from == copy.from)
            {
                Some(c) => {
                    c.lines += copy.lines;
                    c.at = (c.at.0.min(copy.at.0), c.at.1.max(copy.at.1));
                }
                None => copies.push(copy),
            }
        }
    }
    copies
}

/// The stretch of `span` lines of one file holding the most of `lines`: how
/// many, and the first and last line number of those within it.
fn densest(
    lines: &[&String],
    at: &HashMap<&str, Vec<usize>>,
    span: usize,
) -> Option<(usize, usize, usize)> {
    let mut points: Vec<(usize, usize)> = lines
        .iter()
        .enumerate()
        .flat_map(|(which, line)| {
            at.get(line.as_str())
                .into_iter()
                .flatten()
                .map(move |&number| (number, which))
        })
        .collect();
    points.sort_unstable();
    let mut best: Option<(usize, usize, usize)> = None;
    for (start, &(first, _)) in points.iter().enumerate() {
        let (mut seen, mut last) = (HashSet::new(), first);
        for &(number, which) in points[start..]
            .iter()
            .take_while(|(n, _)| *n < first + span)
        {
            if seen.insert(which) {
                last = number;
            }
        }
        if best.is_none_or(|(n, ..)| seen.len() > n) {
            best = Some((seen.len(), first, last));
        }
    }
    best
}

fn listed(copies: &[Copied]) -> String {
    copies
        .iter()
        .map(|copy| {
            format!(
                "- `{}` repeats {} lines still in `{}` (lines {}–{})\n",
                copy.into, copy.lines, copy.from, copy.at.0, copy.at.1
            )
        })
        .collect()
}

/// What the coder is told when a move left its code where it was.
pub(crate) fn reason(copies: &[Copied]) -> String {
    format!(
        "copied, not moved: this change adds code that still stands where it was, and deletes \
         none of it.\n{}A move deletes the code from where it was. Delete it there, keep the one \
         copy, and make sure the new file is part of the build.",
        listed(copies)
    )
}

/// What a reviewer is shown of `copies`, for a step that does not say it
/// moves code.
pub(crate) fn evidence(copies: &[Copied]) -> String {
    format!(
        "\nThe harness found code this change adds that still stands, unchanged, elsewhere:\n{}\
         If the step moves code, that is a copy and not a move: answer continue, and say what is \
         still in its old place.\n",
        listed(copies)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eight lines of a function, as a file holds them.
    const BODY: [&str; 8] = [
        "/// Commit the narration of one tool round.",
        "pub(super) fn commit_tool_round_narration(text: &str) {",
        "    let trimmed = text.trim_end_matches('\\n');",
        "    if trimmed.is_empty() || trimmed.len() > LIMIT {",
        "        return;",
        "    }",
        "    let line = format!(\"{MARKER} {trimmed}\");",
        "    commit_line(&line, Role::Narration);",
    ];

    /// A diff that adds `lines` to the new file `into`.
    fn adds(into: &str, lines: &[&str]) -> String {
        let mut diff = format!(
            "diff --git a/{into} b/{into}\nnew file mode 100644\n--- /dev/null\n+++ b/{into}\n\
             @@ -0,0 +1,{} @@\n",
            lines.len()
        );
        for line in lines {
            diff.push_str(&format!("+{line}\n"));
        }
        diff
    }

    /// Where `lines` stand in `path`, from line `first`.
    fn standing(path: &str, first: usize, lines: &[&str]) -> Vec<(String, usize, String)> {
        lines
            .iter()
            .enumerate()
            .map(|(i, line)| (path.to_string(), first + i, (*line).to_string()))
            .collect()
    }

    #[test]
    fn a_step_that_moves_code_says_so() {
        for task in [
            "Move decode_chunk to chunk_decode.rs",
            "extract the narration helpers",
            "Split mod.rs into two files",
        ] {
            assert!(moves_code(task), "{task}");
        }
        for task in [
            "Add a test for decode_chunk",
            "Remove the dead helper",
            "movement",
        ] {
            assert!(!moves_code(task), "{task}");
        }
    }

    /// The live run: a new file repeats code that still stands in the file
    /// it was to leave, and nothing was deleted.
    #[test]
    fn code_added_that_still_stands_where_it_was_is_a_copy() {
        let diff = adds("src/reasoning_display.rs", &BODY);
        let searched = searched(&diff);
        assert!(
            searched.contains(&BODY[1].trim().to_string()),
            "{searched:?}"
        );
        // As a search of the tree finds them: where the change put them,
        // and where they still stand, indented as they are there.
        let mut found = standing("src/reasoning_display.rs", 1, &BODY);
        let indented: Vec<String> = BODY.iter().map(|line| format!("    {line}")).collect();
        let indented: Vec<&str> = indented.iter().map(String::as_str).collect();
        found.extend(standing("src/mod.rs", 14_520, &indented));
        let copies = copies(&diff, &found);
        assert_eq!(
            copies,
            [Copied {
                into: "src/reasoning_display.rs".into(),
                from: "src/mod.rs".into(),
                at: (14_520, 14_527),
                lines: 6,
            }]
        );
        let told = reason(&copies);
        assert!(told.starts_with("copied, not moved"), "{told}");
        assert!(told.contains("`src/mod.rs` (lines 14520–14527)"), "{told}");
    }

    /// A real move removes the code where it was, so nothing of it stands
    /// there and nothing is searched for.
    #[test]
    fn code_that_was_moved_is_not_a_copy() {
        let mut diff = adds("src/reasoning_display.rs", &BODY);
        diff.push_str("diff --git a/src/mod.rs b/src/mod.rs\n--- a/src/mod.rs\n+++ b/src/mod.rs\n@@ -1,8 +0,0 @@\n");
        for line in BODY {
            diff.push_str(&format!("-{line}\n"));
        }
        assert!(searched(&diff).is_empty());
        assert!(copies(&diff, &standing("src/other.rs", 1, &BODY)).is_empty());
    }

    /// New code that shares an idiom or two with another file is new code,
    /// and a short run is never judged.
    #[test]
    fn a_few_familiar_lines_are_not_a_copy() {
        let diff = adds("src/new.rs", &BODY);
        let found = standing("src/old.rs", 10, &BODY[..3]);
        assert!(copies(&diff, &found).is_empty());
        let short = adds("src/new.rs", &BODY[..4]);
        assert!(searched(&short).is_empty());
    }

    /// Lines the change added in two places are not standing anywhere yet.
    #[test]
    fn the_same_code_added_twice_is_not_a_copy_of_itself() {
        let mut diff = adds("src/a.rs", &BODY);
        diff.push_str(&adds("src/b.rs", &BODY));
        let mut found = standing("src/a.rs", 1, &BODY);
        found.extend(standing("src/b.rs", 1, &BODY));
        assert!(copies(&diff, &found).is_empty());
    }

    /// A file that holds the copied lines scattered far apart, and once in
    /// a run, is reported at the run.
    #[test]
    fn a_copy_is_placed_where_its_lines_stand_together() {
        let diff = adds("src/new.rs", &BODY);
        let mut found = standing("src/mod.rs", 500, &BODY);
        found.push(("src/mod.rs".into(), 9_000, BODY[1].into()));
        let copies = copies(&diff, &found);
        assert_eq!(copies[0].at, (500, 507), "{copies:?}");
    }
}
