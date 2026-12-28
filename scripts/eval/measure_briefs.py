#!/usr/bin/env python3
"""Compare full, assigned and search-first read-only member tools (#2955)."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

FILES = {
    "release.txt": "preview build: G7H9\ncurrent build: R42F\n",
    "index.txt": "current: buildings/blue.txt\nhistorical: buildings/gray.txt\n",
    "buildings/blue.txt": "bay: ELDER\nowner: FOSS\n",
    "buildings/gray.txt": "bay: QUARTZ\nowner: EVER\n",
    "regions/east/shipping.txt": "seal: SAGE-19\n",
    "regions/west/shipping.txt": "seal: AMBER-82\n",
    "services/relay.cfg": "flights=5\nmonitor=NARROW-5\n",
    "services/sender.cfg": "flights=7\nmonitor=DRAFT-1\n",
    "vendors/fox.txt": "status: seasonal\nkey: PEAR-21\n",
    "vendors/owl.txt": "status: principal\nkey: MILO-09\n",
    "claims/blue.claim": "STONE-2\n",
    "claims/green.invoice": "YELLOW-8\n",
}
TASKS = (
    ("release", "What is the current build in release.txt?", "R42F"),
    ("index", "What bay is recorded in the current file named by index.txt?", "ELDER"),
    ("seal", "Which seal is recorded under the west region of regions?", "AMBER-82"),
    (
        "monitor",
        "Which monitor in services belongs to the service with 7 flights?",
        "DRAFT-1",
    ),
    ("vendor", "What is the key for the principal vendor under vendors?", "MILO-09"),
    ("claim", "What is the text in the only .claim file under claims?", "STONE-2"),
)
ASSIGNED = ("read_file", "list_dir", "grep")
ORDER = ("ABC", "BCA", "CAB", "CBA", "BAC", "ACB")


def sample(
    binary: Path,
    root: Path,
    workspace: Path,
    endpoint: str,
    model: str,
    label: str,
    task: tuple[str, str, str],
) -> dict[str, Any]:
    """Keep all inputs, settings and filesystem authority fixed across arms."""
    slug, question, answer = task
    run = root / f"{slug}-{label}"
    config, home, scratch = run / "config", run / "home", run / "tmp"
    for path in (config, home, scratch):
        path.mkdir(parents=True)
    (config / "config.toml").write_text(
        'default_backend = "local"\n[[backends]]\nname = "local"\nkind = "openai"\n'
        f"endpoint = {json.dumps(endpoint)}\nmodel = {json.dumps(model)}\n"
        '[tool_exposure]\nprofile = "full"\n',
        encoding="utf-8",
    )
    prompt = run / "task.txt"
    prompt.write_text(
        f"Inspect the workspace using your tools. {question} "
        "Return only the exact value, without formatting.\n",
        encoding="utf-8",
    )
    events = run / "events.jsonl"
    args = [
        str(binary),
        "headless",
        "--member",
        "--confined",
        "--hermetic",
        "--ephemeral",
        "--cwd",
        str(workspace),
        "--config-dir",
        str(config),
        "--instruction-file",
        str(prompt),
        "--events",
        str(events),
        "--member-caveats",
        str(root / "limits.json"),
        "--max-rounds",
        "12",
        "--context-window",
        "16384",
        "--prompt-preset",
        "headless",
    ]
    if label == "B":
        args.extend(["--member-tools", ",".join(ASSIGNED)])
    elif label == "C":
        args.append("--member-discovery")
    env = dict(
        PATH=os.defpath,
        HOME=str(home),
        TMPDIR=str(scratch),
        LANG="C.UTF-8",
        TERM="dumb",
        NO_COLOR="1",
    )
    # A member ends if its shepherd disappears. Keep the parent end open.
    reader, writer = os.pipe()
    try:
        with (run / "newt.log").open("wb") as log:
            rc = subprocess.run(
                args,
                stdin=reader,
                stdout=log,
                stderr=log,
                cwd=workspace,
                env=env,
                timeout=480,
                check=False,
            ).returncode
    finally:
        os.close(reader)
        os.close(writer)
    if not events.exists():
        raise RuntimeError(f"{slug}-{label} did not write a receipt (exit {rc})")
    lines = [json.loads(line) for line in events.read_text().splitlines() if line]
    (loadout,) = [x["loadout"] for x in lines if x.get("kind") == "member_loadout"]
    end = lines[-1]
    if end.get("kind") != "member_end" or end["write_calls"]:
        raise RuntimeError("missing member result or unexpected write")
    if label == "B" and set(loadout["tools"]) != set(ASSIGNED):
        raise RuntimeError("unexpected assignment")
    if label != "B" and len(loadout["tools"]) <= len(ASSIGNED):
        raise RuntimeError("expected the full permitted catalog")
    if end["model"] != model:
        raise RuntimeError("unexpected served model")
    return dict(
        case=slug,
        arm=label,
        model=end["model"],
        end=end.get("end"),
        ok=rc == 0
        and end.get("end") == "completed"
        and end["reply"].strip() == answer
        and end["tool_calls"] > 0,
        tools=len(loadout["tools"]),
        loadout=loadout["id"],
        calls=end["tool_calls"],
        tokens_in=end["tokens_in"],
        tokens_out=end["tokens_out"],
    )


def compare(binary: Path, root: Path, endpoint: str, model: str) -> None:
    """Rotate all six arm orders. Report completions and total input plus output."""
    workspace = root / "data"
    workspace.mkdir()
    for name, contents in FILES.items():
        file = workspace / name
        file.parent.mkdir(exist_ok=True, parents=True)
        file.write_text(contents, encoding="utf-8")
    limits = dict(
        fs_read={"only": [str(workspace)]},
        fs_write={"only": []},
        exec={"only": []},
        net={"only": []},
        max_calls="unlimited",
        valid_for_generation="all",
    )
    (root / "limits.json").write_text(json.dumps(limits), encoding="utf-8")
    rows = []
    for task, order in zip(TASKS, ORDER):
        batch = {}
        for label in order:
            row = sample(binary, root, workspace, endpoint, model, label, task)
            print(json.dumps(row), flush=True)
            batch[label] = row["loadout"]
            rows.append(row)
        if batch["A"] != batch["C"] or batch["B"] == batch["A"]:
            raise RuntimeError(
                "expected A and C to have identical grants and B to differ"
            )
    if any((workspace / f).read_text() != contents for f, contents in FILES.items()):
        raise RuntimeError("workspace changed")
    for arm in "ABC":
        group = [r for r in rows if r["arm"] == arm]
        tokens = sum(r["tokens_in"] + r["tokens_out"] for r in group)
        print(
            json.dumps(
                dict(
                    arm=arm,
                    n=len(group),
                    correct=sum(r["ok"] for r in group),
                    total_tokens=tokens if all(r["tokens_in"] for r in group) else None,
                )
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("model")
    parser.add_argument("--keep", type=Path, help="New private directory for traces")
    options = parser.parse_args()
    origin = os.environ["NEWT_REHEARSAL_ENDPOINT"].rstrip("/")
    parsed = urlsplit(origin)
    if (
        parsed.scheme not in ("http", "https")
        or not parsed.hostname
        or parsed.username
        or parsed.password
        or parsed.path
        or parsed.query
        or parsed.fragment
    ):
        parser.error(
            "NEWT_REHEARSAL_ENDPOINT must be an HTTP(S) origin without credentials"
        )
    if options.keep:
        options.keep.mkdir(mode=0o700)
        compare(options.binary.resolve(), options.keep.resolve(), origin, options.model)
    else:
        with tempfile.TemporaryDirectory() as temp:
            compare(
                options.binary.resolve(), Path(temp).resolve(), origin, options.model
            )

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:56 EST | Date: 2026-12-27
