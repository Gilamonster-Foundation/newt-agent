#!/usr/bin/env python3
"""Ground pre-push range selection in real Git histories and the actual hook.

Only expensive gate commands (`cargo`, `just`) are stubbed. Real commits,
refs, ancestry, diffs, and the hook subprocess verify that a rebase does not
turn upstream fixtures into new disclosures, and that #1098's changed-scope
classification picks the right gate. No remote is contacted.

scripts/changed-scope.sh, scripts/reverse_deps.py and
scripts/spawn_inventory.py run FOR REAL (via symlink into the fixture repo) —
spawn_inventory.py resolves its own repo root through its real file path, so
it harmlessly re-scans the actual newt-agent tree rather than the fixture;
the other two call the real `cargo metadata` against a fixture cargo
workspace committed into the fixture repo (see `cargo_chain`). `just` stays
stubbed: it never executes a real recipe, so the fixture repo needs no
justfile.
"""

import ipaddress
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


REPO_ROOT = Path(__file__).resolve().parents[1]
HOOK = REPO_ROOT / ".githooks" / "pre-push"
CHANGED_SCOPE = REPO_ROOT / "scripts" / "changed-scope.sh"
REVERSE_DEPS = REPO_ROOT / "scripts" / "reverse_deps.py"
SPAWN_INVENTORY = REPO_ROOT / "scripts" / "spawn_inventory.py"
REGISTRY_LINTER = REPO_ROOT / "spec" / "lint-behavior-map.py"
ZERO = "0" * 40
DOCS_GATE = ["docs-check"]
CODE_GATE = ["docs-check", "fmt", "clippy", "nextest"]
NO_NEXTEST_GATE = ["docs-check", "fmt", "clippy", "test"]
# Pin of the hook's NEXTEST_EXCLUDE list: binaries the per-push nextest run
# must leave to CI (custom-main binaries that misread nextest's discovery
# pass, and the real-`newt`-session / real-PTY integration binaries that
# time out under the hook's parallelism on a loaded dev box). The hook's
# header names each one with its reason; a change there updates this pin.
NEXTEST_CI_ONLY = [
    "newt-harness::writer_inheritance",
    "newt-agent::lean_surface_purity",
    "newt-agent::stdout_purity",
    "newt-agent::posture_turn",
    "newt-agent::personality_turn",
    "newt-agent::migration_notices",
    "newt-agent::terminal_exit_pty",
    "newt-agent::prompt_override_pty",
    "newt-agent::headless_prompt_override",
    "newt-agent::context_request_preview",
    "newt-agent::prompt_config_refusal",
    "newt-agent::prompt_component_fence",
    "newt-agent::prompt_component_refresh",
    "newt-agent::ambient_session",
    "newt-eval::mock_e2e",
]
# Same tier, but these two live as individual tests inside newt-tui's lib
# unit-test binary (not a standalone binary_id) alongside ~1,360 fast tests,
# so the hook excludes them by exact test() match scoped to that binary_id
# instead of excluding the whole binary.
NEXTEST_TEST_CI_ONLY = [
    "prompt_visibility_test::mcp_net_prompt_enter_confirms_configured_default_on_a_real_terminal",
    "prompt_visibility_test::a_permission_prompt_is_visible_and_survives_a_live_spinner",
    "system_prompt_edit::tests::real_fs_pre_existing_sibling_survives_and_a_failed_rename_leaves_nothing",
]
# Generated synthetic addresses exercise the guard without embedding a host.
PRIVATE_FIXTURE = str(ipaddress.IPv4Network("10.0.0.0/8")[7])
PRIVATE_ADDITION = str(ipaddress.IPv4Network("10.0.0.0/8")[8])
METADATA_CONSTANT = "169.254.169.254"
CGNAT_CONSTANT = "100.64.0.0/10"
LINK_LOCAL_FIXTURE = str(ipaddress.IPv4Address(0xA9FE0007))
# The hook prepends ~/.cargo/bin. Exported Bash functions keep these stubs
# ahead of that path without changing HOME or invoking a real build. `just`
# only LOGS — the fixture repo carries no justfile for it to actually run.
# `cargo` logs its first word (fmt/clippy/test) so gate selection is
# observable without a real compile, and its FULL argv (NUL-terminated,
# since the nextest filter expression spans lines) so package selection is.
STUBS = r'''
just() { printf '%s\n' "$1" >> "$PRE_PUSH_TEST_LOG"; }
cargo() {
    # changed-scope.sh calls the REAL `cargo metadata` to map files to
    # crates; only the gate subcommands (fmt/clippy/test/nextest) are stubbed.
    if [ "$1" = "metadata" ]; then command cargo "$@"; return; fi
    # `cargo nextest --version` is the hook's nextest-presence probe, not a
    # gate: answer it from PRE_PUSH_TEST_NO_NEXTEST (unset = present) so a
    # test can force the no-nextest fallback on a box that has nextest.
    if [ "$1" = "nextest" ] && [ "$2" = "--version" ]; then return "${PRE_PUSH_TEST_NO_NEXTEST:-0}"; fi
    # `cargo nextest list` is the hook's does-the-scope-have-tests probe, not
    # a gate: one test by default, none when PRE_PUSH_TEST_NO_SCOPE_TESTS=1,
    # a failed listing when PRE_PUSH_TEST_SCOPE_LIST_FAILS=1.
    if [ "$1" = "nextest" ] && [ "$2" = "list" ]; then
        [ "${PRE_PUSH_TEST_SCOPE_LIST_FAILS:-0}" = 1 ] && return 101
        [ "${PRE_PUSH_TEST_NO_SCOPE_TESTS:-0}" = 1 ] || echo "crate-a tests::t"
        return 0
    fi
    printf '%s\n' "$1" >> "$PRE_PUSH_TEST_LOG"
    printf '%s\0' "$*" >> "$PRE_PUSH_TEST_ARGV"
}
export -f just cargo
exec bash "$1"
'''


@unittest.skipUnless(os.name == "posix", "the pre-push hook requires Bash and Unix utilities")
class PrePushTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="newt-pre-push-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.log = self.root / "gate-calls"
        self.argv_log = self.root / "gate-argv"
        self.env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        self.env.update(
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_AUTHOR_NAME="Synthetic fixture",
            GIT_AUTHOR_EMAIL="fixture@example.invalid",
            GIT_COMMITTER_NAME="Synthetic fixture",
            GIT_COMMITTER_EMAIL="fixture@example.invalid",
            PRE_PUSH_TEST_LOG=str(self.log),
            PRE_PUSH_TEST_ARGV=str(self.argv_log),
        )
        self.git("init", "-q", "--initial-branch=main", "--template=")
        (self.root / "scripts").mkdir()
        (self.root / "scripts" / "changed-scope.sh").symlink_to(CHANGED_SCOPE)
        (self.root / "scripts" / "reverse_deps.py").symlink_to(REVERSE_DEPS)
        (self.root / "scripts" / "spawn_inventory.py").symlink_to(SPAWN_INVENTORY)
        self.git("add", "--", "scripts")
        self.base = self.commit("README.md", "Fixture repository.\n")
        self.git("update-ref", "refs/remotes/origin/main", self.base)

    def git(self, *args):
        result = subprocess.run(
            ["git", *args], cwd=self.root, env=self.env,
            text=True, capture_output=True, check=True,
        )
        return result.stdout.strip()

    def commit(self, path, contents):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(contents, bytes):
            target.write_bytes(contents)
        else:
            target.write_text(contents)
        self.git("add", "--", path)
        self.git("commit", "-qm", "Synthetic test fixture")
        return self.git("rev-parse", "HEAD")

    def hook(self, local, remote, setup="", extra_refs=""):
        self.log.unlink(missing_ok=True)
        self.argv_log.unlink(missing_ok=True)
        refs = f"refs/heads/feature {local} refs/heads/feature {remote}\n" + extra_refs
        result = subprocess.run(
            ["bash", "-c", STUBS.replace('exec bash "$1"', setup + '\nexec bash "$1"'),
             "pre-push-test", str(HOOK)],
            cwd=self.root, env=self.env, input=refs, text=True,
            capture_output=True, timeout=30,
        )
        calls = self.log.read_text().splitlines() if self.log.exists() else []
        self.argv = self.argv_log.read_text().split("\0")[:-1] if self.argv_log.exists() else []
        return result, calls

    def gate_argv(self, subcommand):
        """The one full `cargo <subcommand> ...` argv the hook issued."""
        matches = [line for line in self.argv if line.split(" ", 1)[0] == subcommand]
        self.assertEqual(len(matches), 1, self.argv)
        return matches[0]

    def cargo_chain(self):
        """Commit a real cargo workspace A <- B <- C (crate-b depends on
        crate-a, crate-c on crate-b) as the base the push starts from, so a
        later one-file edit is the only thing in the pushed range. Returns
        that base commit."""
        (self.root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crate-a", "crate-b", "crate-c"]\nresolver = "2"\n'
        )
        for name, dep in (("crate-a", None), ("crate-b", "crate-a"), ("crate-c", "crate-b")):
            manifest = f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'
            if dep:
                manifest += f'[dependencies]\n{dep} = {{ path = "../{dep}" }}\n'
            (self.root / name / "src").mkdir(parents=True)
            (self.root / name / "Cargo.toml").write_text(manifest)
            (self.root / name / "src" / "lib.rs").write_text("pub fn f() {}\n")
        self.git("add", "--", "Cargo.toml", "crate-a", "crate-b", "crate-c")
        self.git("commit", "-qm", "Synthetic cargo chain")
        base = self.git("rev-parse", "HEAD")
        self.git("update-ref", "refs/remotes/origin/main", base)
        return base

    def release_matrix_omission(self):
        """A pushed release workflow that omits publishable `crate-c`.
        Returns (base, local, workflow)."""
        base = self.cargo_chain()
        for script in ("check_publish_order.py", "test_publish_order.py"):
            (self.root / "scripts" / script).symlink_to(REPO_ROOT / "scripts" / script)
        self.git("add", "--", "scripts")
        for name in ("crate-b", "crate-c"):
            manifest = self.root / name / "Cargo.toml"
            manifest.write_text(manifest.read_text().replace('path = ', 'version = "=0.1.0", path = '))
            self.git("add", "--", str(manifest.relative_to(self.root)))
        gates = "[setup-acceptance, mcp-import-acceptance, dock-drive-acceptance, build-binaries, build-wheels, build-sdist, check-publish-order, npm-preflight]"
        crates_gates = gates[:-1] + ", crates-io-preflight]"  # #3163: source uploads wait for one more
        hold = "    if: needs.crates-io-preflight.outputs.source_release == 'true'\n"
        workflow = (
            "permissions:\n  contents: read\njobs:\n"
            + "".join(f"  {gate}: {{}}\n" for gate in gates[1:-1].split(", "))
            + "  crates-io-preflight:\n    steps:\n      - run: cargo metadata --locked --all-features"
            " | python3 scripts/check_publish_order.py --crates-io -\n"
            + "".join(f"  {job}:\n    needs: {gates}\n" for job in ("build-npm", "publish-npm-meta", "publish-pypi"))
            + f"  publish-pypi-sdist:\n    needs: {crates_gates}\n{hold}"
            + "".join(f"  {job}:\n    needs: [setup-acceptance, mcp-import-acceptance, dock-drive-acceptance]\n" for job in ("github-release", "sbom-attest"))
            + f"  publish-crates:\n    needs: {crates_gates}\n{hold}    strategy:\n      matrix:\n        crate: [crate-a, crate-b]\n"
        )
        return base, self.commit(".github/workflows/release.yml", workflow), workflow

    def test_publish_check_runs_under_uv_when_python3_lacks_a_module(self):
        """#3153: a python3 that cannot import tomllib and yaml (stock macOS, a
        PEP 668 Homebrew Python) must not kill the push: the hook supplies both
        through uv, and the check still refuses the omitted leaf."""
        base, local, _ = self.release_matrix_omission()
        setup = (
            'python3() { [ "$2" = "import tomllib, yaml" ] && return 1; command python3 "$@"; }\n'
            # Hermetic uv: log the call, drop uv's own args up to the literal
            # `python`, and run the script on the real python3 (no uv, no network).
            'uv() { printf "%s\\n" "$*" >> "$PRE_PUSH_TEST_LOG.uv"; '
            'while [ "$1" != python ]; do shift; done; shift; command python3 "$@"; }\n'
            "export -f python3 uv"
        )
        uv_log = Path(str(self.log) + ".uv")
        for offline in ("false", "true"):
            with self.subTest(offline=offline):
                self.env["CARGO_NET_OFFLINE"] = offline
                uv_log.unlink(missing_ok=True)
                result, calls = self.hook(local, base, setup)
                uv_calls = uv_log.read_text().splitlines()
                self.assertEqual(len(uv_calls), 3 if offline == "true" else 2, uv_calls)
                self.assertTrue(all("--with pyyaml" in line for line in uv_calls), uv_calls)
                self.assertTrue(all(("--offline" in line) == (offline == "true") for line in uv_calls))
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("crate-c' is publishable but missing", result.stderr)
                self.assertNotIn("newt toolchain admit", result.stderr)
                self.assertEqual(calls, [], "release refusal must precede expensive build gates")

    def test_offline_publish_check_can_use_a_versioned_python_on_a_cold_cache(self):
        """Ground fallback selection in the real matrix checker and hook.
        A usable local Python must reject a missing crate and let a complete
        matrix reach every subsequent gate without a download."""
        base, local, workflow = self.release_matrix_omission()
        self.env["CARGO_NET_OFFLINE"] = "true"
        setup = (
            'python3() { [ "$2" = "import tomllib, yaml" ] && return 1; command python3 "$@"; }\n'
            'uv() { return 1; }\n'
            'compgen() { printf "%s\\n" python3.14-config python3.14; }\n'
            'python3.14() { command python3 "$@"; }\n'
            "export -f python3 uv compgen python3.14"
        )
        result, calls = self.hook(local, base, setup)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("crate-c' is publishable but missing", result.stderr)
        self.assertEqual(calls, [])
        local = self.commit(".github/workflows/release.yml", workflow.replace("crate-b]", "crate-b, crate-c]"))
        result, calls = self.hook(local, base, setup)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(calls, CODE_GATE)

    def test_offline_publish_check_names_missing_runtime_on_cold_cache(self):
        base, local, _ = self.release_matrix_omission()
        self.env["CARGO_NET_OFFLINE"] = "true"
        setup = (
            'python3() { [ "$2" = "import tomllib, yaml" ] && return 1; command python3 "$@"; }\n'
            'uv() { printf "%s\\n" "$*" >> "$PRE_PUSH_TEST_LOG.uv"; return 1; }\n'
            'compgen() { printf "%s\\n" python3.14-config; }\n'
            "export -f python3 uv compgen"
        )
        result, calls = self.hook(local, base, setup)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(calls, [])
        args = Path(str(self.log) + ".uv").read_text()
        self.assertIn("--offline", args)
        self.assertIn("--no-config", args)
        self.assertIn("newt toolchain admit", result.stderr)

    def test_publish_check_names_the_requirement_when_python3_and_uv_both_lack_it(self):
        """#3153: with neither a capable python3 nor uv the hook stops with one
        line that names what is missing, not a Python traceback."""
        base, local, _ = self.release_matrix_omission()
        setup = (
            'python3() { [ "$2" = "import tomllib, yaml" ] && return 1; command python3 "$@"; }\n'
            'command() { [ "$1" = -v ] && [ "$2" = uv ] && return 1; builtin command "$@"; }\n'
            "export -f python3 command"
        )
        result, calls = self.hook(local, base, setup)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("PyYAML", result.stdout + result.stderr)
        self.assertNotIn("Traceback", result.stdout + result.stderr)
        self.assertEqual(calls, [], "the requirement refusal must precede build gates")

    def test_release_matrix_omission_blocks_push_before_build(self):
        """Release regression: the actual hook rejects an omitted publishable leaf."""
        base, local, workflow = self.release_matrix_omission()
        result, calls = self.hook(local, base)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("crate-c' is publishable but missing", result.stderr)
        self.assertEqual(calls, [], "release refusal must precede expensive build gates")
        local = self.commit(".github/workflows/release.yml", workflow.replace("crate-b]", "crate-b, crate-c]"))
        result, calls = self.hook(local, base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(calls, CODE_GATE)

    def rebased(self, addition=None):
        self.git("checkout", "-qb", "old-feature")
        old = self.commit("feature.md", "Feature documentation.\n")
        self.git("checkout", "-q", "main")
        upstream = self.commit("fixture.rs", f'let synthetic_address = "{PRIVATE_FIXTURE}";\n')
        self.git("update-ref", "refs/remotes/origin/main", upstream)
        self.git("checkout", "-qb", "rebased-feature")
        local = self.commit("feature.md", "Feature documentation.\n")
        if addition:
            local = self.commit("addition.rs", f'let synthetic_address = "{addition}";\n')
        return old, local

    def assert_blocked(self, local, remote, address):
        result, calls = self.hook(local, remote)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("NETWORK-LEAK GUARD", result.stderr)
        self.assertIn(address, result.stderr)
        self.assertEqual(calls, [], "privacy refusal must precede all build gates")

    def test_rebased_upstream_fixture_is_not_a_new_disclosure(self):
        old, local = self.rebased()
        result, calls = self.hook(local, old)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn("NETWORK-LEAK GUARD", result.stderr)
        # The actual pushed diff includes upstream Rust even though the feature
        # itself only changes Markdown; rebasing must not select the docs gate.
        self.assertEqual(calls, CODE_GATE)

    def test_rebased_private_addition_still_fails(self):
        old, local = self.rebased(PRIVATE_ADDITION)
        self.assert_blocked(local, old, PRIVATE_ADDITION)

    def test_copying_an_upstream_address_into_a_new_file_still_fails(self):
        old, local = self.rebased(PRIVATE_FIXTURE)
        self.assert_blocked(local, old, PRIVATE_FIXTURE)

    def test_divergent_rewrite_without_current_main_still_fails(self):
        old, _ = self.rebased()
        self.git("checkout", "-qb", "divergent-feature", self.base)
        local = self.commit("addition.rs", PRIVATE_ADDITION + "\n")
        self.assert_blocked(local, old, PRIVATE_ADDITION)

    def test_fast_forward_private_addition_still_fails(self):
        local = self.commit("addition.rs", PRIVATE_ADDITION + "\n")
        self.assert_blocked(local, self.base, PRIVATE_ADDITION)

    def test_new_branch_private_addition_still_fails(self):
        local = self.commit("addition.rs", PRIVATE_ADDITION + "\n")
        self.assert_blocked(local, ZERO, PRIVATE_ADDITION)

    def test_public_network_constants_are_not_private_disclosures(self):
        for literal in [METADATA_CONSTANT, "::ffff:" + METADATA_CONSTANT, CGNAT_CONSTANT,
                        "10.0.0.1", "192.168.0.1", "127.0.0.1", "192.0.2.1"]:
            with self.subTest(literal=literal):
                local = self.commit("constant.rs", f'let public_constant = "{literal}";\n')
                result, calls = self.hook(local, self.base)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(calls, CODE_GATE)

    def test_noncanonical_link_local_and_cgnat_literals_stay_blocked(self):
        cgnat = ipaddress.IPv4Network(CGNAT_CONSTANT)
        for literal in [LINK_LOCAL_FIXTURE, "::ffff:" + LINK_LOCAL_FIXTURE,
                        str(cgnat[0]), str(cgnat[7]), str(cgnat[0]) + "/11",
                        str(cgnat[0]) + "/100", str(cgnat[0]) + "/010",
                        CGNAT_CONSTANT + "suffix", METADATA_CONSTANT + "/24"]:
            with self.subTest(literal=literal):
                local = self.commit("constant.rs", f'let synthetic_endpoint = "{literal}";\n')
                self.assert_blocked(local, self.base, literal)

    def test_allowed_literal_does_not_mask_private_neighbor_on_same_line(self):
        cgnat_host = str(ipaddress.IPv4Network(CGNAT_CONSTANT)[7])
        private_dns = ".".join(("fixture", "home", "lan"))
        for allowed in [METADATA_CONSTANT, "::ffff:" + METADATA_CONSTANT, CGNAT_CONSTANT,
                        "10.0.0.1", "192.168.0.1", "127.0.0.1", "192.0.2.1"]:
            for private in [PRIVATE_ADDITION, LINK_LOCAL_FIXTURE, cgnat_host, private_dns]:
                for literals in [(allowed, private), (private, allowed)]:
                    with self.subTest(literals=literals):
                        local = self.commit("constant.rs", f'let values = {literals!r};\n')
                        self.assert_blocked(local, self.base, private)

    def test_cgnat_range_exception_is_not_an_endpoint_exception(self):
        for literal in ["http://" + CGNAT_CONSTANT, "https://user@" + CGNAT_CONSTANT,
                        "::ffff:" + CGNAT_CONSTANT]:
            with self.subTest(literal=literal):
                local = self.commit("constant.rs", f'let synthetic_endpoint = "{literal}";\n')
                self.assert_blocked(local, self.base, literal)

    def test_scanner_failure_refuses_before_builds(self):
        local = self.commit("feature.rs", "fn fixture() {}\n")
        result, calls = self.hook(
            local, self.base, "python3() { return 73; }; export -f python3",
        )
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("network-leak scan failed", result.stderr)
        self.assertEqual(calls, [])

    def test_non_utf8_added_line_does_not_block_safe_push(self):
        local = self.commit("fixtures/non-utf8.fixture", b"\xff\n")
        result, calls = self.hook(
            local, self.base, "export PYTHONIOENCODING=utf-8:strict",
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(calls, CODE_GATE)

    def test_unreadable_diff_refuses_before_builds(self):
        local = self.commit("feature.rs", "fn fixture() {}\n")
        result, calls = self.hook(local, "f" * 40)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("network-leak scan failed", result.stderr)
        self.assertEqual(calls, [])

    def registry_fixture(self):
        """A one-entry registry whose production ref is src/a.rs::thing,
        committed as the base the push starts from. The linter is COPIED, not
        symlinked: it resolves its repo root through its real file path."""
        (self.root / "spec").mkdir()
        (self.root / "spec" / "lint-behavior-map.py").write_text(REGISTRY_LINTER.read_text())
        (self.root / "spec" / "behavior-map.toml").write_text(
            '[BHV-X-001]\ndescription = "x"\n[BHV-X-001.status]\n'
            'lean = "none"\nrust = "none"\ntla = "none"\ntrace = "none"\n'
            'conformance = "partial"\n[[BHV-X-001.refs.production]]\n'
            'path = "src/a.rs"\nsymbol = "thing"\n'
        )
        (self.root / "src").mkdir()
        (self.root / "src" / "a.rs").write_text("pub fn thing() {}\n")
        self.git("add", "--", "spec", "src")
        self.git("commit", "-qm", "Synthetic registry")
        base = self.git("rev-parse", "HEAD")
        self.git("update-ref", "refs/remotes/origin/main", base)
        return base

    def test_moving_a_registered_function_fails_before_the_cargo_gates(self):
        """#3397: a pure move left spec/behavior-map.toml pointing at the old
        file; the hook passed and only CI's reference linter noticed."""
        base = self.registry_fixture()
        self.git("mv", "src/a.rs", "src/b.rs")
        self.git("commit", "-qm", "Synthetic move")
        result, calls = self.hook(self.git("rev-parse", "HEAD"), base)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("production src/a.rs::thing does not resolve", result.stdout + result.stderr)
        self.assertNotIn("fmt", calls)

    def test_a_rust_change_that_keeps_registry_references_resolving_passes(self):
        base = self.registry_fixture()
        (self.root / "src" / "a.rs").write_text("pub fn thing() { let _ = 1; }\n")
        self.git("commit", "-qam", "Synthetic edit")
        result, calls = self.hook(self.git("rev-parse", "HEAD"), base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("running python3 spec/lint-behavior-map.py", result.stderr)

    def test_offline_registry_uses_a_local_python_with_tomllib(self):
        """A Rust-only push still runs the real registry linter when the
        default interpreter is too old, without needing the YAML package."""
        base = self.registry_fixture()
        local = self.commit("src/a.rs", "pub fn thing() { let _ = 1; }\n")
        self.env["CARGO_NET_OFFLINE"] = "true"
        setup = (
            'python3() { case "$*" in *tomllib*|*lint-behavior-map.py*) return 1;; esac; command python3 "$@"; }\n'
            'compgen() { echo python3.14; }\n'
            'python3.14() { case "$*" in *yaml*) return 1;; esac; command python3 "$@"; }\n'
            "export -f python3 compgen python3.14"
        )
        result, calls = self.hook(local, base, setup)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("1 contracts OK", result.stderr)
        self.assertEqual(calls, CODE_GATE)

    def test_uncommitted_repair_cannot_greenlight_the_pushed_commit(self):
        """#3464: the hook accepted a bad commit because its repair existed only in the checkout."""
        base = self.registry_fixture()
        self.git("mv", "src/a.rs", "src/b.rs")
        self.git("commit", "-qm", "Move without the registry update")
        broken = self.git("rev-parse", "HEAD")
        registry = self.root / "spec/behavior-map.toml"
        registry.write_text(registry.read_text().replace("src/a.rs", "src/b.rs"))
        for staged in (False, True):
            if staged:
                self.git("add", "spec/behavior-map.toml")
            with self.subTest(staged=staged):
                result, calls = self.hook(broken, base)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("production src/a.rs::thing does not resolve", result.stdout + result.stderr)
                self.assertNotIn("fmt", calls)
        self.assertIn("src/b.rs", registry.read_text())

    def test_each_pushed_tip_is_checked_even_when_head_has_the_fix(self):
        """Two branches in one push can contain different versions of the same gate input."""
        base = self.registry_fixture()
        self.git("mv", "src/a.rs", "src/b.rs")
        self.git("commit", "-qm", "Incomplete move")
        broken = self.git("rev-parse", "HEAD")
        registry = self.root / "spec/behavior-map.toml"
        good = self.commit("spec/behavior-map.toml", registry.read_text().replace("src/a.rs", "src/b.rs"))
        result, calls = self.hook(good, base, extra_refs=f"refs/heads/other {broken} refs/heads/other {base}\n")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("production src/a.rs::thing does not resolve", result.stdout + result.stderr)
        self.assertEqual(calls.count("fmt"), 1)
        self.assertEqual(self.git("rev-parse", "HEAD"), good)

    def test_a_push_touching_no_rust_or_map_skips_the_registry_linter(self):
        base = self.registry_fixture()
        (self.root / "notes.json").write_text("{}\n")
        self.git("add", "notes.json")
        self.git("commit", "-qm", "Synthetic non-rust change")
        result, _ = self.hook(self.git("rev-parse", "HEAD"), base)
        self.assertNotIn("lint-behavior-map", result.stderr)

    def test_hook_keeps_child_output_off_git_stdout(self):
        # A real subprocess inherits the hook's descriptors even when a
        # gate sends its own diagnostics to stderr (#1688).
        local = self.commit("feature.md", "Safe documentation.\n")
        setup = 'just() { bash -c "echo inherited-output"; }; export -f just'
        result, _ = self.hook(local, self.base, setup)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertIn("inherited-output", result.stderr)

    def test_docs_only_update_keeps_fast_path(self):
        local = self.commit("feature.md", "Safe documentation.\n")
        result, calls = self.hook(local, self.base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(calls, DOCS_GATE)

    def test_code_update_keeps_full_gate(self):
        local = self.commit("feature.rs", "fn fixture() {}\n")
        result, calls = self.hook(local, self.base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(calls, CODE_GATE)
        self.assertIn("changed scope: ALL", result.stderr)

    def test_missing_remote_object_cannot_select_docs_fast_path(self):
        local = self.commit("feature.md", "Safe documentation.\n")
        result, calls = self.hook(local, "f" * 40)
        # Refusal is safe too; a successful hook must execute the full gate.
        self.assertTrue(result.returncode != 0 or calls == CODE_GATE, result.stdout + result.stderr)
        self.assertNotIn("no code-affecting change", result.stderr)

    def test_a_scope_with_no_tests_skips_nextest_and_passes(self):
        # A push whose changed scope holds no tests at all (a lockfile or a
        # README in a crate with no tests) must pass: nextest's default treats
        # "no tests to run" as an error. RED before: the hook ran nextest on
        # the empty scope and the 0.8.2 version-bump push failed.
        base = self.cargo_chain()
        local = self.commit("crate-a/src/lib.rs", "pub fn f() { let _ = 1; }\n")
        result, calls = self.hook(local, base, setup="export PRE_PUSH_TEST_NO_SCOPE_TESTS=1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("changed scope has no tests", result.stderr)
        self.assertNotIn("nextest", calls)

    def test_a_scope_with_tests_still_fails_on_an_empty_selection(self):
        # When the scope does have tests, the run keeps nextest's default, so a
        # filter that hides them all is still an error rather than a pass.
        base = self.cargo_chain()
        local = self.commit("crate-a/src/lib.rs", "pub fn f() { let _ = 1; }\n")
        result, calls = self.hook(local, base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("nextest", calls)
        self.assertNotIn("--no-tests", self.gate_argv("nextest"))

    def test_a_failed_scope_listing_still_runs_nextest(self):
        # A test binary that panics while nextest lists it made the probe
        # count zero tests, so the hook skipped the run and passed. A failed
        # listing must fall through to the run, which reports it.
        base = self.cargo_chain()
        local = self.commit("crate-a/src/lib.rs", "pub fn f() { let _ = 1; }\n")
        result, calls = self.hook(local, base, setup="export PRE_PUSH_TEST_SCOPE_LIST_FAILS=1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("nextest", calls)
        self.assertNotIn("changed scope has no tests", result.stderr)

    def test_leaf_change_gates_every_transitive_reverse_dependent(self):
        # #1098 fix-first finding #1: a change in crate-a must reach clippy
        # for crate-b AND crate-c (the transitive closure), not just the crate
        # that owns the file. nextest's own `rdeps()` term covers the same set.
        base = self.cargo_chain()
        local = self.commit("crate-a/src/lib.rs", "pub fn f() { let _ = 1; }\n")
        result, calls = self.hook(local, base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("changed scope: crate-a", result.stderr)
        self.assertEqual(calls, CODE_GATE)
        self.assertIn("-p crate-a -p crate-b -p crate-c", self.gate_argv("clippy"))
        nextest = self.gate_argv("nextest")
        self.assertIn("rdeps(crate-a)", nextest)
        for binary in NEXTEST_CI_ONLY:
            self.assertIn(f"not binary_id({binary})", nextest)
        for test_name in NEXTEST_TEST_CI_ONLY:
            self.assertIn(
                f"not (binary_id(newt-tui) and test(={test_name}))",
                nextest,
            )

    def test_no_nextest_fallback_gates_every_transitive_reverse_dependent(self):
        base = self.cargo_chain()
        local = self.commit("crate-a/src/lib.rs", "pub fn f() { let _ = 1; }\n")
        result, calls = self.hook(local, base, "export PRE_PUSH_TEST_NO_NEXTEST=101")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(calls, NO_NEXTEST_GATE)
        self.assertIn("-p crate-a -p crate-b -p crate-c", self.gate_argv("test"))

    def test_top_of_chain_change_does_not_widen_to_its_dependencies(self):
        base = self.cargo_chain()
        local = self.commit("crate-c/src/lib.rs", "pub fn f() { let _ = 1; }\n")
        result, calls = self.hook(local, base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        clippy = self.gate_argv("clippy")
        self.assertIn("-p crate-c", clippy)
        self.assertNotIn("crate-a", clippy)
        self.assertNotIn("crate-b", clippy)

    def test_ci_only_binaries_stay_out_of_the_workspace_nextest_run(self):
        # Real-`newt`-session / real-PTY integration binaries are the
        # expensive tier (CLAUDE.md "Testing strategy"); on ALL the hook's
        # workspace-wide nextest run must still filter them out by name.
        local = self.commit("feature.rs", "fn fixture() {}\n")
        result, calls = self.hook(local, self.base)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("changed scope: ALL", result.stderr)
        nextest = self.gate_argv("nextest")
        for binary in NEXTEST_CI_ONLY:
            self.assertIn(f"not binary_id({binary})", nextest)
        for test_name in NEXTEST_TEST_CI_ONLY:
            self.assertIn(
                f"not (binary_id(newt-tui) and test(={test_name}))",
                nextest,
            )


if __name__ == "__main__":
    unittest.main(verbosity=2)
