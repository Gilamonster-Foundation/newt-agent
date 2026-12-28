//! #3834. Reuse the request archive for the one-shot members of an approved
//! plan. Only the host has the private context channel and the trial log.
//! The summary and diff are redacted projections. Neither can be replayed.
use super::{Archive, ContextHistory, Entry, Request};
use crate::agentic::shepherd::{verdict_call::Submitted, MemberEnd, Trial};
use crate::event_journal::JournalLine;
use crate::redact::redact_secrets;
use content_addressable::{ContentAddressable, ContentId, MerkleNode, NodeStoreExt, RawContentId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write;

/// The channel is transient and bounded independently of the session archive.
pub const MAX_MEMBER_PACKET: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Results {
    // Only the current attempt can add to a workspace's collection. Taking
    // it at judgment prevents a retry borrowing the previous member's input.
    pending: HashMap<String, Pending>,
    completed: Vec<Option<ContentId>>,
}

#[derive(Default)]
struct Pending {
    inputs: Vec<Input>,
    reviews: Vec<Option<String>>,
}

#[derive(Serialize, Deserialize)]
struct Input {
    role: String,
    first: ContentId,
    count: usize,
}

/// Read-only links resolved against the current recording. Never parse a
/// diff, a model answer or an operator's text to manufacture a destination.
pub struct MemberInput {
    pub role: String,
    pub turn: usize,
    pub count: usize,
}

pub struct MemberResult {
    pub text: String,
    pub inputs: Vec<MemberInput>,
}

#[derive(Serialize, Deserialize)]
struct Outcome {
    trial: String,
    summary: String,
    inputs: Vec<Input>,
    diff: Option<ContentId>,
}

impl std::fmt::Debug for ContextHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextHistory").finish_non_exhaustive()
    }
}

impl ContextHistory {
    /// The member's projection travels on a private pipe. Its address travels
    /// separately in the member's existing event trace, without the payload.
    pub fn member_packet(&self) -> anyhow::Result<(String, Vec<u8>)> {
        anyhow::ensure!(self.missed() == 0, "partial member input");
        let mut requests = Vec::new();
        let mut remaining = MAX_MEMBER_PACKET;
        for (n, _) in self.turns().iter().enumerate() {
            let request = self.read(n)?;
            remaining = remaining
                .checked_sub(serde_json::to_vec(&request)?.len())
                .ok_or_else(|| anyhow::anyhow!("member input too large"))?;
            requests.push(request);
        }
        anyhow::ensure!(!requests.is_empty(), "no recorded member input");
        let node = MerkleNode::genesis(requests);
        let bytes = serde_json::to_vec(&node)?;
        anyhow::ensure!(bytes.len() <= MAX_MEMBER_PACKET, "member input too large");
        Ok((node.content_id()?.to_string(), bytes))
    }

    /// Readdress each verified entry under its position in this session's
    /// dispatch sequence. Preserve the original request CID and its outcome.
    pub fn receive_member(
        &self,
        workspace: &str,
        role: &str,
        head: &str,
        bytes: &[u8],
    ) -> anyhow::Result<()> {
        anyhow::ensure!(bytes.len() <= MAX_MEMBER_PACKET, "member input too large");
        let node: MerkleNode<Vec<Request>> = serde_json::from_slice(bytes)?;
        anyhow::ensure!(
            node.content_id()?.to_string() == head && node.parents.is_empty(),
            "member context mismatch"
        );
        let mut archive = self
            .archive
            .lock()
            .map_err(|_| anyhow::anyhow!("context unavailable"))?;
        let start = archive.index.len();
        if let Err(error) = archive.attach(node.payload) {
            archive.index.truncate(start);
            archive.missed += 1;
            return Err(error);
        }
        let input = Input {
            role: role.to_owned(),
            first: archive.index[start].id,
            count: archive.index.len() - start,
        };
        archive
            .members
            .pending
            .entry(workspace.to_owned())
            .or_default()
            .inputs
            .push(input);
        Ok(())
    }

    /// Keep the actual submitted verdict distinct from the final judgment.
    /// A later host gate may still block a change the reviewer accepted.
    pub(crate) fn record_review(&self, workspace: &str, end: &MemberEnd) {
        let Ok(mut archive) = self.archive.lock() else {
            return;
        };
        let decision = end
            .verdict_calls
            .as_ref()
            .and_then(|calls| match &calls.submitted[..] {
                [Submitted::Verdict { verdict, reason }] => {
                    Some(format!("{} · {}", verdict.as_str(), redact_secrets(reason)))
                }
                _ => None,
            });
        archive
            .members
            .pending
            .entry(workspace.to_owned())
            .or_default()
            .reviews
            .push(decision);
    }

    /// A failed capture is a visible hole. Keep the ordinal even when the
    /// budget could not accommodate a result, so an older one cannot stand in.
    pub(crate) fn record_trial(&self, workspace: &str, trial: &JournalLine<Trial>, diff: &str) {
        if let Ok(mut archive) = self.archive.lock() {
            let pending = archive
                .members
                .pending
                .remove(workspace)
                .unwrap_or_default();
            let item = archive.project_trial(trial, diff, pending).ok();
            archive.members.completed.push(item);
        }
    }

    /// Open one read-only receipt with links to its actual model requests.
    pub fn result(&self, number: Option<usize>) -> anyhow::Result<MemberResult> {
        let archive = self
            .archive
            .lock()
            .map_err(|_| anyhow::anyhow!("context unavailable"))?;
        let results = &archive.members.completed;
        let n = number.unwrap_or(results.len());
        let index = n
            .checked_sub(1)
            .ok_or_else(|| anyhow::anyhow!("No recorded member result."))?;
        let id = results
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("No recorded member result {n}."))?
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Member result {n} missing."))?;
        let node: MerkleNode<Outcome> = archive.store.get_node(id)?;
        let parent = results[..index].iter().rev().flatten().next();
        anyhow::ensure!(
            node.parents.iter().eq(parent),
            "Member result chain mismatch."
        );
        let result = node.payload;
        let mut out = format!(
            "Member result {n} of {}\n{}\n",
            results.len(),
            result.summary
        );
        let mut inputs = vec![];
        for input in result.inputs {
            if let Some(position) = archive.index.iter().find(|p| p.id == input.first) {
                inputs.push(MemberInput {
                    role: input.role,
                    turn: position.turn,
                    count: input.count,
                });
            } else {
                writeln!(out, "{} input missing", input.role)?;
            }
        }
        let diff = result
            .diff
            .and_then(|id| archive.store.get_node::<MerkleNode<Entry>>(&id).ok());
        if let Some(diff) = diff {
            writeln!(out, "\n{}\n{}", diff.payload.label, diff.payload.text)?;
        } else {
            writeln!(out, "\nDiff missing")?;
        }
        writeln!(out, "Session trial CID {}", result.trial)?;
        Ok(MemberResult {
            text: crate::notes_scan::neutralize_for_display(&out).into_owned(),
            inputs,
        })
    }
}

impl Archive {
    fn attach(&mut self, requests: Vec<Request>) -> anyhow::Result<()> {
        anyhow::ensure!(!requests.is_empty(), "no recorded member input");
        let turn = self.index.last().map_or(1, |p| p.turn + 1);
        let mut previous = None;
        for request in requests {
            anyhow::ensure!(
                request.previous == previous && request.entry_ids.len() == request.entries.len(),
                "member context chain mismatch"
            );
            let mut entries = vec![];
            for (reported, entry) in request.entry_ids.into_iter().zip(request.entries) {
                let id = self.save(&MerkleNode::genesis(entry))?;
                anyhow::ensure!(id == reported, "member input mismatch");
                entries.push(id);
            }
            let original = super::Dispatch {
                turn: 1,
                attempt: request.attempt.clone(),
                entries: entries.clone(),
            };
            anyhow::ensure!(
                MerkleNode::new(original, previous).content_id()? == request.id,
                "member dispatch mismatch"
            );
            self.link(turn, &request.attempt, entries, request.state)?;
            previous = Some(request.id);
        }
        Ok(())
    }

    fn project_trial(
        &mut self,
        line: &JournalLine<Trial>,
        diff: &str,
        Pending { inputs, reviews }: Pending,
    ) -> anyhow::Result<ContentId> {
        anyhow::ensure!(line.is_intact(), "trial mismatch");
        let trial = &line.node.payload;
        let mut summary = format!("{} · attempt {}\n", trial.step, trial.attempt);
        if trial.checks.is_empty() {
            writeln!(summary, "No check recorded")?;
        }
        for check in &trial.checks {
            let status = check
                .exit
                .map_or_else(|| "missing".into(), |n| n.to_string());
            writeln!(summary, "Check · {} · exit {status}", check.command)?;
        }
        let mut reviews = reviews.into_iter();
        for (n, member) in trial.members.iter().enumerate() {
            if member.role == "reviewer" {
                match reviews.next().flatten() {
                    Some(review) => writeln!(summary, "Reviewer · {review}")?,
                    None => writeln!(summary, "Reviewer verdict missing")?,
                }
            }
            let same_role = |role: &str| role == member.role;
            let available = inputs.iter().filter(|input| same_role(&input.role)).count();
            let earlier = trial.members[..n]
                .iter()
                .filter(|other| same_role(&other.role))
                .count();
            if earlier >= available {
                writeln!(summary, "{} input missing", member.role)?;
            }
        }
        if let Some(landed) = &trial.landed {
            writeln!(summary, "Landed · {}", landed.commit)?;
        } else {
            writeln!(
                summary,
                "Harness · {} · {}",
                trial.verdict.kind.as_str(),
                trial.verdict.reasons
            )?;
        }
        let diff = if trial.diff == RawContentId::from_content(diff.as_bytes()) {
            let text = redact_secrets(diff);
            let redacted = diff != text;
            let label = if redacted {
                "Diff · redacted"
            } else if diff.is_empty() {
                "No changes"
            } else {
                "Diff"
            };
            self.save(&MerkleNode::genesis(Entry {
                label: label.to_owned(),
                text,
                redacted,
            }))
            .ok()
        } else {
            None
        };
        let item = Outcome {
            trial: line.id.clone(),
            summary: redact_secrets(&summary),
            inputs,
            diff,
        };
        let parent = self
            .members
            .completed
            .iter()
            .rev()
            .flatten()
            .next()
            .copied();
        self.save(&MerkleNode::new(item, parent))
    }
}
