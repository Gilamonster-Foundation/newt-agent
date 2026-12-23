#!/usr/bin/env python3
"""tb_campaign.py — trial records and the report table for tb-campaign.sh (#2318).

    tb_campaign.py ingest <job_dir> <cell.json> <out_dir>   # append trials.jsonl + cells.jsonl
    tb_campaign.py cell-line <cell.json> <out_dir>          # append a skipped cell to cells.jsonl
    tb_campaign.py table <out_dir> [--pair]                # markdown matrix [+ treatment vs none]
    tb_campaign.py cell <cell.json> <treatment|none> key value ...   # write a cell binding
    tb_campaign.py profile <treatment|none> <model> <in> <out>       # newt profile + env lines
    tb_campaign.py pin-check <out_dir> <cell.json>         # exit 3 naming the fields that differ
    tb_campaign.py pinned-version <out_dir> <harness>      # the version pi/codex must install
    tb_campaign.py plan <task-set.json> <trials>           # "<task> <attempt>" lines, in run order
    tb_campaign.py job-state <trial_job_dir>               # absent / partial / done
    tb_campaign.py window <schedule> [epoch]               # "<window id> <end epoch>", exit 1 outside
    tb_campaign.py deadline-cancels <cell_dir> <trial_job> # prior deadline cancels of one attempt
    tb_campaign.py ledger-add <out_dir> <trial_job_dir> key value ...  # append one trial's GPU-hour line
    tb_campaign.py ledger-check <out_dir> <ceiling_h>      # exit 3 at the ceiling, 2 on a tampered line

Every trial directory Harbor created becomes one row, graded or not. A cell's
expected count comes from the task set, so a trial Harbor never produced is
visible as missing. Harbor's reward is the oracle. A harness's own "done" is
recorded only as a claim, and a claim that cannot be read from the harness's
log is ``None`` (unrecoverable), never ``False``.

A trial's state, reward and verdict come from bench_scoreboard's shared
``trial_record`` / ``verdict`` (#2316), so this report and the scoreboard read a
trial the same way; this module adds only what is harness-specific. Every
attempt counts once; tasks carry equal attempts by design.
"""

from __future__ import annotations

import functools
import getpass
import hashlib
import ipaddress
import json
import math
import os
import random
import re
import socket
import statistics
import sys
import tomllib
from datetime import datetime, timedelta
from pathlib import Path
from urllib.parse import urlparse

from pi_log import pi_awaiting, pi_inference_failure, pi_session_claim, session_messages
from pi_log import records as _records

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))  # scripts/eval: the shared trial reader
from bench_scoreboard import trial_cid, trial_record, verdict  # noqa: E402

SUITE = "terminal-bench"

TIMEOUT = "AgentTimeoutError"

# Why a trial ended in an exception, from evidence only (never guessed):
#   infra   - the apparatus failed: endpoint unreachable, connection/rate/5xx,
#             setup or environment start, container kill (exit 137), pi's
#             exit-0 inference failure;
#   agent   - model replies were received and the harness then ended (truncated
#             stream, round cap, timeout while working, harness_error after
#             completions), or Harbor named a model-side limit;
#   unknown - neither is provable.
INFRA_EXCEPTIONS = {
    "NetworkConnectionError", "ApiConnectionError", "ApiConnectionClosedError", "ApiRateLimitError",
    "ApiInternalServerError", "ApiOverloadedError", "ModelNotFoundError", "AgentAuthenticationError",
    "AgentSetupTimeoutError", "EnvironmentStartTimeoutError", "SandboxBuildFailedError",
    "HealthcheckError", "MemoryLimitExceededError",
}
AGENT_EXCEPTIONS = {
    "OutputTokenExceededError", "OutputLengthExceededError", "ContextWindowExceededError",
    "ContextLengthExceededError", "AgentSafetyRefusalError",
}
INFRA_TEXT = re.compile(
    r"connection|error sending request|unreachable|refused|reset by peer|rate.?limit|\b429\b|"
    r"\b50[0234]\b|service unavailable|name resolution|broken pipe|stream disconnected",
    re.IGNORECASE,
)


def error_cause(exception, exit_code, harness_error, pi_failure, responses, waiting_on=None):
    """infra / agent / unknown for a trial that raised or failed inference; None otherwise.
    `harness_error` is the harness's own terminal error text (newt solve_result,
    codex turn.failed), never Harbor's stdout tail, which carries model chatter.
    `waiting_on` is what the harness's own log says it was waiting on at the end:
    a timeout while waiting on the MODEL is unknown (a lost or stalled request is
    not provably the agent's), while one blocked on its own tool stays agent."""
    if not exception and not pi_failure:
        return None
    if pi_failure or exception in INFRA_EXCEPTIONS or exit_code == 137 or INFRA_TEXT.search(harness_error or ""):
        return "infra"
    if exception in ("unreadable result.json", "malformed reward"):  # trial_record's own: not the agent's
        return "unknown"
    if exception == TIMEOUT and waiting_on == "model":
        return "unknown"
    if exception in AGENT_EXCEPTIONS or responses:
        return "agent"
    return "unknown"


# Rows and cells reach commits, report tables and cards. Free text copied from a
# harness or provider is scrubbed as it is written, after classification: newt's
# failed request names the request URL, and a provider's error body can name an
# account. Identity and join fields (campaign, model, harness, job, task,
# harness_version) are never touched, so tables still join and pins still install.
FREE_TEXT = ("harness_error", "harness_config", "inference_failure", "refusal", "claim_source", "skipped")
FREE_TEXT_MAX = 300
# Generic shapes, for addresses this machine does not know about. The operator's
# own names are matched as literals (local_literals), which also catches them
# unbracketed, portless, escaped or %-encoded.
ADDRESS = re.compile(
    r"[A-Za-z][A-Za-z0-9+.-]*://[^\s\"'()<>]+"  # URL
    r"|\[[0-9A-Fa-f.]*:[0-9A-Fa-f:.]*\](?::\d+)?"  # bracketed IPv6 literal (not error[E0308])
    r"|\b\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?\b"  # IPv4
    # host:port with a dotted host or localhost (not status:429 or src/main.rs:42:5)
    r"|(?<![\w./-])(?:localhost|[A-Za-z][A-Za-z0-9-]*(?:\.[A-Za-z0-9-]+)+):\d{2,5}(?![\d:])"
    r"|/(?:home|Users)/[^/\s\"']+"  # home dir
)
ACCOUNT_MIN = 5  # ponytail: a shorter account (dev, app, newt) is only caught inside its home dir


@functools.lru_cache(maxsize=None)
def _addresses(host):
    try:
        ipaddress.ip_address(host)
        return {host}
    except ValueError:
        pass
    try:
        return {host} | {info[4][0] for info in socket.getaddrinfo(host, None)}
    except (OSError, UnicodeError):  # an empty or overlong label cannot be encoded
        return {host}


def local_literals(base_url=None):
    """(tokens, words, home): the endpoint host tb-campaign.sh exports in
    TB_LOCAL_BASE_URL with its addresses (plain substrings, so escaped and
    %-encoded forms are caught), this machine's hostname and the account (whole
    words only), and the home dir. Names too short to be distinctive are left out."""
    host = urlparse(base_url or os.environ.get("TB_LOCAL_BASE_URL", "")).hostname
    tokens = {t for t in (_addresses(host) if host else set()) if len(t) >= 3}
    hostname, account, home = socket.gethostname(), getpass.getuser(), str(Path.home())
    words = {w for w in (hostname,) if len(w) >= 3} | ({account} if len(account) >= ACCOUNT_MIN else set())
    return tokens, words, (home if len(home) >= ACCOUNT_MIN and home not in ("/", "~") else None)


def scrub(value, literals=None):
    """First line, with no address, local name or home dir, then bounded."""
    literals = literals or local_literals()
    if isinstance(value, dict):
        return {k: scrub(v, literals) for k, v in value.items()}
    if isinstance(value, list):
        return [scrub(v, literals) for v in value]
    if not isinstance(value, str):
        return value
    tokens, words, home = literals
    text = (value.strip().splitlines() or [""])[0]
    text = text.replace(home, "<redacted>") if home else text
    for token in sorted(tokens, key=len, reverse=True):
        text = text.replace(token, "<redacted>")
    for word in sorted(words, key=len, reverse=True):
        text = re.sub(rf"(?<![\w-]){re.escape(word)}(?![\w-])", "<redacted>", text)
    return ADDRESS.sub("<redacted>", text)[:FREE_TEXT_MAX]


def redact(record, literals=None):
    literals = literals or local_literals()
    return {k: scrub(v, literals) if k in FREE_TEXT else v for k, v in record.items()}


def write_cell(out: Path, cell, observed):
    """The one writer of cells.jsonl lines, for ingested and skipped cells alike."""
    with open(out / "cells.jsonl", "a") as f:
        f.write(json.dumps(redact({**cell, "observed": observed})) + "\n")


def pi_session_lines(agent_dir: Path):
    """pi's own session JSONL (--session-dir /logs/agent/pi/sessions), newest last."""
    files = sorted((agent_dir / "pi" / "sessions").rglob("*.jsonl")) if (agent_dir / "pi").is_dir() else []
    return files[-1].read_text(errors="replace").splitlines() if files else []


def awaiting(harness, lines, session_lines):
    """What the harness was waiting on when its log ends: `model`, `tool`, or None."""
    if harness == "pi":
        return pi_awaiting(lines, session_lines)
    if harness == "codex":
        events = [o for o in _records(lines) if o.get("type") in ("turn.started", "item.started", "item.completed")]
        if not events:
            return None
        last = events[-1]
        if last["type"] == "item.started":
            return "tool"
        if last["type"] == "turn.started" or (last.get("item") or {}).get("type") != "agent_message":
            return "model"
    # newt writes its whole events file only after the turn ends (solve.rs, the
    # `--events` append after the contract record), so a newt run killed by the
    # agent timeout leaves no log: there is nothing to read, and with no replies
    # on record its timeout is unknown, the same as any harness with no log.
    return None


def harness_evidence(harness, lines, session_lines=()):
    """(model replies received, the harness's own terminal error text) from its log."""
    records = list(_records(lines))
    if harness == "pi" and session_lines:
        replies = sum(m.get("role") == "assistant" and m.get("stopReason") not in ("error", "aborted")
                      for m in session_messages(session_lines))
        return replies, None
    if harness == "newt":
        replies = sum(o.get("kind") == "chat_completion_finish" for o in records)
        errors = [o.get("error") for o in records if o.get("kind") == "solve_result"]
    elif harness == "pi":
        replies = sum(
            o.get("type") == "message_end"
            and (o.get("message") or {}).get("role") == "assistant"
            and (o.get("message") or {}).get("stopReason") not in ("error", "aborted")
            for o in records
        )
        errors = []
    else:
        replies = sum(o.get("type") == "item.completed" for o in records)
        errors = [
            o.get("message") or (o.get("error") or {}).get("message")
            for o in records
            if o.get("type") in ("error", "turn.failed")
        ]
    return replies, "; ".join(e for e in errors if e) or None


def newt_status(lines):
    """newt's own `solve_result.status` (completed / incomplete / awaiting_operator / failed)."""
    status = None
    for o in _records(lines):
        if o.get("kind") == "solve_result":
            status = o.get("status")
    return status


NOT_DONE_END = ("RepairExhausted", "VerificationIncomplete")


def newt_end_reason(lines):
    """newt's `solve_result.end_reason`, recorded as Rust Debug text: Some(X) is X."""
    end = None
    for o in _records(lines):
        if o.get("kind") == "solve_result":
            end = o.get("end_reason")
    found = re.fullmatch(r"Some\((\w+)\)", end) if isinstance(end, str) else None
    return found.group(1) if found else None


def newt_claim(lines):
    """The contract's `outcome` says a terminal state was reached, not that the
    work is done: a run newt marks `status: incomplete` (#2315's RepairExhausted,
    VerificationIncomplete; RoundCap) can still carry `outcome: completed`. So the
    claim needs both. A record without a status falls back to the outcome alone."""
    outcome = None
    for o in _records(lines):
        if "outcome" in o:
            outcome = o["outcome"]
    if outcome is None:
        return None
    status = newt_status(lines)
    claimed = outcome == "completed" and status in ("completed", None) and newt_end_reason(lines) not in NOT_DONE_END
    return claimed, f"contract outcome={outcome}, solve_result status={status}"


def pi_claim(lines):
    """pi emits `agent_end` once per attempt (auto-retry re-runs the agent), so
    the LAST one decides; its final assistant stopReason of `stop` is the claim."""
    ends = [o for o in _records(lines) if o.get("type") == "agent_end"]
    if not ends:
        return None
    msgs = [m for m in ends[-1].get("messages") or [] if m.get("role") == "assistant"]
    reason = msgs[-1].get("stopReason") if msgs else None
    return reason == "stop", f"agent_end stopReason={reason}"


def codex_claim(lines):
    """`codex exec --json` ends a turn with `turn.completed` or `turn.failed`."""
    for o in _records(lines):
        if o.get("type") == "turn.completed":
            return True, "turn.completed"
        if o.get("type") in ("turn.failed", "error"):
            return False, o["type"]
    return None


CLAIM = {
    "newt": (newt_claim, "newt-events.jsonl"),
    "pi": (pi_claim, "pi.txt"),
    "codex": (codex_claim, "codex.txt"),
}


def claim(harness, agent_dir: Path, exception):
    parse, name = CLAIM[harness]
    log = agent_dir / name
    session = pi_session_lines(agent_dir) if harness == "pi" else []
    if session:  # pi.txt's tail is unreliable on a killed trial; the session is not
        found = pi_session_claim(session)
    else:
        found = parse(log.read_text(errors="replace").splitlines()) if log.exists() else None
    if found:
        return found
    if exception == TIMEOUT:
        return False, "killed by Harbor agent timeout before any claim"
    return None, f"unrecoverable: no claim in {name}" + (f" ({exception})" if exception else "")


def max_request_output(harness, agent_dir: Path):
    """Largest output a single model request produced, where the log shows it.
    pi logs usage per assistant message; codex logs last_token_usage per request
    in its session; newt's contract only totals, so newt is None (not logged)."""
    if harness == "pi" and pi_session_lines(agent_dir):
        outs = [(m.get("usage") or {}).get("output")
                for m in session_messages(pi_session_lines(agent_dir)) if m.get("role") == "assistant"]
    elif harness == "pi":
        log = agent_dir / "pi.txt"
        lines = log.read_text(errors="replace").splitlines() if log.exists() else []
        outs = [
            ((o.get("message") or {}).get("usage") or {}).get("output")
            for o in _records(lines)
            if o.get("type") == "message_end" and (o.get("message") or {}).get("role") == "assistant"
        ]
    elif harness == "codex":
        outs = [
            ((((o.get("payload") or {}).get("info") or {}).get("last_token_usage")) or {}).get("output_tokens")
            for f in sorted((agent_dir / "sessions").rglob("*.jsonl"))
            for o in _records(f.read_text(errors="replace").splitlines())
        ]
    else:
        return None
    outs = [n for n in outs if isinstance(n, int)]
    return max(outs) if outs else None


def _seconds(span):
    try:
        a, b = (datetime.fromisoformat(span[k].replace("Z", "+00:00")) for k in ("started_at", "finished_at"))
        return (b - a).total_seconds()
    except (TypeError, KeyError, AttributeError, ValueError):
        return None


# ── treatments ──────────────────────────────────────────────────────────────
# A treatment is ONE declared file, treatments/<name>.toml: a description, a
# newt profile fragment appended to the injected profile ({{MODEL}} and
# {{ENDPOINT}} substituted from the local profile, so no host is committed),
# adapter env limited to the knobs newt_agent.py reads, and dotted contract
# paths the run must be OBSERVED at ("*" = present), and `requires`: receipt
# feature keys passed as `newt solve --require-feature` (#2356), so a feature the
# run cannot supply refuses before inference. Its sha256 is its identity.
# "none" is the baseline. pi and codex take no treatment.
TREATMENT_KEYS = {"description", "profile", "env", "expect", "requires"}
# newt's receipt.features keys: the only names --require-feature accepts.
REQUIRABLE = {"scratchpad", "code_search", "flock"}
REFUSAL = re.compile(r"required feature `[a-z_]+` is [a-z_]+: [^\n]*")
TREATMENT_ENV = {
    "NEWT_BENCH_SMART", "NEWT_BENCH_SELF_VERIFY", "NEWT_BENCH_MAX_ROUNDS",
    "NEWT_BENCH_TENACITY", "NEWT_BENCH_INITIATIVE", "NEWT_BENCH_CONTEXT_WINDOW",
    "NEWT_BENCH_OCAP",
    "NEWT_BENCH_VERIFY_OUTCOMES",
}
# none is newt's shipped defaults, whose self-verify gate is on (#1961): a newt
# baseline receipt that says otherwise did not run the baseline.
NONE = {"name": "none", "sha256": None, "profile": "", "env": {}, "expect": {"receipt.verification.mode": "attempted"},
        "requires": []}


def load_treatment(path):
    if str(path) in ("", "none"):
        return {**NONE, "expect": dict(NONE["expect"])}
    raw = Path(path).read_bytes()
    t = tomllib.loads(raw.decode())
    if set(t) - TREATMENT_KEYS or not t.get("description"):
        raise ValueError(f"{path}: keys must be {sorted(TREATMENT_KEYS)} with a description")
    env = {k: str(v) for k, v in (t.get("env") or {}).items()}
    bad = sorted(k for k, v in env.items() if k not in TREATMENT_ENV or not re.fullmatch(r"[A-Za-z0-9._-]*", v))
    if bad:
        raise ValueError(f"{path}: env not allowed: {bad}")
    requires = list(t.get("requires") or [])
    if set(requires) - REQUIRABLE:
        raise ValueError(f"{path}: requires must be receipt keys {sorted(REQUIRABLE)}")
    name = Path(path).stem
    return {"name": name, "sha256": hashlib.sha256(raw).hexdigest(), "profile": t.get("profile", ""),
            "env": env, "expect": t.get("expect") or {}, "requires": requires}


def treatment_env(t):
    """The adapter env one arm runs with: the declared knobs plus its requirements."""
    return {**t["env"], **({"NEWT_BENCH_REQUIRE_FEATURES": ",".join(t["requires"])} if t["requires"] else {})}


def refusal(exception_message):
    """newt's pre-inference refusal of a required feature, from Harbor's exit message."""
    found = REFUSAL.search(exception_message or "")
    return found.group(0) if found else None


def observed(expect, record):
    """Whether a newt contract record shows every declared path; None when the
    treatment declares nothing observable or there is no record to read."""
    if not expect or record is None:
        return None

    def at(path):
        o = record
        for part in path.split("."):
            if not isinstance(o, dict) or part not in o:
                return None
            o = o[part]
        return o

    return all(at(p) is not None if v == "*" else at(p) == v for p, v in expect.items())


def observed_in(expect, contract):
    """`observed` for a trial, except a turn that never ran: a spawn or thread
    failure writes outcome harness_error with no features, so its receipt carries
    no verification entry and nothing was there to observe."""
    if contract and contract.get("outcome") == "harness_error" and not (contract.get("receipt") or {}).get("verification"):
        return None
    return observed(expect, contract)


# ── pinning ─────────────────────────────────────────────────────────────────
# Cells pool or pair only under one pin. The first cell writes it; a later cell
# that differs is refused. The model fingerprint is the server's own metadata
# (size, params, ftype, ...) plus the GGUF basename: a fingerprint, not a content
# digest — the router exposes no weights hash.
PINNED = ("task_set_sha256", "engine", "ctx_served", "newt_binary_sha256", "instrument_commit")


def fingerprint(model):
    """One served model's identity from `/v1/models`: the server's own metadata,
    the GGUF basename (the full path carries a local username), and the
    chat-template kwargs its router preset or args set — where the thinking
    switch lives for every harness alike. Absent kwargs are recorded as None."""
    status = model.get("status") or {}
    args = status.get("args") or []
    preset = {}
    for line in (status.get("preset") or "").splitlines():
        key, sep, value = line.partition("=")
        if sep:
            preset[key.strip()] = value.strip()
    path = args[args.index("--model") + 1] if "--model" in args else preset.get("model")
    kwargs = args[args.index("--chat-template-kwargs") + 1] if "--chat-template-kwargs" in args \
        else preset.get("chat-template-kwargs")
    try:
        kwargs = json.loads(kwargs) if kwargs is not None else None
    except ValueError:
        pass  # an unparseable value is still compared as served
    return dict(model.get("meta") or {}, gguf=Path(path).name if path else None, chat_template_kwargs=kwargs)


def pin_mismatch(pin, cell):
    bad = [k for k in PINNED if pin.get(k) != cell.get(k)]
    fp, now = (pin.get("models") or {}).get(cell["model"]), cell.get("model_fingerprint") or {}
    if fp is not None and fp != now:
        bad += [f"model_fingerprint.{k}" for k in sorted(set(fp) | set(now)) if fp.get(k) != now.get(k)]
    version = (pin.get("harness_versions") or {}).get(cell["harness"])
    if version and cell.get("harness_version") and version != cell["harness_version"]:
        bad.append("harness_version")
    return bad


def pin_extend(pin, cell):
    for k in PINNED:
        pin.setdefault(k, cell.get(k))
    pin.setdefault("models", {}).setdefault(cell["model"], cell.get("model_fingerprint"))
    if cell.get("harness_version"):
        pin.setdefault("harness_versions", {}).setdefault(cell["harness"], cell["harness_version"])
    return pin


def pin_check(out: Path, cell_json: Path):
    path, cell = out / "campaign.pin.json", json.loads(cell_json.read_text())
    pin = json.loads(path.read_text()) if path.exists() else {}
    bad = pin_mismatch(pin, cell) if pin else []
    if bad:  # the cell is recorded as skipped, so a re-run under the right pin retries it
        cell["skipped"] = f"pin mismatch: {','.join(bad)}"
        cell_json.write_text(json.dumps(cell))
        print(",".join(bad))
        return 3
    path.write_text(json.dumps(pin_extend(pin, cell), indent=1, sort_keys=True))
    return 0


def build_cell(t, pairs):
    """A cell binding from key/value pairs; `*_json` values are parsed, counts are ints."""
    cell = {}
    for k, v in zip(pairs[::2], pairs[1::2]):
        if k.endswith("_json"):
            cell[k[: -len("_json")]] = json.loads(v) if v else None
        else:
            cell[k] = int(v) if k in ("expected", "trials", "n_tasks") else (v or None)
    cell.update(treatment=t["name"], treatment_sha256=t["sha256"], treatment_env=treatment_env(t),
                treatment_expect=t["expect"], treatment_requires=t["requires"])
    return cell


def render_profile(t, model, base):
    """The newt profile for one model under one treatment. A fragment that breaks
    the TOML fails here, before any container starts."""
    endpoint = re.search(r'(?m)^endpoint *= *"(.*)"', base)
    text = re.sub(r"(?m)^model *=.*$", f'model = "{model}"', base, count=1)
    fragment = t["profile"].replace("{{MODEL}}", model).replace("{{ENDPOINT}}", endpoint.group(1) if endpoint else "")
    text += "\n" + fragment if fragment else ""
    tomllib.loads(text)
    return text


def trial_row(harness, trial: Path, expect=None):
    rec = trial_record(str(trial))
    exc, reward = rec["exception"], rec["reward"]
    try:  # harness-specific fields only; state and reward are trial_record's
        r = json.loads((trial / "result.json").read_text())
        r = r if isinstance(r, dict) else {}
    except (OSError, ValueError):
        r = {}
    # pi exits 0 when every model call failed (pi_log); Harbor then grades an
    # untouched workspace. That is an apparatus error, not a model result.
    log = trial / "agent" / CLAIM[harness][1]
    lines = log.read_text(errors="replace").splitlines() if log.exists() else []
    session = pi_session_lines(trial / "agent") if harness == "pi" else []
    infra = pi_inference_failure(lines, session) if harness == "pi" else None
    replies, harness_error = harness_evidence(harness, lines, session)
    waiting_on = awaiting(harness, lines, session)
    exit_code = re.search(r"exit (\d+)", (r.get("exception_info") or {}).get("exception_message") or "")
    refused = refusal((r.get("exception_info") or {}).get("exception_message")) if harness == "newt" else None
    cause = None if refused else error_cause(exc, exit_code and int(exit_code.group(1)), harness_error, infra, replies,
                                             waiting_on)
    # A refused requirement never ran the model: not graded, not an error to classify.
    state = "refused" if refused else "error" if infra else rec["state"]
    claimed, claim_source = claim(harness, trial / "agent", exc)
    agent = r.get("agent_result") or {}
    tokens_in, tokens_out = agent.get("n_input_tokens"), agent.get("n_output_tokens")
    source = "harness log via Harbor agent_result"
    label = ((r.get("agent_info") or {}).get("model_info") or {}).get("name")
    # pi and codex send the label itself; newt sends its profile's model, which
    # can drift from the label (smart-off-pilot6: labelled one model, ran another).
    effective, harness_config, contract = label, None, None
    if harness == "newt":
        tokens_in, source, effective = None, "newt contract timing.gen_tokens (input not emitted)", None
        timing = {}
        events = trial / "agent/newt-events.jsonl"
        for o in _records(events.read_text(errors="replace").splitlines() if events.exists() else []):
            timing = o.get("timing") or timing
            effective = o.get("effective_model") or effective
            harness_config = o.get("effective_config") or harness_config
            contract = o if "outcome" in o else contract
        tokens_out = timing.get("gen_tokens")
    return redact({
        "trial": rec["trial"],
        "task": rec["task"],
        "task_checksum": r.get("task_checksum"),
        "harness_version": (r.get("agent_info") or {}).get("version"),
        "model_label": label,
        "model_effective": effective,
        "harness_config": harness_config,
        "treatment_observed": observed_in(expect, contract),
        "harness_status": newt_status(lines) if harness == "newt" else None,
        "harness_outcome": (contract or {}).get("outcome"),
        "harness_end_reason": newt_end_reason(lines) if harness == "newt" else None,
        "result": bool(r),
        "exception": exc,
        "reward": reward,
        "raw_reward": rec["raw"],
        "state": state,
        "inference_failure": infra,
        "refusal": refused,
        "error_cause": cause,
        "waiting_on": waiting_on,
        "model_replies": replies,
        "harness_error": harness_error,
        "resolved": verdict(reward, rec["source"] or SUITE) == "resolved",
        "claimed_done": claimed,
        "claim_source": claim_source,
        "tokens_in": tokens_in,
        "tokens_out": tokens_out,
        "tokens_source": source,
        "max_request_output_tokens": max_request_output(harness, trial / "agent"),
        "agent_s": _seconds(r.get("agent_execution")),
    })


# ── one Harbor job per trial ─────────────────────────────────────────────────
# Harbor 0.20 has no stop-after-this-trial: resuming a job deletes any trial dir
# without result.json (job.py), and SIGTERM cancels the in-flight trial
# (cli/jobs.py). So each trial is its own Harbor job, <cell>/<task>__a<attempt>,
# and the process boundary is the trial boundary.
INTERRUPTED = "interrupted"


def trial_plan(tasks, trials):
    """Run order: every task's first attempt before any task's second."""
    return [(task, k) for k in range(1, trials + 1) for task in tasks]


def job_state(results, exhausted=False):
    """A trial job from its trial dirs' parsed result.json (None when absent):
    `done` once a non-cancelled result exists (an errored trial is a recorded
    attempt, never re-run) or its attempt is deadline-exhausted, `partial` when a
    dir holds no usable result, else `absent`."""
    if exhausted or any(r is not None and ((r.get("exception_info") or {}).get("exception_type") != "CancelledError")
           for r in results):
        return "done"
    return "partial" if results else "absent"


# ── windows and the hard deadline ────────────────────────────────────────────
# The inference box is the maintainer's outside declared windows. ONE schedule file is the
# only source: "<days> <HH:MM start> <HH:MM end>" per line, days from
# mon..sun, an end at or before the start running past midnight. A timer only
# wakes the runner; the runner decides.
DAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
EXHAUSTED = ".deadline-exhausted"


def parse_schedule(text):
    windows = []
    for n, raw in enumerate(text.splitlines(), 1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        try:
            days, start, end = line.split()
            day_ids = {DAYS.index(d) for d in days.split(",")}
            start_m, end_m = (int(h) * 60 + int(m) for h, m in (t.split(":") for t in (start, end)))
            if not (0 <= start_m < 1440 and 0 < end_m <= 1440):
                raise ValueError("time out of range")
        except ValueError as e:
            raise ValueError(f"schedule line {n}: {raw!r}") from e
        windows.append((day_ids, start_m, end_m))
    return windows


def window_at(schedule, now):
    """(window id, window end) for the window containing `now`, else None."""
    for day_ids, start_m, end_m in schedule:
        for back in (0, 1):  # a window that opened yesterday may still be open
            day = datetime.combine(now.date() - timedelta(days=back), datetime.min.time())
            if day.weekday() not in day_ids:
                continue
            start = day + timedelta(minutes=start_m)
            end = day + timedelta(minutes=end_m if end_m > start_m else end_m + 1440)
            if start <= now < end:
                return f"{start:%Y-%m-%dT%H:%M}", end
    return None


def deadline_cancels(archived_names, trial_job):
    """How many times this attempt was already cancelled at a hard deadline."""
    return sum(n.startswith(trial_job + ".") and n.endswith(".deadline") for n in archived_names)


# ── GPU-hour ledger ──────────────────────────────────────────────────────────
# One append-only {cid, record} line per trial run, addressed through the same
# encoder as bench_scoreboard's trial store (newt_conformance: CIDv1 / dag-cbor /
# BLAKE3). A GPU-hour is a wall hour of the serial inference box, so wall_s is
# the runner's own clock around the Harbor process, setup and verifier included.
LEDGER = "ledger.jsonl"


def ledger_entry(record):
    return {"cid": trial_cid(record), "record": record}


def ledger_total_s(entries):
    """Total wall seconds; a line whose record no longer matches its cid refuses."""
    total = 0.0
    for n, entry in enumerate(entries, 1):
        if trial_cid(entry["record"]) != entry["cid"]:
            raise ValueError(f"ledger line {n}: record does not match its cid {entry['cid']}")
        total += float(entry["record"].get("wall_s") or 0)
    return total


def ceiling_reached(total_s, ceiling_h):
    return ceiling_h is not None and total_s >= float(ceiling_h) * 3600


def _json(path: Path):
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        return None


def is_trial_config(config):
    return isinstance(config, dict) and "task" in config


def trial_dirs(root: Path):
    """Every Harbor trial dir under a cell: directly inside it (one job per cell)
    or one level down (one job per trial). Archived interruptions are not rows."""
    found = []
    for d in sorted(p for p in root.iterdir() if p.is_dir() and p.name != INTERRUPTED):
        if is_trial_config(_json(d / "config.json")) or not (d / "config.json").exists() and (d / "agent").is_dir():
            found.append(d)
        else:
            found += [t for t in sorted(p for p in d.iterdir() if p.is_dir())]
    return found


def ingest(job_dir: Path, cell_json: Path, out: Path):
    cell = json.loads(cell_json.read_text())
    rows = [
        {**{k: cell.get(k) for k in ("campaign", "model", "harness", "job")},
         **trial_row(cell["harness"], t, cell.get("treatment_expect"))}
        for t in trial_dirs(job_dir)
    ]
    for row, t in zip(rows, trial_dirs(job_dir)):
        # The attempt was cancelled at a hard deadline twice: final, and the
        # agent's (a runaway), never a silent infra retry.
        if Path(str(t.parent) + EXHAUSTED).exists():
            row.update(state="error", error_cause="agent", exception="DeadlineExhausted", resolved=False)
    archived = job_dir / INTERRUPTED
    cell["interrupted"] = len([p for p in archived.iterdir() if p.is_dir()]) if archived.is_dir() else 0
    if not cell.get("harness_version") and rows:
        cell["harness_version"] = rows[0]["harness_version"]
    if rows and all(r["state"] == "refused" for r in rows):  # admission is per run, so it refuses every trial
        cell["skipped"] = f"refused before inference: {rows[0]['refusal']}"
    pin_path = out / "campaign.pin.json"
    if pin_path.exists():  # a version installed at setup can still differ from the pin
        pin = json.loads(pin_path.read_text())
        cell["pin_mismatch"] = pin_mismatch(pin, cell) or None
        if not cell["pin_mismatch"]:
            pin_path.write_text(json.dumps(pin_extend(pin, cell), indent=1, sort_keys=True))
    with open(out / "trials.jsonl", "a") as f:
        f.writelines(json.dumps(row) + "\n" for row in rows)
    write_cell(out, cell, len(rows))


def wilson(k, n, z=1.96):
    if n == 0:
        return None
    p, d = k / n, 1 + z * z / n
    c, h = (p + z * z / (2 * n)) / d, z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / d
    return max(0.0, c - h), min(1.0, c + h)


RATES = {
    "excl": "trials with any exception excluded",
    "agent_fail": "agent-caused exceptions counted as failures (infra, unknown excluded)",
}


def eligible(rows, rate):
    """The trials a resolve rate counts. graded is trial_record's: a finite reward
    and no exception. A reward that arrived alongside an agent-caused exception
    still says what the workspace held, so the agent-failure rate keeps it."""
    graded = [r for r in rows if r["state"] == "graded"]
    if rate == "excl":
        return graded
    return graded + [r for r in rows if r["state"] == "error" and r.get("error_cause") == "agent"
                     and r["reward"] is not None]


def summarize(cell, rows):
    graded = eligible(rows, "excl")
    scored = [r for r in rows if r["reward"] is not None and r.get("error_cause") != "infra" and r["state"] != "refused"]
    with_agent = eligible(rows, "agent_fail")
    claimed = [r for r in scored if r["claimed_done"] is True]
    known_in = [r["tokens_in"] for r in rows if r["tokens_in"] is not None]
    known_out = [r["tokens_out"] for r in rows if r["tokens_out"] is not None]
    secs = [r["agent_s"] for r in rows if r["agent_s"] is not None]
    rate_rows = [r for r in rows if r["tokens_out"] is not None and r["agent_s"]]
    return {
        "expected": cell["expected"],
        "observed": len(rows),
        "graded": len(graded),
        "errors": sum(r["state"] == "error" for r in rows),
        "rate_excl": (sum(r["resolved"] for r in graded), len(graded)),
        "rate_agent_fail": (sum(r["resolved"] for r in with_agent), len(with_agent)),
        "causes": tuple(sum(r.get("error_cause") == c for r in rows) for c in ("infra", "agent", "unknown")),
        "claimed": len(claimed),
        "false_completions": sum(not r["resolved"] for r in claimed),
        "false_incompletes": sum(r["resolved"] for r in scored if r["claimed_done"] is False),
        "unrecoverable_claims": sum(r["claimed_done"] is None and r["state"] != "refused" for r in rows),
        "exceptions": sum(r["exception"] is not None for r in rows),
        "inference_errors": sum(bool(r.get("inference_failure")) for r in rows),
        "agent_timeouts": sum(r["exception"] == TIMEOUT for r in rows),
        "max_request_output": max(
            (r["max_request_output_tokens"] for r in rows if r.get("max_request_output_tokens") is not None), default=None
        ),
        "model_mismatches": sum(r["model_effective"] not in (None, cell["model"]) for r in rows),
        "not_observed": sum(r.get("treatment_observed") is False for r in rows),
        "verification_ended": tuple(sum(r.get("harness_end_reason") == e for r in rows) for e in NOT_DONE_END),
        "terminal_not_done": sum(r.get("harness_outcome") == "completed"
                                 and r.get("harness_status") not in (None, "completed") for r in rows),
        "tokens_in": (sum(known_in), len(known_in)),
        "tokens_out": (sum(known_out), len(known_out)),
        "agent_s_median": statistics.median(secs) if secs else None,
        "agent_s_total": sum(secs),
        "out_tok_per_agent_s": (
            sum(r["tokens_out"] for r in rate_rows) / sum(r["agent_s"] for r in rate_rows) if rate_rows else None
        ),
    }


# ── paired ablation ─────────────────────────────────────────────────────────
BOOT_SEED, BOOT_N = 2318, 2000
# Below this many paired tasks a task-resampling interval has too few clusters to
# mean anything (one task resamples to itself: a zero-width, falsely certain band).
BOOT_MIN_TASKS = 5


def newcombe(k_t, n_t, k_b, n_b):
    """Hybrid-score 95% interval for p_t - p_b (Newcombe 1998, method 10). It
    treats trials as independent, which they are not within a task: SECONDARY."""
    if not (n_t and n_b):
        return None
    pt, pb = k_t / n_t, k_b / n_b
    (lt, ut), (lb, ub) = wilson(k_t, n_t), wilson(k_b, n_b)
    d = pt - pb
    return d - math.hypot(pt - lt, ub - pb), d + math.hypot(ut - pt, pb - lb)


def pair(base_rows, treat_rows, rate, seed=BOOT_SEED, n_boot=BOOT_N):
    """Treatment vs baseline on the tasks both arms graded under `rate`.

    The primary interval is a task-clustered paired bootstrap: resample TASKS with
    replacement, keep each task's trials together in both arms, recompute the
    pooled difference; fixed seed, percentile 95%. Trials within a task are
    correlated (a task that runs away does so on every attempt), so resampling
    trials independently would understate the uncertainty."""
    def by_task(rows):
        out = {}
        for r in eligible(rows, rate):
            k, n = out.get(r["task"], (0, 0))
            out[r["task"]] = (k + bool(r["resolved"]), n + 1)
        return out

    b, t = by_task(base_rows), by_task(treat_rows)
    tasks = sorted(set(b) & set(t))
    per_task = [(task, b[task], t[task]) for task in tasks]

    def diff(sample):
        kb, nb = sum(x[1][0] for x in sample), sum(x[1][1] for x in sample)
        kt, nt = sum(x[2][0] for x in sample), sum(x[2][1] for x in sample)
        return kt / nt - kb / nb

    result = {"tasks": per_task, "unpaired": sorted(set(b) ^ set(t)), "diff": None, "bootstrap": None, "newcombe": None}
    if not per_task:
        return result
    boots = None
    if len(per_task) >= BOOT_MIN_TASKS:
        rng = random.Random(seed)
        boots = sorted(diff([rng.choice(per_task) for _ in per_task]) for _ in range(n_boot))
    kb, nb = sum(x[1][0] for x in per_task), sum(x[1][1] for x in per_task)
    kt, nt = sum(x[2][0] for x in per_task), sum(x[2][1] for x in per_task)
    better = sum(x[2][0] / x[2][1] > x[1][0] / x[1][1] for x in per_task)
    worse = sum(x[2][0] / x[2][1] < x[1][0] / x[1][1] for x in per_task)
    result.update(diff=kt / nt - kb / nb, base=(kb, nb), treat=(kt, nt), better=better, worse=worse,
                  tied=len(per_task) - better - worse, floor=kb == 0 and kt == 0, ceiling=kb == nb and kt == nt,
                  bootstrap=boots and (boots[int(0.025 * n_boot)], boots[int(0.975 * n_boot) - 1]),
                  newcombe=newcombe(kt, nt, kb, nb))
    return result


def pair_report(cells, rows):
    """Markdown for every treatment cell against its model and harness's `none` cell."""
    def usable(c):
        return c and not c.get("skipped") and not c.get("pin_mismatch")

    lines = []
    for cell in cells.values():
        treat = cell.get("treatment") or "none"
        if treat == "none":
            continue
        base = next((c for c in cells.values() if (c["model"], c["harness"], c.get("treatment") or "none")
                     == (cell["model"], cell["harness"], "none")), None)
        lines.append(f"\n### {cell['model']} / {cell['harness']}: {treat} vs none\n")
        if not (usable(cell) and usable(base)):
            lines.append("Not paired: the treatment or its baseline cell is missing, skipped, or off-pin.")
            continue
        mine = {c["job"]: [r for r in rows if r.get("job") == c["job"]] for c in (base, cell)}
        for rate, label in RATES.items():
            p = pair(mine[base["job"]], mine[cell["job"]], rate)
            lines.append(f"**Resolve rate, {label}**\n")
            if p["diff"] is None:
                lines.append("No task graded in both arms.\n")
                continue
            lines.append("| task | none k/n | " + treat + " k/n |\n|---|---|---|")
            lines += [f"| {task} | {kb}/{nb} | {kt}/{nt} |" for task, (kb, nb), (kt, nt) in p["tasks"]]
            nc = p["newcombe"]
            boot = (f"[{p['bootstrap'][0]:+.2f}, {p['bootstrap'][1]:+.2f}] ({len(p['tasks'])} tasks, {BOOT_N} resamples, seed {BOOT_SEED})"
                    if p["bootstrap"] else f"not reported ({len(p['tasks'])} paired tasks; needs {BOOT_MIN_TASKS})")
            lines.append(
                f"\nΔ = {p['treat'][0]}/{p['treat'][1]} − {p['base'][0]}/{p['base'][1]} = {p['diff']:+.2f}; "
                f"primary: task-clustered paired bootstrap 95% {boot}; "
                f"secondary: Newcombe hybrid score, trials assumed independent, [{nc[0]:+.2f}, {nc[1]:+.2f}]. "
                f"Tasks better / worse / tied: {p['better']} / {p['worse']} / {p['tied']}."
                + (" **Floor: both arms resolved nothing, so this pair cannot show an effect.**" if p["floor"] else "")
                + (" **Ceiling: both arms resolved everything, so this pair cannot show an effect.**" if p["ceiling"] else "")
                + (f" Unpaired tasks: {', '.join(p['unpaired'])}." if p["unpaired"] else "") + "\n"
            )
    return "\n".join(lines)


def table(out: Path, paired_report=False):
    trials = out / "trials.jsonl"
    rows = list(_records(trials.read_text().splitlines())) if trials.exists() else []
    lines = [
        "| model | harness | expected / observed / graded / error | interrupted (archived, re-run) | resolved / n, rate [95% Wilson]: trials with any exception excluded | resolved / n, rate [95% Wilson]: agent-caused exceptions counted as failures (infra, unknown excluded) | claimed done | terminal but newt says not done | newt verification ended: repair exhausted / incomplete | false completions | false incompletes | unrecoverable claims | exceptions: infra / agent / unknown | inference errors (ungraded) | agent timeouts | largest single-request output | ran another model | treatment declared but not observed | tokens in (n known) | tokens out (n known) | agent s median / total | out tok per agent-s |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    # The last record per job wins: a cell skipped once and run later shows the run.
    cells = {c["job"]: c for c in _records((out / "cells.jsonl").read_text().splitlines())}
    for cell in cells.values():
        mine = [r for r in rows if r.get("job", cell["job"]) == cell["job"]
                and (r["model"], r["harness"]) == (cell["model"], cell["harness"])]
        s = summarize(cell, mine)
        g = s["graded"]
        def rate(k_n):
            k, n = k_n
            if cell.get("skipped"):
                return f"— (skipped: {cell['skipped']})"
            if cell.get("pin_mismatch"):
                return f"— (pin mismatch: {','.join(cell['pin_mismatch'])})"
            return f"{k}/{n}, {k / n:.2f} [{wilson(k, n)[0]:.2f}, {wilson(k, n)[1]:.2f}]" if n else "—"

        med = f"{s['agent_s_median']:.0f}" if s["agent_s_median"] is not None else "—"
        tps = f"{s['out_tok_per_agent_s']:.1f}" if s["out_tok_per_agent_s"] is not None else "—"
        fc = f"{s['false_completions']}/{s['claimed']}" if s["claimed"] else "0/0"
        big = f"{s['max_request_output']:,}" if s["max_request_output"] is not None else "not logged"
        treat = cell.get("treatment") or "none"
        seen = "n/a" if cell["harness"] != "newt" or not cell.get("treatment_expect") else s["not_observed"]
        ended = "/".join(map(str, s["verification_ended"])) if cell["harness"] == "newt" else "n/a"
        tin, tout = (f"{t[0]:,} ({t[1]})" if t[1] else "— (0)" for t in (s["tokens_in"], s["tokens_out"]))
        lines.append(
            f"| {cell['model']} | {cell['harness']} {cell.get('harness_version') or ''} [{treat}] "
            f"| {s['expected']} / {s['observed']} / {g} / {s['errors']} | {cell.get('interrupted') or 0} | {rate(s['rate_excl'])} | {rate(s['rate_agent_fail'])} | {s['claimed']} | {s['terminal_not_done']} | {ended} | {fc} "
            f"| {s['false_incompletes']} | {s['unrecoverable_claims']} | {s['exceptions']}: {'/'.join(map(str, s['causes']))} | {s['inference_errors']} | {s['agent_timeouts']} | {big} | {s['model_mismatches']} | {seen} | {tin} "
            f"| {tout} | {med} / {s['agent_s_total']:.0f} | {tps} |"
        )
    print("\n".join(lines))
    if paired_report:
        print(pair_report(cells, rows))


if __name__ == "__main__":
    cmd, *args = sys.argv[1:]
    if cmd == "ingest":
        ingest(Path(args[0]), Path(args[1]), Path(args[2]))
    elif cmd == "cell-line":  # a skipped cell, through the same redaction as an ingested one
        write_cell(Path(args[1]), json.loads(Path(args[0]).read_text()), 0)
    elif cmd == "table":
        table(Path(args[0]), "--pair" in args[1:])
    elif cmd == "cell":
        Path(args[0]).write_text(json.dumps(build_cell(load_treatment(args[1]), args[2:])))
    elif cmd == "profile":  # writes the profile; prints the treatment's adapter env as KEY=VALUE lines
        t = load_treatment(args[0])
        Path(args[3]).write_text(render_profile(t, args[1], Path(args[2]).read_text()))
        print("\n".join(f"{k}={v}" for k, v in sorted(treatment_env(t).items())))
    elif cmd == "pin-check":
        sys.exit(pin_check(Path(args[0]), Path(args[1])))
    elif cmd == "plan":  # "<task> <attempt> <dataset path>"
        paths = {t: d["path"] for d in json.loads(Path(args[0]).read_text())["datasets"] for t in d["task_names"]}
        print("\n".join(f"{task} {k} {paths[task]}" for task, k in trial_plan(list(paths), int(args[1]))))
    elif cmd == "job-state":
        job = Path(args[0])
        dirs = [d for d in job.iterdir() if d.is_dir()] if job.is_dir() else []
        print(job_state([_json(d / "result.json") for d in dirs], exhausted=Path(str(job) + EXHAUSTED).exists()))
    elif cmd == "window":
        now = datetime.fromtimestamp(float(args[1])) if len(args) > 1 else datetime.now()
        found = window_at(parse_schedule(Path(args[0]).read_text()), now)
        if not found:
            sys.exit(1)
        print(found[0], int(found[1].timestamp()))
    elif cmd == "ledger-add":
        out, job = Path(args[0]), Path(args[1])
        path = out / LEDGER
        entries = [json.loads(line) for line in path.read_text().splitlines() if line.strip()] if path.exists() else []
        prior = ledger_total_s(entries)
        record = dict(zip(args[2::2], args[3::2]))
        results = [_json(d / "result.json") for d in job.iterdir() if d.is_dir()] if job.is_dir() else []
        spans = [_seconds((r or {}).get("agent_execution")) for r in results]
        record.update(attempt=int(record["attempt"]), wall_s=float(record["wall_s"]),
                      agent_s=next((x for x in spans if x is not None), None),
                      cumulative_wall_h=round((prior + float(record["wall_s"])) / 3600, 4))
        with open(path, "a") as f:
            f.write(json.dumps(ledger_entry(record), sort_keys=True) + "\n")
        print(record["cumulative_wall_h"])
    elif cmd == "ledger-check":
        path = Path(args[0]) / LEDGER
        entries = [json.loads(line) for line in path.read_text().splitlines() if line.strip()] if path.exists() else []
        try:
            total = ledger_total_s(entries)
        except ValueError as e:
            print(e)
            sys.exit(2)
        print(round(total / 3600, 4))
        sys.exit(3 if ceiling_reached(total, args[1]) else 0)
    elif cmd == "deadline-cancels":
        archived = Path(args[0]) / INTERRUPTED
        print(deadline_cancels([p.name for p in archived.iterdir()] if archived.is_dir() else [], args[1]))
    elif cmd == "pinned-version":
        path = Path(args[0]) / "campaign.pin.json"
        print(((json.loads(path.read_text()) if path.exists() else {}).get("harness_versions") or {}).get(args[1], ""))
    else:
        sys.exit(__doc__)
