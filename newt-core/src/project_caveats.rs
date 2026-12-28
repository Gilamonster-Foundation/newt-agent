//! A session choice and the immutable project scope for one request (#2960).
//! The selection can only subtract tools and file access. A project phase
//! still requires the ordinary build approval and runs under its own fence.
use crate::{tooling::Phase, Caveats, Scope};
use content_addressable::{ContentAddressable, ContentId};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The build gate in a lifecycle table is named check. Setup, format and
/// clean are deliberately outside this preset.
const PHASES: [Phase; 3] = [Phase::Check, Phase::Test, Phase::Lint];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Selection {
    read: bool,
    write: bool,
    web: bool,
    phases: [bool; 3],
}

impl Selection {
    pub const DEVELOPER: Self = Self {
        read: true,
        write: true,
        web: false,
        phases: [true; 3],
    };
    pub const REVIEW: Self = Self {
        read: true,
        write: false,
        web: false,
        phases: [false; 3],
    };
    pub const CONTROLS: [&'static str; 6] = ["read", "write", "check", "test", "lint", "web"];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::DEVELOPER => "developer",
            Self::REVIEW => "review",
            _ => "custom",
        }
    }

    #[must_use]
    pub fn enabled(self, key: &str) -> bool {
        match key {
            "read" => self.read,
            "write" => self.write,
            "web" => self.web,
            other => PHASES
                .iter()
                .position(|p| p.as_str() == other)
                .is_some_and(|i| self.phases[i]),
        }
    }

    /// Closing a prerequisite also turns off every dependent action.
    /// Opening it again does not silently reinstate any of them.
    pub fn set(&mut self, key: &str, on: bool) -> Result<(), &'static str> {
        match key {
            "read" => {
                self.read = on;
                if !on {
                    self.write = false;
                    self.phases.fill(false);
                }
            }
            "write" => {
                if on && !self.read {
                    return Err("Enable project reads before writes.");
                }
                self.write = on;
                if !on {
                    self.phases.fill(false);
                }
            }
            "web" => self.web = on,
            other => {
                let i = PHASES
                    .iter()
                    .position(|p| p.as_str() == other)
                    .ok_or("Choose read, write, check, test, lint or web.")?;
                if on && !self.write {
                    return Err("Enable project writes before running project checks.");
                }
                self.phases[i] = on;
            }
        }
        Ok(())
    }

    /// Freeze the project's configured commands once, before constructing
    /// the request. A status update or call cannot select a different script.
    #[must_use]
    pub fn bind(self, workspace: &Path, config: &crate::Config) -> ProjectCaveats {
        self.bind_with(workspace, |phase| {
            config
                .lifecycle
                .as_ref()
                .and_then(|table| table.get(phase))
                .map_or_else(
                    || crate::tooling::resolved_phase_commands(workspace, phase),
                    |cmd| vec![cmd.to_owned()],
                )
        })
    }

    fn bind_with(self, workspace: &Path, resolve: impl Fn(Phase) -> Vec<String>) -> ProjectCaveats {
        let root = workspace.canonicalize().ok();
        let commands = PHASES
            .into_iter()
            .filter(|phase| root.is_some() && self.enabled(phase.as_str()))
            .filter_map(|phase| {
                let commands = resolve(phase);
                (!commands.is_empty() && commands.iter().all(|c| !c.trim().is_empty()))
                    .then(|| (phase.as_str().to_owned(), commands))
            })
            .collect();
        ProjectCaveats {
            selection: self,
            root,
            commands,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProjectCaveats {
    selection: Selection,
    root: Option<PathBuf>,
    commands: BTreeMap<String, Vec<String>>,
}

impl ContentAddressable for ProjectCaveats {
    fn canonical_form(&self) -> Result<Vec<u8>, content_addressable::ContentError> {
        content_addressable::canonical::to_canonical_dagcbor(self)
    }
}

impl ProjectCaveats {
    pub fn id(&self) -> Result<ContentId, String> {
        self.content_id().map_err(|e| e.to_string())
    }

    #[must_use]
    pub fn phases(&self) -> Vec<&str> {
        self.commands.keys().map(String::as_str).collect()
    }

    #[must_use]
    pub fn selection(&self) -> Selection {
        self.selection
    }

    pub(crate) fn permits_tool(&self, name: &str) -> bool {
        match name {
            "request_user_input" | "tool_search" | "get_context_remaining" => true,
            "web_fetch" => self.selection.web,
            "read_file" | "list_dir" | "find" | "grep" => {
                self.root.is_some() && self.selection.read
            }
            "write_file" | "edit_file" | "delete_file" => {
                self.root.is_some() && self.selection.write
            }
            "lifecycle" => !self.commands.is_empty(),
            _ => false,
        }
    }

    /// Keep narrower delegated roots intact. Never turn a single-file
    /// grant into a directory grant.
    pub fn clamp(&self, mut c: Caveats) -> Caveats {
        let scope = |held: &Scope<String>, enabled: bool| {
            let Some(root) = self.root.as_ref().filter(|_| enabled) else {
                return Scope::none();
            };
            let Some(path) = root.to_str() else {
                return Scope::none();
            };
            if newt_policy::caveats::permits_path(held, path) {
                return Scope::only([path.to_owned()]);
            }
            match held {
                Scope::Only(paths) => Scope::only(
                    paths
                        .iter()
                        .filter(|p| {
                            let path = Path::new(p);
                            path.starts_with(root)
                                && path.canonicalize().is_ok_and(|v| v.starts_with(root))
                        })
                        .cloned(),
                ),
                Scope::All => Scope::none(),
            }
        };
        c.fs_read = scope(&c.fs_read, self.selection.read);
        c.fs_write = scope(&c.fs_write, self.selection.write);
        c.exec = Scope::none();
        if !self.selection.web {
            c.net = Scope::none();
        }
        c
    }

    /// Module extraction starts its own compiler. A preset only delegates
    /// the lifecycle commands that were displayed to the operator.
    pub(crate) fn permits_arguments(&self, name: &str, args: &serde_json::Value) -> bool {
        self.permits_tool(name) && (name != "write_file" || args.get("move_from").is_none())
    }

    pub(crate) fn shape(&self, schema: &mut serde_json::Value) {
        if schema["function"]["name"] == "write_file" {
            let function = &mut schema["function"];
            if let Some(fields) = function["parameters"]["properties"].as_object_mut() {
                fields.remove("move_from");
                if let Some(content) = fields.get_mut("content") {
                    content["description"] =
                        "File contents, or a header before copied lines if using copy_from.".into();
                }
                function["parameters"]["additionalProperties"] = false.into();
                function["description"] =
                    "Write a project file with the supplied contents or copied lines.".into();
            }
            return;
        }
        if schema["function"]["name"] != "lifecycle" {
            return;
        }
        schema["function"]["description"] = concat!(
            "Run a configured project check. The project chooses the command and directory. ",
            "List a phase to see its command."
        )
        .into();
        schema["function"]["parameters"] = serde_json::json!({
            "type":"object","additionalProperties":false,
            "properties":{
                "phase":{"type":"string","enum":self.phases()},
                "action":{"type":"string","enum":["run","list","build"]}
            },
            "required":["phase"]
        });
    }

    /// Bind the root and the command list to the same review as the schema.
    /// Reject extra arguments even from an older request's tool history.
    pub(crate) fn commands(&self, workspace: &str, args: &serde_json::Value) -> Option<&[String]> {
        let fields = args.as_object()?;
        if fields
            .keys()
            .any(|key| !matches!(key.as_str(), "action" | "phase"))
            || self.root.as_ref()? != &Path::new(workspace).canonicalize().ok()?
            || fields
                .get("action")
                .is_some_and(|v| !matches!(v.as_str(), Some("run" | "build" | "list")))
        {
            return None;
        }
        self.commands
            .get(fields.get("phase")?.as_str()?)
            .map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 23:42 EST | Date: 2026-12-27
