//! Workspace feedback for model-authored briefs (#3746).
//!
//! The only product of a comparison is a line of operator-facing text.
//! No permission check, worker envelope or model receipt consumes it.
use super::{MemberAuthority, Review};
use crate::{atomic_fs, event_journal as journal};
use anyhow::{ensure, Context as _, Result};
use content_addressable::{canonical, ContentAddressable, ContentError, ContentId, MerkleNode};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

const LIFETIME: i64 = 30 * 24 * 60 * 60;
const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Bound at member launch. A friendly route name or permission summary
/// alone can hide a different destination or tool set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    route: ContentId,
    access: ContentId,
    tools: ContentId,
    writes: bool,
}

impl Profile {
    pub fn capture(authority: &MemberAuthority) -> Result<Self> {
        let tools: std::collections::BTreeSet<_> = authority.tools.iter().collect();
        Ok(Self {
            route: MerkleNode::genesis((
                "flock-route",
                authority.route_label(),
                &authority.destination,
            ))
            .content_id()?,
            access: MerkleNode::genesis(("flock-access", &authority.caveats)).content_id()?,
            tools: MerkleNode::genesis(("flock-tools", tools)).content_id()?,
            writes: authority.caveats.fs_write != crate::Scope::none(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Subject {
    worker: String,
    profile: Profile,
    brief: ContentId,
}

impl Subject {
    fn capture(request: &Review<'_>, workspace: ContentId) -> Result<Self> {
        ensure!(super::valid(request.name), "invalid worker name");
        Ok(Self {
            worker: request.name.to_owned(),
            profile: request.profile.context("missing worker context")?,
            brief: MerkleNode::genesis(("flock-brief", workspace, request.brief)).content_id()?,
        })
    }

    fn changed_from(&self, previous: &Self) -> Vec<&'static str> {
        let mut changes = Vec::new();
        if self.profile.route != previous.profile.route {
            changes.push("route changed");
        }
        if self.profile.access != previous.profile.access {
            changes.push(match (previous.profile.writes, self.profile.writes) {
                (false, true) => "write access added",
                (true, false) => "write access removed",
                _ => "permissions changed",
            });
        }
        if self.profile.tools != previous.profile.tools {
            changes.push("available tools changed");
        }
        if self.brief != previous.brief {
            changes.push("brief changed");
        }
        changes
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Feedback {
    workspace: ContentId,
    at: i64,
    change: Change,
}

impl ContentAddressable for Feedback {
    fn canonical_form(&self) -> Result<Vec<u8>, ContentError> {
        canonical::to_canonical_dagcbor(self)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Change {
    Decision {
        subject: Box<Subject>,
        approved: bool,
    },
    Correct {
        target: ContentId,
        approved: bool,
    },
    Retract(ContentId),
    Forget(ContentId),
    Reset,
}

/// Operator-only changes to feedback. No variant dispatches a brief.
pub enum Edit<'a> {
    Correct(&'a str, bool),
    Retract(&'a str),
    Forget(&'a str),
    Reset,
}

struct Observation {
    id: ContentId,
    at: i64,
    subject: Subject,
    approved: bool,
}

impl Observation {
    fn decision(&self) -> &'static str {
        if self.approved {
            "approved"
        } else {
            "denied"
        }
    }

    fn active(&self, now: i64) -> bool {
        (0..LIFETIME).contains(&now.saturating_sub(self.at))
    }
}

/// The operator can copy the short suffix. Resolve it against the
/// currently active evidence again under the journal lock.
fn suffix(id: ContentId) -> String {
    let text = id.to_string();
    text[text.len() - 12..].to_owned()
}

fn resolve(active: &[Observation], key: &str) -> Result<ContentId> {
    let mut matches = active
        .iter()
        .filter(|o| suffix(o.id) == key || o.id.to_string() == key);
    let id = matches.next().context("unknown feedback id")?.id;
    ensure!(matches.next().is_none(), "ambiguous feedback id");
    Ok(id)
}

/// Replay changes before applying expiry. A retraction must still remove
/// its target if that target was fresh at the time of the retraction.
fn replay(lines: &[journal::JournalLine<Feedback>], now: i64) -> Result<Vec<Observation>> {
    let mut observations = Vec::<Observation>::new();
    for line in lines {
        let event = line.node.payload();
        let observed = |subject, approved| -> Result<Observation> {
            Ok(Observation {
                id: line.id.parse()?,
                at: event.at,
                subject,
                approved,
            })
        };
        match &event.change {
            Change::Decision { subject, approved } => {
                ensure!(super::valid(&subject.worker), "invalid worker name");
                observations.push(observed(subject.as_ref().clone(), *approved)?);
            }
            Change::Reset => observations.clear(),
            Change::Correct { target, .. } | Change::Retract(target) | Change::Forget(target) => {
                let index = observations
                    .iter()
                    .position(|o| o.id == *target)
                    .context("missing feedback")?;
                let old = observations.remove(index);
                match &event.change {
                    Change::Correct { approved, .. } => {
                        observations.push(observed(old.subject, *approved)?);
                    }
                    Change::Forget(_) => observations.retain(|o| o.subject != old.subject),
                    _ => {}
                }
            }
        }
    }
    observations.retain(|o| o.active(now));
    Ok(observations)
}

/// One private journal per canonical workspace. Nothing from the
/// conversation, file names or worker output is copied to the journal.
pub struct Triage {
    workspace: ContentId,
    path: PathBuf,
}

impl Triage {
    pub fn new(state: &Path, root: &Path) -> Result<Self> {
        let bound = crate::durable_grants::workspace_binding(root)?;
        let workspace = MerkleNode::genesis(("flock-feedback", bound)).content_id()?;
        Ok(Self {
            workspace,
            path: state.join("herding").join(format!("{workspace}.jsonl")),
        })
    }

    // Windows can report NotFound below a regular file. Check the
    // nearest existing parent before treating a missing journal as new.
    // Accept a redirected configuration root, but like append, require
    // the feedback directory itself to be a real directory.
    fn check_directory(&self) -> Result<()> {
        let dir = self.path.parent().context("missing feedback directory")?;
        for parent in dir.ancestors() {
            let metadata = if parent == dir {
                parent.symlink_metadata()
            } else {
                parent.metadata()
            };
            match metadata {
                Ok(meta) => {
                    ensure!(meta.is_dir(), "invalid feedback directory");
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn verified(&self) -> Result<Vec<journal::JournalLine<Feedback>>> {
        self.check_directory()?;
        let head = journal::head_path(&self.path);
        for path in [&self.path, &head] {
            match path.symlink_metadata() {
                Ok(meta) => {
                    ensure!(
                        meta.is_file() && meta.len() <= MAX_BYTES,
                        "invalid feedback file"
                    );
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt as _;
                        ensure!(meta.nlink() == 1, "shared feedback file");
                    }
                }
                Err(reason) if reason.kind() == std::io::ErrorKind::NotFound => {}
                Err(reason) => return Err(reason.into()),
            }
        }
        if !self.path.try_exists()? && !head.try_exists()? {
            return Ok(Vec::new());
        }
        let expected = journal::read_head(&self.path).context("no feedback head")?;
        let body = std::fs::read_to_string(&self.path)?;
        let lines: Vec<journal::JournalLine<Feedback>> = body
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        ensure!(
            body.ends_with('\n') && journal::verify_chain(&lines, Some(&expected)).is_empty(),
            "unverified feedback"
        );
        ensure!(
            lines
                .iter()
                .all(|line| line.node.payload().workspace == self.workspace),
            "foreign feedback"
        );
        Ok(lines)
    }

    fn active_at(&self, now: i64) -> Result<Vec<Observation>> {
        replay(&self.verified()?, now)
    }

    fn append(&self, change: impl FnOnce(&[Observation]) -> Result<Change>) -> Result<String> {
        let dir = self.path.parent().context("missing feedback directory")?;
        atomic_fs::create_private_dir_all(dir)?;
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "invalid feedback directory"
        );
        let _held = atomic_fs::acquire_lock(&atomic_fs::stable_lock_path_for(&self.path)?)?;
        let lines = self.verified()?;
        let at = chrono::Utc::now().timestamp();
        let event = Feedback {
            workspace: self.workspace,
            at,
            change: change(&replay(&lines, at)?)?,
        };
        let mut chain = match lines.last() {
            Some(last) => journal::Journal::resuming_from(last.id.parse()?),
            None => journal::Journal::new(),
        };
        let line = journal::append_to(&mut chain, &self.path, event)?;
        Ok(suffix(line.id.parse()?))
    }

    /// Only the operator has supplied the choice. Closing a question is
    /// not a choice and must not call this method.
    pub fn remember(&self, request: &Review<'_>, approved: bool) -> Result<String> {
        let subject = Subject::capture(request, self.workspace)?;
        self.append(|_| {
            Ok(Change::Decision {
                subject: Box::new(subject),
                approved,
            })
        })
    }

    pub fn edit(&self, edit: Edit<'_>) -> Result<()> {
        self.append(|active| {
            Ok(match edit {
                Edit::Correct(key, approved) => Change::Correct {
                    target: resolve(active, key)?,
                    approved,
                },
                Edit::Forget(key) => Change::Forget(resolve(active, key)?),
                Edit::Retract(key) => Change::Retract(resolve(active, key)?),
                Edit::Reset => Change::Reset,
            })
        })?;
        Ok(())
    }

    pub fn inspect(&self) -> Result<Vec<String>> {
        let observations = self.active_at(chrono::Utc::now().timestamp())?;
        Ok(observations
            .iter()
            .rev()
            .map(|o| {
                let profile = o.subject.profile;
                let scope = if profile.writes {
                    "can write"
                } else {
                    "read only"
                };
                let date = chrono::DateTime::from_timestamp(o.at, 0)
                    .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string())
                    .unwrap_or_default();
                format!(
                    "{}  {date}  {} {} · {scope} · brief {} · route {} · access {} · tools {}",
                    suffix(o.id),
                    o.subject.worker,
                    o.decision(),
                    suffix(o.subject.brief),
                    suffix(profile.route),
                    suffix(profile.access),
                    suffix(profile.tools)
                )
            })
            .collect())
    }

    pub fn explain(&self, request: &Review<'_>) -> Result<String> {
        let subject = Subject::capture(request, self.workspace)?;
        let active = self.active_at(chrono::Utc::now().timestamp())?;
        let Some(last) = active
            .iter()
            .rev()
            .find(|o| o.subject.worker == subject.worker)
        else {
            return Ok("No feedback for this worker in this workspace.".into());
        };
        let mut parts = Vec::new();
        let changes = subject.changed_from(&last.subject);
        if !changes.is_empty() {
            parts.push(format!(
                "Review carefully. Since the last {} brief ({}), {}.",
                last.decision(),
                suffix(last.id),
                changes.join(", ")
            ));
        }
        let exact = active.iter().filter(|o| o.subject == subject);
        let mut yes = 0;
        let mut no = 0;
        for observation in exact {
            if observation.approved {
                yes += 1;
            } else {
                no += 1;
            }
        }
        let assessment = match (yes, no) {
            (0, 0) => return Ok(parts.join(" ")),
            (0, _) => "Denied before",
            (_, 0) if parts.is_empty() => "Familiar request",
            (_, 0) => "Previously approved",
            _ => "Mixed feedback",
        };
        parts.push(format!("{assessment} for this exact brief and access ({yes} approved, {no} denied in 30 days)."));
        Ok(parts.join(" "))
    }
}

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:30 EST | Date: 2026-12-27
