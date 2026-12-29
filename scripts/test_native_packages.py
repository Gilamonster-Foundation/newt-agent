"""Keep the private Unix command pack when repackaging a release archive."""

import posixpath
import re
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
PRIVATE = "/usr/lib/newt-agent"
TOOLS = f"{PRIVATE}/tools"
HOSTS = ("newt", "newt-mcp-server")


class NativePackages(unittest.TestCase):
    def test_linux_installs_public_links_beside_private_tools(self) -> None:
        """The deb and rpm used to drop tools when copying just the two hosts."""
        config = yaml.safe_load((ROOT / "packaging/nfpm.yaml").read_text())
        files = {entry["dst"]: entry for entry in config["contents"]}
        public = {path for path in files if path.startswith("/usr/bin/")}
        self.assertEqual(public, {f"/usr/bin/{name}" for name in HOSTS})
        for name in HOSTS:
            link = files[f"/usr/bin/{name}"]
            self.assertEqual(link.get("type"), "symlink")
            self.assertFalse(posixpath.isabs(link["src"]))
            target = posixpath.normpath(posixpath.join("/usr/bin", link["src"]))
            self.assertEqual(target, f"{PRIVATE}/{name}")
            self.assertEqual(files[target]["src"], f"./staging/{name}")

        installer = (ROOT / "scripts/unix/install-carried-tools.sh").read_text()
        applets = re.search(r"for tool in (.+?); do", installer)[1].split()
        binaries = {"newt-carried-tools", "brush", "rg"}
        notices = {
            "LICENSE-uutils",
            "ripgrep-COPYING",
            "ripgrep-LICENSE-MIT",
            "ripgrep-UNLICENSE",
        }
        self.assertEqual(
            {path for path in files if path.startswith(f"{TOOLS}/")},
            {f"{TOOLS}/{name}" for name in binaries.union(applets, notices)},
        )
        for name in binaries | notices:
            entry = files[f"{TOOLS}/{name}"]
            self.assertEqual(entry["src"], f"./staging/tools/{name}")
            if name in binaries:
                self.assertEqual(entry["file_info"]["mode"], 0o755)
        for name in applets:
            entry = files[f"{TOOLS}/{name}"]
            self.assertEqual(entry["type"], "symlink")
            self.assertEqual(entry["src"], "newt-carried-tools")

    def test_homebrew_shares_one_private_layout_on_both_platforms(self) -> None:
        """Linux omitted tools, and macOS put the private directory in bin."""
        formula = (ROOT / "packaging/homebrew/newt.rb.tmpl").read_text()
        install = formula.split("def install", 1)[1].split("test do", 1)[0]
        self.assertNotIn("OS.", install)
        self.assertIn('libexec.install "newt", "newt-mcp-server", "tools"', install)
        self.assertIn(
            'bin.install_symlink libexec/"newt", libexec/"newt-mcp-server"', install
        )
        self.assertNotIn("bin.install ", install)
        self.assertIn('/brush" -c', formula.split("test do", 1)[1])


if __name__ == "__main__":
    unittest.main()

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:43 EST | Date: 2026-12-28
