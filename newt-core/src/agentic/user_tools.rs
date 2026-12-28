//! User tools for one brief (#2955). Read immutable snapshots once. The
//! operator chooses the templates and only the session can supply authority.
//! Tool output always crosses the same untrusted-text boundary as file reads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use content_addressable::{ContentAddressable, ContentId};
use newt_policy::caveats::{Caveats, CaveatsExt, CountBound, Scope};
use newt_skills::{SkillScope, UserTool, UserToolSource, TOOL_FILE_LIMIT};
use serde::Serialize;
use serde_json::{json, Value};

use self::run::Program;
use super::tools::ExposureSettings;
use crate::ExecOutcome;

mod arguments;
mod protocol;
mod reads;
mod run;
pub(super) mod specialist;

#[cfg(test)]
mod tests;

const SPAWN: &str = "spawn_agent";
const PREFIX: &str = "user_";

/// Operator settings can name a tool before it is installed or reviewed.
/// This checks spelling only. The session still decides which tools to offer.
pub fn is_user_tool_name(name: &str) -> bool {
    name == SPAWN
        || name
            .strip_prefix(PREFIX)
            .is_some_and(|slug| UserTool::validate_name(slug).is_ok())
}

pub(super) fn handles(name: &str) -> bool {
    name == SPAWN || (name.starts_with(PREFIX) && !name.contains("__"))
}

const UNAVAILABLE: &str = "Tool not available under this brief.";

#[derive(Clone, PartialEq, Eq, Serialize)]
struct Source {
    document: String,
    entrypoint: String,
    runner: String,
}

impl ContentAddressable for Source {
    fn canonical_form(&self) -> Result<Vec<u8>, content_addressable::ContentError> {
        content_addressable::canonical::to_canonical_dagcbor(self)
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Tool {
    name: String,
    description: String,
    schema: Value,
    grant: Caveats,
    reads: reads::Reads,
    program: Program,
    source: Source,
    id: ContentId,
}

fn only(scope: &SkillScope) -> Result<&BTreeSet<String>, String> {
    match scope {
        SkillScope::Only(values) => Ok(values),
        SkillScope::All => Err("an explicit tool grant is required".into()),
    }
}

/// The requested name and the operator's original target must both
/// authorize this object. Recheck the binding on stale calls as well.
fn permits_read(path: &Path, grant: &Caveats) -> bool {
    let Some(name) = path.to_str() else {
        return false;
    };
    grant.permits_fs_read(name)
        && crate::launch_authority::LaunchFsBindings::current()
            .for_spawn(grant.clone())
            .permits_fs_read(name)
        && path.canonicalize().is_ok_and(|current| current == path)
}

fn read_path(root: &Path, relative: &str, grant: &Caveats) -> Result<PathBuf, String> {
    let path = if relative == "." {
        root.to_owned()
    } else if super::selected_target::valid_path(relative) {
        root.join(relative)
    } else {
        return Err("tools need workspace-relative paths".into());
    };
    if !permits_read(&path, grant) {
        return Err("the brief does not authorize that read".into());
    }
    Ok(path)
}

impl Tool {
    fn bind(
        snapshot: UserToolSource,
        program: Program,
        root: &Path,
        session: &Caveats,
    ) -> Result<Self, String> {
        let spec = UserTool::parse(&snapshot.document).map_err(|_| "invalid TOOL.md")?;
        let declared = &spec.caveats;
        let exec = only(&declared.exec)?;
        if !only(&declared.net)?.is_empty()
            || !only(&declared.fs_write)?.is_empty()
            || exec.len() != 1
            || !exec.contains(program.name())
            || snapshot.runner.trim().is_empty()
            || snapshot.runner.len() > TOOL_FILE_LIMIT
        {
            return Err(
                "tools must use one supported interpreter, without writes or network".into(),
            );
        }
        let mut grant = program.grant(session)?;
        let paths = only(&declared.fs_read)?;
        let mut roots = Vec::new();
        let mut files = Vec::new();
        let mut directories = Vec::new();
        for name in paths {
            let path = read_path(root, name, session)?;
            if path.is_file() {
                files.push(name.clone());
            } else if path.is_dir() {
                directories.push(name.clone());
            } else {
                return Err("expected a file or directory read grant".into());
            }
            roots.push(path.to_str().ok_or("invalid read path")?.to_owned());
        }
        grant.fs_read = Scope::only(roots);
        let params = serde_json::to_value(spec.parameters).map_err(|_| "invalid schema")?;
        let schema = protocol::parameters(params, files, &directories)?;
        let source = Source {
            document: snapshot.document,
            entrypoint: snapshot.entrypoint,
            runner: snapshot.runner,
        };
        let id = source.content_id().map_err(|_| "cannot pin this tool")?;
        Ok(Self {
            name: format!("{PREFIX}{}", spec.name),
            description: spec.description,
            schema,
            reads: reads::Reads::bind(root, &grant)?,
            grant,
            program,
            source,
            id,
        })
    }

    fn permitted(&self, session: &Caveats, floor: Option<&Scope<String>>) -> bool {
        self.program.permitted(session, floor)
            && self.reads.still_present()
            && self
                .grant
                .valid_for_generation
                .leq(&session.valid_for_generation)
            && matches!(&self.grant.fs_read, Scope::Only(paths) if paths.iter().all(|path|
                permits_read(Path::new(path), session)))
    }

    fn validate(&self, args: &Value) -> bool {
        serde_json::to_vec(args).is_ok_and(|bytes| bytes.len() <= TOOL_FILE_LIMIT)
            && arguments::accepts(&self.schema, args)
    }

    fn definition(&self) -> Value {
        json!({"type":"function", "function":{
            "name":self.name, "description":self.description, "parameters":self.schema
        }})
    }
}

/// The frozen tool snapshots visible to a single operator session or sheep.
/// Raw source and model arguments never appear in debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct UserTools {
    workspace: PathBuf,
    tools: BTreeMap<String, Tool>,
    specialist: Option<Program>,
}

impl std::fmt::Debug for UserTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserTools")
            .field("names", &self.tools.keys())
            .field("specialist", &self.specialist.is_some())
            .finish()
    }
}

impl UserTools {
    fn bundle(root: &Path, tools: impl IntoIterator<Item = Tool>) -> Result<Self, String> {
        let mut bound = BTreeMap::new();
        for tool in tools {
            if bound.insert(tool.name.clone(), tool).is_some() {
                return Err("duplicate tool name".into());
            }
        }
        Ok(Self {
            workspace: root.to_owned(),
            tools: bound,
            specialist: None,
        })
    }

    /// Names, immutable source identities, visible schemas and granted scopes
    /// for the shepherd's content-addressed loadout.
    pub fn entries(&self) -> impl Iterator<Item = (&str, &ContentId, &Value, &Caveats)> {
        self.tools
            .values()
            .map(|tool| (tool.name.as_str(), &tool.id, &tool.schema, &tool.grant))
    }

    fn load(
        operator_root: Option<&Path>,
        workspace: &Path,
        session: &Caveats,
        reviewed: bool,
    ) -> Option<Self> {
        if !crate::confined_exec::kernel_fs_fence_available() {
            return None;
        }
        let root = workspace.canonicalize().ok()?;
        let python = Program::python(&root);
        let shell = Program::shell(&root);
        let sources = operator_root
            .filter(|p| p.is_absolute() && p.symlink_metadata().is_ok_and(|m| m.is_dir()))
            .and_then(|p| p.canonicalize().ok())
            .filter(|dir| {
                !dir.starts_with(&root)
                    && dir.to_str().is_some_and(|p| !session.permits_fs_write(p))
                    && matches!(&session.fs_write, Scope::Only(paths) if paths.iter().all(|path| {
                        let target = newt_policy::caveats::canonical_grant_root(path);
                        !Path::new(&target).starts_with(dir)
                    }))
            })
            .map(|dir| newt_skills::discover_user_tools(&dir))
            .unwrap_or_default();
        let mut catalog = Self::bundle(
            &root,
            sources.into_iter().filter_map(|source| {
                let program = Program::select(&source, python.as_ref(), shell.as_ref())?;
                Tool::bind(source, program.clone(), &root, session).ok()
            }),
        )
        .ok()?;
        catalog.specialist = python.filter(|program| {
            reviewed && program.permitted(session, None) && session.fs_read != Scope::none()
        });
        (!catalog.tools.is_empty() || catalog.specialist.is_some()).then_some(catalog)
    }

    pub(crate) fn extend(&self, list: &mut Value) {
        let Some(defs) = list.as_array_mut() else {
            return;
        };
        defs.extend(self.tools.values().map(Tool::definition));
        if self.specialist.is_some() {
            defs.push(specialist::definition());
        }
    }

    pub(crate) async fn dispatch(
        &self,
        name: &str,
        args: &Value,
        workspace: &str,
        session: &Caveats,
        floor: Option<&Scope<String>>,
        policy: &super::tools::HiddenTools,
    ) -> (String, ExecOutcome) {
        let denied = || (UNAVAILABLE.into(), ExecOutcome::Denied);
        if policy.is_operator_hidden(name)
            || !Path::new(workspace)
                .canonicalize()
                .is_ok_and(|path| path == self.workspace)
        {
            return denied();
        }
        if name == SPAWN {
            let Some(program) = self
                .specialist
                .as_ref()
                .filter(|p| p.permitted(session, floor))
            else {
                return denied();
            };
            return specialist::dispatch(program, &self.workspace, args, session, policy).await;
        }
        let Some(tool) = self
            .tools
            .get(name)
            .filter(|tool| tool.permitted(session, floor))
        else {
            return denied();
        };
        if !tool.validate(args) {
            return ("error: invalid tool arguments".into(), ExecOutcome::Denied);
        }
        run::invoke(tool, &self.workspace, args).await
    }
}

impl ExposureSettings {
    /// #2955. Metrics follow the turn's bound names, even when the schema
    /// budget defers a tool. A prefix alone does not establish a binding.
    pub(super) fn is_bound_user_tool(&self, name: &str) -> bool {
        self.user_tools.as_ref().is_some_and(|catalog| {
            (catalog.tools.contains_key(name) || (name == SPAWN && catalog.specialist.is_some()))
                && self.operator_visible(name)
        })
    }

    /// Load only the operator's tools. A checkout cannot opt itself into
    /// executing code, and ordinary members never inherit this catalog.
    #[must_use]
    pub fn with_operator_tools(
        mut self,
        workspace: &str,
        session: &Caveats,
        may_delegate: bool,
    ) -> Self {
        self.user_tools = None;
        if self.member_grant.is_some() || self.member_writes.is_some() {
            return self;
        }
        let reviewed = match std::env::var("NEWT_USER_TOOLS").as_deref() {
            Ok("installed") => false,
            Ok("reviewed") => may_delegate && self.operator_visible(SPAWN),
            _ => return self,
        };
        let root = crate::config::Config::user_config_dir().map(|dir| dir.join("tools"));
        if let Some(mut catalog) =
            UserTools::load(root.as_deref(), Path::new(workspace), session, reviewed)
        {
            catalog.tools.retain(|name, _| self.operator_visible(name));
            self.user_tools = Some(Arc::new(catalog));
        }
        self
    }

    pub(crate) fn add_user_tools(&self, list: &mut Value) {
        if let Some(tools) = &self.user_tools {
            tools.extend(list);
        }
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 22:58 EST | Date: 2026-12-27
