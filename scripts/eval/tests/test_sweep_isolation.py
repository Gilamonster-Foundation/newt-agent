"""Regression checks for isolated, offline sweep self-tests."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SWEEP = Path(__file__).resolve().parents[1] / "sweep.sh"


class SweepSelfTest(unittest.TestCase):
    def test_self_test_preserves_other_sweeps(self) -> None:
        """Parallel checks used to delete each other's shared self-test directory."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            sibling = root / "self-test" / "other-run"
            sibling.parent.mkdir()
            sibling.write_text("in progress", encoding="utf-8")
            result = subprocess.run(
                ["bash", str(SWEEP), "--self-test"],
                env={**os.environ, "SWEEP_TMP_ROOT": directory},
                capture_output=True,
                text=True,
                timeout=30,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertTrue(sibling.is_file(), "cleanup removed another run's files")
            self.assertEqual(sibling.read_text(encoding="utf-8"), "in progress")


# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 00:01 EST | Date: 2026-12-27
