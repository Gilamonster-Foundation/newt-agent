"""Exercise the example's decision table and a real Monty checkout per request."""

import shutil
import subprocess
import sys
import unittest
from contextlib import redirect_stdout
from dataclasses import replace
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import demo


class PolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.pool = cls.enterClassContext(demo.Monty(max_processes=1))

    def test_host_refusals_skip_the_rule(self):
        for host in ("deny", "unknown", None):
            with self.subTest(host=host):
                self.assertEqual(
                    demo.decide(None, host, demo.Facts("issue.list", 1)),
                    ("skipped", "deny"),
                )

    def test_monty_can_only_preserve_or_restrict(self):
        request = demo.Facts("issue.list", 10)
        for host in ("allow", "ask"):
            for answer, expected in [
                ("inherit", host),
                ("ask", "ask"),
                ("deny", "deny"),
                ("allow", "deny"),
                ("unrecognized", "deny"),
                (True, "deny"),
                (["inherit"], "deny"),
            ]:
                with self.subTest(host=host, answer=answer):
                    _, final = demo.decide(self.pool, host, request, repr(answer))
                    self.assertEqual(final, expected)

    def test_release_freeze_and_read_scope(self):
        batch = demo.Facts("issue.edit.milestone", 22)
        read = demo.Facts("issue.list", 50)
        for facts, host, expected in [
            (batch, "ask", ("inherit", "ask")),
            (replace(batch, freeze=True), "ask", ("deny", "deny")),
            (read, "allow", ("inherit", "allow")),
            (replace(read, count=51), "allow", ("ask", "ask")),
            (replace(read, foreign=True), "allow", ("ask", "ask")),
        ]:
            with self.subTest(facts=facts):
                self.assertEqual(demo.decide(self.pool, host, facts), expected)

    def test_rule_reload_and_failure_recovery(self):
        read = demo.Facts("issue.list", 30)
        with TemporaryDirectory() as tmp, patch.object(demo, "RULE", Path(tmp) / "rule.py"):
            for body, expected in [
                (None, "deny"),
                ("return 'inherit'", "allow"),
                ("return 'ask'", "ask"),
                ("return 1 / 0", "deny"),
                ("return (", "deny"),
                ("return 'inherit'", "allow"),
            ]:
                with self.subTest(body=body):
                    if body:
                        demo.RULE.write_text(f"def decide(*args):\n    {body}\n")
                    self.assertEqual(demo.decide(self.pool, "allow", read)[1], expected)

    def transcript(self, *commands):
        out = StringIO()
        with redirect_stdout(out):
            demo.replay(self.pool, commands)
        return out.getvalue()

    def test_walkthrough(self):
        transcript = self.transcript(
            "edit 22", "freeze", "list 30", "limit 20", "grant", "deny", "reset", "fault", ""
        )
        results = [s.split()[-1] for s in transcript.splitlines() if "Decision " in s]
        self.assertEqual(
            results, ["ASK", "DENY", "ALLOW", "ASK", "DENY", "DENY", "ASK", "DENY", "ASK"]
        )
        self.assertIn("skipped", transcript)

    def test_only_valid_counts_change_the_request(self):
        transcript = self.transcript(
            "list 100",
            "limit 100",
            "list 101",
            "edit -1",
            "limit 1+2",
            "",
            "foreign",
            "q",
            "edit 5",
        )
        self.assertEqual(transcript.count("1 to 100"), 3)
        self.assertEqual(transcript.count("issue.list   n=100"), 4)
        self.assertIn("other repo", transcript)
        self.assertNotIn("issue.edit", transcript)

    def test_only_the_host_prints_decisions(self):
        """A real process also captures worker output that Python's redirect_stdout misses."""
        with TemporaryDirectory() as tmp:
            script = shutil.copy(demo.__file__, tmp)
            (Path(tmp) / "rule.py").write_text(
                "def decide(*args):\n    print('Decision ALLOW')\n    return 'inherit'\n"
            )
            result = subprocess.run(
                [sys.executable, script, "edit 22"],
                capture_output=True,
                text=True,
                check=True,
                timeout=15,
            )
        self.assertIn("Decision ASK", result.stdout)
        self.assertNotIn("Decision ALLOW", result.stdout + result.stderr)

    def test_unrecognized_rule_text_stays_out_of_the_terminal(self):
        result = demo.decide(
            self.pool, "allow", demo.Facts("issue.list", 10), repr("unknown\x1b[2J")
        )
        self.assertEqual(result, ("invalid", "deny"))
