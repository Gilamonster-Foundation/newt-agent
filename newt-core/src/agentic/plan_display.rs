//! The operator's view of a plan: newtui's checklist, one step per entry.
//!
//! The model still receives the `<plan>` block ([`super::plan_block`]). This is
//! only what the operator reads. Step text is model-authored, so every string
//! passes through `neutralize_for_display` before the widget lays it out.

use std::io::{self, Write};

use newtui::{checklist, checklist_height, ChecklistStep, StepState, WidgetOutput};

use super::display::{reply_cols, REPLY_MARKER, REPLY_MARKER_COLS};
use super::scheduled::{PlanSnapshot, StepStatus};
use super::{file_change_style, write_file_change_row};

/// What a command's leading `cd <workspace> &&` is shown as. The prefix is
/// model noise on every step, but the operator approves these commands, so a
/// `cd` anywhere else is shown in full and this one says what it was.
const WORKSPACE_CD: &str = "cd <workspace> && ";

/// A command as the operator reads it: control and bidi characters become
/// visible markers, and a `cd` into this workspace is named, not spelled.
fn command_text(command: &str, workspace: &str) -> String {
    let rest = command.strip_prefix(&format!("cd {workspace} && "));
    let shown = crate::notes_scan::neutralize_for_display(rest.unwrap_or(command));
    if rest.is_some() {
        format!("{WORKSPACE_CD}{shown}")
    } else {
        shown.into_owned()
    }
}

/// The plan as a checklist `width` columns wide, tall enough for every row.
#[must_use]
pub fn plan_checklist(plan: &PlanSnapshot, width: usize, workspace: &str) -> WidgetOutput {
    let texts: Vec<_> = plan
        .steps
        .iter()
        .map(|step| {
            (
                crate::notes_scan::neutralize_for_display(&step.description).into_owned(),
                // A finished step's command is history; the block hides it too.
                step.verify
                    .as_deref()
                    .filter(|_| step.status != StepStatus::Done)
                    .map(|command| command_text(command, workspace)),
                step.result
                    .as_deref()
                    .map(|result| crate::notes_scan::neutralize_for_display(result).into_owned()),
            )
        })
        .collect();
    let steps: Vec<_> = plan
        .steps
        .iter()
        .zip(&texts)
        .map(|(step, (text, verify, result))| {
            let state = match step.status {
                StepStatus::Todo => StepState::Todo,
                StepStatus::Active => StepState::Active,
                StepStatus::Done => StepState::Done,
            };
            let mut row = ChecklistStep::new(state, text);
            // The role the approval hands the step to (#3409 slice 1b).
            if let Some(role) = step
                .role
                .as_deref()
                .filter(|_| step.status != StepStatus::Done)
            {
                row = row.detail("role", role);
            }
            if let Some(verify) = verify {
                row = row.detail("verify", verify);
            }
            if let Some(result) = result {
                row = row.detail("result", result);
            }
            row
        })
        .collect();
    checklist("plan", &steps, width, checklist_height(&steps, width))
}

/// Print the plan after the reply marker, one checklist row per line.
///
/// `color` is the host's resolved policy: off, the rows are plain text.
///
/// # Errors
///
/// Returns the writer's error.
pub fn write_plan_checklist(
    writer: &mut impl Write,
    plan: &PlanSnapshot,
    cols: usize,
    workspace: &str,
    color: bool,
) -> io::Result<()> {
    if plan.steps.is_empty() {
        return Ok(());
    }
    let output = plan_checklist(plan, reply_cols(cols).max(1), workspace);
    for (index, line) in output.lines.iter().enumerate() {
        let lead = if index == 0 {
            REPLY_MARKER.to_string()
        } else {
            " ".repeat(REPLY_MARKER_COLS)
        };
        if color {
            let row: Vec<_> = std::iter::once(crossterm::style::StyledContent::new(
                Default::default(),
                lead,
            ))
            .chain(line.runs.iter().map(|run| {
                crossterm::style::StyledContent::new(file_change_style(run.tone), run.text.clone())
            }))
            .collect();
            write_file_change_row(writer, &row)?;
        } else {
            write!(writer, "{lead}{}", line.text())?;
        }
        writeln!(writer)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic::Step;

    fn plan() -> PlanSnapshot {
        let mut done = Step::new("Read the help module", StepStatus::Done);
        done.verify = Some("cd /ws && true".into());
        let mut active = Step::new(
            "Roll up the long list of dgx subcommands into a single line",
            StepStatus::Active,
        );
        active.verify = Some("cd /ws && grep -c dgx help.rs".into());
        let mut todo = Step::new("Check elsewhere", StepStatus::Todo);
        todo.verify = Some("cd /elsewhere && make".into());
        todo.role = Some("auditor".into());
        PlanSnapshot {
            steps: vec![done, active, todo],
            ..PlanSnapshot::default()
        }
    }

    fn rows(output: &WidgetOutput) -> Vec<String> {
        output
            .lines
            .iter()
            .map(|l| l.text().trim_end().into())
            .collect()
    }

    #[test]
    fn the_workspace_cd_is_named_and_any_other_is_spelled() {
        let rows = rows(&plan_checklist(&plan(), 60, "/ws"));
        assert_eq!(rows[0], "plan  \u{2588}\u{2592}\u{b7}  1/3");
        assert_eq!(rows[1], "\u{2713} 1. Read the help module");
        assert!(rows.contains(&"     verify cd <workspace> && grep -c dgx help.rs".to_string()));
        assert!(rows
            .iter()
            .any(|r| r.contains("verify cd /elsewhere && make")));
        // #3409 slice 1b: the approval shows the role a step runs as.
        assert!(rows.iter().any(|r| r.trim() == "role auditor"), "{rows:#?}");
        assert!(
            !rows.iter().any(|r| r.contains("true")),
            "a finished step's command is not shown: {rows:?}"
        );
    }

    #[test]
    fn model_text_cannot_smuggle_a_control_sequence_into_a_row() {
        let mut plan = plan();
        plan.steps[1].description = "evil\u{1b}[2J step".into();
        plan.steps[1].verify = Some("echo a\nrm b".into());
        let output = plan_checklist(&plan, 80, "/ws");
        let text = rows(&output).join("\n");
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(text.contains("<U+001B>"), "{text}");
        // A newline is not a hazard; it flows as a space inside a command.
        assert!(text.contains("echo a rm b"), "{text}");
    }

    #[test]
    fn plain_output_leads_with_the_reply_marker_and_hangs_the_rest() {
        let mut out = Vec::new();
        write_plan_checklist(&mut out, &plan(), 48, "/ws", false).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[0].starts_with(REPLY_MARKER), "{text}");
        assert!(lines[1..].iter().all(|l| l.starts_with("   ")), "{text}");
        assert!(!text.contains('\u{1b}'));
        assert!(lines.iter().all(|l| l.chars().count() <= 48), "{text}");
    }

    #[test]
    fn colored_output_styles_runs_and_an_empty_plan_prints_nothing() {
        let mut out = Vec::new();
        write_plan_checklist(&mut out, &plan(), 48, "/ws", true).unwrap();
        assert!(String::from_utf8(out).unwrap().contains('\u{1b}'));
        let mut out = Vec::new();
        write_plan_checklist(&mut out, &PlanSnapshot::default(), 48, "/ws", true).unwrap();
        assert!(out.is_empty());
    }
}
