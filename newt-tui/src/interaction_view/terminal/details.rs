//! Bind the local evidence to literal, independently folding NewtUI sections.
use super::{CommandReview, SurfaceInteraction};
use crate::reading::Section;

pub(super) fn sections(offer: &SurfaceInteraction) -> Vec<Section> {
    if let Some(plan) = &offer.pending_plan {
        return vec![Section {
            id: "plan",
            title: format!(
                "Plan · {} {}",
                plan.len(),
                if plan.len() == 1 { "step" } else { "steps" }
            ),
            key: 2,
            open: true,
            lines: plan.clone(),
        }];
    }
    let (command, cwd, output) = match (&offer.pending_command, &offer.command_review) {
        (Some(call), _) => (&call.command, &call.cwd, Some(&call.output)),
        (_, Some(CommandReview::Script(script))) => (&script.command, &script.cwd, None),
        _ => return Vec::new(),
    };
    let mut lines: Vec<_> = command.split('\n').map(str::to_owned).collect();
    if !cwd.is_empty() && !matches!(offer.command_review, Some(CommandReview::Script(_))) {
        lines.push(format!("Working directory  {cwd}"));
    }
    let mut sections = vec![Section {
        id: "command",
        title: "Command".into(),
        key: 2,
        open: true,
        lines: lines.into(),
    }];
    if let Some(output) = output.filter(|lines| !lines.is_empty()) {
        sections.push(Section {
            id: "output",
            title: format!(
                "Previous output · {} {}",
                output.len(),
                if output.len() == 1 { "line" } else { "lines" }
            ),
            key: 3,
            open: false,
            lines: output.clone(),
        });
    }
    sections
}
