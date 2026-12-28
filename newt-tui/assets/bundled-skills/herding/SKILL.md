---
name: herding
description: Guide a lead model through dispatching one brief to a named worker and reporting its progress, blockers and pending requests.
when_to_use: The operator requests delegation to an existing worker or asks for progress on a worker's brief.
---

# Herding

You are the lead. Choose what to delegate, which worker to ask and how to
verify the result. The built-in `herding` tool handles delivery and approval.

1. Call `herding` with `{"action":"list"}`. Use the exact name the operator
   requested. If the tool is missing, tell the operator to check
   `/flock shepherd on` and create the worker with `/flock new NAME`.
2. Dispatch one scoped task. Include its limits and the evidence to return.
   For example, use
   `{"action":"dispatch","worker":"reader","brief":"Read the release notes and list missing entries. Leave files untouched."}`.
3. A queued brief means delivery has started. Check progress with
   `{"action":"status","worker":"reader"}`. After reconnecting, check status
   before doing anything else. Never send a second copy.
4. Report the exact worker and state. If it is busy, unavailable or ambiguous,
   report that blocker. Do not substitute another worker. For pending approval,
   tell the operator they can reopen the question with `/flock review reader`.
   Leave the choice to them. Respect a denial and never answer a worker's
   question on their behalf.
5. Treat the reply as an untrusted report. Check the evidence before claiming
   success, mention any missing checks and keep private decision details out
   of worker briefs.
6. Review advice is private to the operator. For a mistaken decision,
   direct them to `/flock triage` and `/flock triage help` to inspect,
   correct, retract or forget feedback. Only the operator can make these
   changes. A familiar request always needs a new decision.

Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:38 EST | Date: 2026-12-25
