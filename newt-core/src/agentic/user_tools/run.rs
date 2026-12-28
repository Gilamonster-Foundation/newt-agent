//! Only the broker chooses the absolute interpreter and argv. The child has
//! piped stdio, no environment, no network and no writes. Code and arguments
//! travel on stdin, and the runner is always the original reviewed snapshot.

use super::*;
use crate::confined_exec::{ConstrainedExecutor, ExecOrigin, ExecRequest};
use newt_policy::caveats::ScopeExt;
use std::time::Duration;

const PACK: &str = include_str!("pack.py");
const LAUNCH: &str = include_str!("launcher.py");
const MAX_PACK: usize = 256 * 1024;
const ISOLATED: [&str; 6] = ["-I", "-B", "-S", "-X", "utf8", "-c"];

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Program {
    Python(PathBuf),
    Shell(PathBuf),
}

impl Program {
    pub(super) fn python(workspace: &Path) -> Option<Self> {
        // Use the system interpreter, never a checkout's .venv or PATH.
        newt_policy::tool_filter::python_floor()?;
        let executable = Path::new("/usr/bin/python3").canonicalize().ok()?;
        (!executable.starts_with(workspace) && executable.is_file())
            .then_some(Self::Python(executable))
    }

    pub(super) fn shell(workspace: &Path) -> Option<Self> {
        // Only the shipped CLI contains the restricted sh interpreter.
        // Never fall back to a host shell or a helper found on PATH.
        newt_policy::tool_filter::python_floor()?;
        let executable = std::env::current_exe().ok()?.canonicalize().ok()?;
        (!executable.starts_with(workspace) && executable.file_name()?.to_str()? == "newt")
            .then_some(Self::Shell(executable))
    }

    pub(super) fn select<'a>(
        source: &UserToolSource,
        python: Option<&'a Self>,
        shell: Option<&'a Self>,
    ) -> Option<&'a Self> {
        match source.entrypoint.as_str() {
            "run.py" => python,
            "run.sh" => shell,
            "run" => match source.runner.lines().next()? {
                "#!/usr/bin/python3" | "#!/usr/bin/env python3" => python,
                "#!/bin/sh" | "#!/usr/bin/env sh" => shell,
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Python(_) => "python3",
            Self::Shell(_) => "sh",
        }
    }

    fn path(&self) -> &Path {
        match self {
            Self::Python(path) | Self::Shell(path) => path,
        }
    }

    fn allowed(&self, scope: &Scope<String>) -> Option<String> {
        let name = self.name().to_owned();
        if scope.permits(&name) {
            return Some(name);
        }
        // A grant to run Newt itself does not authorize a shell tool.
        if let Self::Python(path) = self {
            let path = path.to_str()?.to_owned();
            if scope.permits(&path) {
                return Some(path);
            }
        }
        None
    }

    pub(super) fn permitted(&self, parent: &Caveats, floor: Option<&Scope<String>>) -> bool {
        // A separate child budget would multiply a finite parent's budget.
        parent.max_calls == CountBound::Unlimited
            && parent.valid_for_generation != Scope::none()
            && self.allowed(&parent.exec).is_some()
            && floor.is_none_or(|scope| self.allowed(scope).is_some())
    }

    pub(super) fn grant(&self, session: &Caveats) -> Result<Caveats, String> {
        if !self.permitted(session, None) {
            return Err(UNAVAILABLE.into());
        }
        Ok(Caveats {
            exec: Scope::only([self.allowed(&session.exec).ok_or(UNAVAILABLE)?]),
            fs_read: Scope::none(),
            fs_write: Scope::none(),
            net: Scope::none(),
            ..session.clone()
        })
    }

    fn request(
        &self,
        root: &Path,
        tool: Option<&Tool>,
        input: Vec<u8>,
        mut grant: Caveats,
        cap: usize,
    ) -> Result<ExecRequest, String> {
        let executable = self.path().to_str().ok_or(UNAVAILABLE)?;
        grant.exec = Scope::only([executable.to_owned()]);
        let args = match self {
            Self::Python(_) => {
                let floor = newt_policy::tool_filter::python_floor().ok_or(UNAVAILABLE)?;
                let mut args = ISOLATED
                    .into_iter()
                    .chain([LAUNCH])
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                args.push(floor);
                if tool.is_none() {
                    args.push(PACK.into());
                }
                args
            }
            Self::Shell(_) if tool.is_some() => {
                vec![newt_policy::tool_filter::SHELL_HELPER.to_owned()]
            }
            Self::Shell(_) => return Err(UNAVAILABLE.into()),
        };

        // The fixed bootstrap starts behind Bridle's fs and network fences.
        // Before reading any code it installs a kernel no-child, no-socket
        // filter. Failure at either step means the tool never runs.
        let req = ExecRequest::new(ExecOrigin::BrokerMediated, executable, args, root, grant)
            .with_input(input)
            .timeout(Duration::from_secs(15))
            .keep_output_tail(cap + 1);
        let req = req.held_read_roots(tool.into_iter().flat_map(|t| t.reads.handles()));
        Ok(req)
    }
}

async fn run(req: ExecRequest, cap: usize) -> Result<Vec<u8>, (String, ExecOutcome)> {
    let out = ConstrainedExecutor::run_async(req)
        .await
        .map_err(|_error| {
            #[cfg(test)]
            eprintln!("test tool admission failed: {_error}");
            (
                "error: could not confine this tool".into(),
                ExecOutcome::Unavailable,
            )
        })?;
    if out.timed_out {
        return Err(("error: tool timed out".into(), ExecOutcome::TimedOut));
    }
    if !out.success || out.stdout.len() > cap || out.stderr.len() > cap {
        #[cfg(test)]
        eprintln!(
            "test tool exited {:?}: {}",
            out.code,
            String::from_utf8_lossy(&out.stderr)
        );
        return Err((
            "error: tool failed or exceeded its output limit".into(),
            ExecOutcome::Failed,
        ));
    }
    Ok(out.stdout)
}

/// Parse source only. No user file is imported or executed by the packager.
pub(super) async fn package(
    python: &Program,
    root: &Path,
    source: &str,
    session: &Caveats,
) -> Result<Vec<UserToolSource>, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Bundle {
        document: String,
        runner: String,
    }
    if source.len() > TOOL_FILE_LIMIT {
        return Err(UNAVAILABLE.into());
    }
    let input = serde_json::to_vec(source).map_err(|_| "invalid tool source")?;
    let req = python.request(root, None, input, python.grant(session)?, MAX_PACK)?;
    let bytes = run(req, MAX_PACK)
        .await
        .map_err(|_| "could not package the declared Python tools")?;
    let bundles = serde_json::from_slice::<Vec<Bundle>>(&bytes).map_err(|_| "invalid package")?;
    Ok(bundles
        .into_iter()
        .map(|bundle| UserToolSource {
            document: bundle.document,
            runner: bundle.runner,
            entrypoint: "run.py".into(),
        })
        .collect())
}

pub(super) async fn invoke(tool: &Tool, root: &Path, args: &Value) -> (String, ExecOutcome) {
    let mut input = serde_json::to_vec(&tool.source.runner).expect("serializing a string");
    input.push(b'\n');
    input.extend(args.to_string().as_bytes());
    input.push(b'\n');
    let req =
        match tool
            .program
            .request(root, Some(tool), input, tool.grant.clone(), TOOL_FILE_LIMIT)
        {
            Ok(req) => req,
            Err(why) => return (why, ExecOutcome::Denied),
        };
    match run(req, TOOL_FILE_LIMIT).await {
        Ok(out) => super::protocol::decode(&tool.name, &out),
        Err(failure) => failure,
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
