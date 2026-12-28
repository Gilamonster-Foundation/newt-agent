"""Protect the paired read-only member comparison from misleading results."""

from __future__ import annotations

import io
import json
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from typing import Any
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import measure_briefs as bench  # noqa: E402


class BriefComparison(unittest.TestCase):
    """#2955. All arms get one model, a fixed ceiling and isolated scratch."""

    def run_fixture(
        self, *, diverge: bool = False, fail: bool = False, write: bool = False
    ) -> list[dict[str, Any]]:
        """Drive the actual receipt parser without a network or a model."""

        def fake_run(
            args: list[str], *, cwd: Path, **kwargs: object
        ) -> subprocess.CompletedProcess[bytes]:
            events = Path(args[args.index("--events") + 1])
            slug, label = events.parent.name.rsplit("-", 1)
            task = next(row for row in bench.TASKS if row[0] == slug)
            self.assertEqual("--member-tools" in args, label == "B")
            self.assertEqual("--member-discovery" in args, label == "C")
            self.assertIn("--hermetic", args)
            self.assertIn("--confined", args)
            self.assertEqual((cwd / "index.txt").read_text(), bench.FILES["index.txt"])
            limit = Path(args[args.index("--member-caveats") + 1])
            self.assertEqual(json.loads(limit.read_text())["fs_write"], {"only": []})
            assigned = label == "B"
            tools = list(bench.ASSIGNED)
            if not assigned:
                tools.append("tool_search")
            loadout = {
                "id": label if diverge or assigned else "A",
                "tools": dict.fromkeys(tools, "fixture"),
            }
            result = {
                "kind": "member_end",
                "end": "failed" if fail else "completed",
                "reply": task[2],
                "model": "fixture",
                "tokens_in": 2,
                "tokens_out": 1,
                "write_calls": int(write),
                "tool_calls": 1,
            }
            events.write_text(
                json.dumps({"kind": "member_loadout", "loadout": loadout})
                + "\n"
                + json.dumps(result)
            )
            return subprocess.CompletedProcess(args, 0)

        buf = io.StringIO()
        with (
            tempfile.TemporaryDirectory() as tmp,
            redirect_stdout(buf),
            patch.object(subprocess, "run", side_effect=fake_run),
        ):
            bench.compare(Path("newt"), Path(tmp), "http://localhost", "fixture")
        return [json.loads(line) for line in buf.getvalue().splitlines()]

    def test_rotated_pairs_and_total_token_cost(self) -> None:
        lines = self.run_fixture()
        self.assertEqual(
            "".join(row["arm"] for row in lines[:-3]), "".join(bench.ORDER)
        )
        self.assertEqual(len(set(bench.ORDER)), 6)
        for row in lines[-3:]:
            self.assertEqual(
                (row["n"], row["correct"], row["total_tokens"]), (6, 6, 18)
            )

    def test_only_clean_finishes_count(self) -> None:
        for row in self.run_fixture(fail=True)[-3:]:
            self.assertEqual(row["correct"], 0)

    def test_authority_changes_and_writes_invalidate_the_comparison(self) -> None:
        with self.assertRaisesRegex(RuntimeError, "identical grants"):
            self.run_fixture(diverge=True)
        with self.assertRaisesRegex(RuntimeError, "unexpected write"):
            self.run_fixture(write=True)

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 11:56 EST | Date: 2026-12-27
