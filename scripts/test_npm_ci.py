"""Keep installer coverage on all three systems with one macOS runner in CI."""

from pathlib import Path
import unittest

import yaml

WORKFLOW = Path(__file__).resolve().parents[1] / ".github/workflows/ci.yml"


class InstallerCI(unittest.TestCase):
    def test_installer_runs_once_per_os_even_after_a_rust_failure(self) -> None:
        """A separate Mac installer job could spend hours waiting for a runner."""
        jobs = yaml.safe_load(WORKFLOW.read_text())["jobs"]
        matrix = jobs["test-npm"]
        self.assertEqual(matrix["runs-on"], "${{ matrix.os }}")
        self.assertEqual(
            matrix["strategy"]["matrix"], {"os": ["ubuntu-latest", "windows-latest"]}
        )
        self.assertFalse(matrix["strategy"]["fail-fast"])
        self.assertEqual(jobs["macos"]["runs-on"], "macos-latest")

        tests = [
            (key, step)
            for key, job in jobs.items()
            for step in job.get("steps", [])
            if step.get("run") == "npm --prefix npm test"
        ]
        self.assertCountEqual([key for key, _ in tests], ["test-npm", "macos"])
        for key, test in tests:
            job = jobs[key]
            self.assertNotIn("if", job)
            steps = job["steps"]
            node = next(
                step
                for step in steps[: steps.index(test)]
                if step.get("uses", "").startswith("actions/setup-node@")
            )
            self.assertEqual(node["with"]["node-version"], "22")
            for entry in (job, node, test):
                self.assertFalse(entry.get("continue-on-error"))
            if key == "macos":
                self.assertNotIn("strategy", job)
                self.assertEqual(node["if"], "${{ !cancelled() }}")
                ready = f"steps.{node['id']}.outcome == 'success'"
                self.assertEqual(test["if"], "${{ !cancelled() && " + ready + " }}")
            else:
                self.assertNotIn("if", test)
                self.assertNotIn("if", node)


if __name__ == "__main__":
    unittest.main()

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 21:52 EST | Date: 2026-12-27
