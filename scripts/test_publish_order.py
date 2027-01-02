"""Release regressions: omissions, renamed deps, unversioned paths and cycles."""

import io
import json
from pathlib import Path
import re
import tempfile
import unittest
from unittest import mock
import urllib.error

import yaml

import check_publish_order
from check_publish_order import (
    ACCEPTANCE,
    CRATES_IO,
    CRATES_IO_GATE,
    HOLD,
    PUBLISH_JOBS,
    REGISTRY_TIMEOUT,
    RELEASE_GATES,
    SOURCE_UPLOADS,
    check,
    compiles_unpatched,
    crates_io_preflight,
    crates_io_versions,
    gate_errors,
    token_errors,
    git_dependencies,
    patched_builds,
    registry_gaps,
    req_matches,
    topological_order,
    without_patches,
)


def package(name, dependencies=(), publish=None):
    return {
        "name": name,
        "version": "0.8.0",
        "dependencies": list(dependencies),
        "publish": publish,
    }


def dependency(name, req="=0.8.0", kind=None, **extra):
    return {"name": name, "req": req, "kind": kind, **extra}


class TuiPackage(unittest.TestCase):
    def test_embedded_files_stay_in_the_crate(self):
        """Logos and built-in personas once compiled only in a full checkout."""
        crate = Path(__file__).resolve().parents[1] / "newt-tui"
        for source in ("brand.rs", "lib.rs"):
            module = crate / "src" / source
            includes = re.findall(
                r'include_(?:str|bytes)!\(\s*"([^"]+)"',
                module.read_text(encoding="utf-8"),
            )
            with self.subTest(module=source):
                self.assertTrue(includes)
                for path in includes:
                    asset = (module.parent / path).resolve(strict=True)
                    self.assertTrue(asset.is_relative_to(crate), path)


class PublishOrder(unittest.TestCase):
    def test_missing_leaf_is_not_silently_unreleased(self):
        self.assertTrue(check([package("leaf")], []))

    def test_harness_rename_uses_package_not_import_alias(self):
        crates = [
            package("newt-harness"),
            package("app", [dependency("newt-harness", rename="agent-harness")]),
        ]
        self.assertEqual(check(crates, ["newt-harness", "app"]), [])
        self.assertTrue(check(crates, ["app", "newt-harness"]))
        self.assertTrue(check(crates, ["agent-harness", "app"]))

    def test_normal_path_only_and_version_drift_fail(self):
        for req in ("*", "^0.8.0", "=0.7.0"):
            self.assertTrue(
                check(
                    [package("leaf"), package("app", [dependency("leaf", req)])],
                    ["leaf", "app"],
                )
            )

    def test_only_stripped_dev_helpers_are_exempt(self):
        crates = [
            package("app", [dependency("helper", "*", "dev")]),
            package("helper", [dependency("app")], []),
        ]
        self.assertEqual(check(crates, ["app"]), [])
        crates[0]["dependencies"][0]["req"] = "=0.8.0"
        self.assertTrue(check(crates, ["app", "helper"]))

    def test_topological_suggestion_includes_leaves_and_detects_cycles(self):
        crates = [
            package("app", [dependency("leaf")]),
            package("leaf"),
            package("extra"),
        ]
        order = topological_order(crates)
        self.assertEqual(check(crates, order), [])
        crates[1]["dependencies"] = [dependency("app")]
        with self.assertRaisesRegex(ValueError, "dependency cycle"):
            topological_order(crates)

    def test_optional_target_and_build_edges_are_not_dropped(self):
        for extra in (
            {"optional": True},
            {"target": "cfg(windows)"},
            {"kind": "build"},
        ):
            crates = [package("app", [dependency("leaf", **extra)]), package("leaf")]
            self.assertEqual(check(crates, ["leaf", "app"]), [])
            self.assertIn(
                "'app' is published before dependency 'leaf'",
                check(crates, ["app", "leaf"]),
            )

    def test_disabled_duplicate_and_unknown_entries_fail(self):
        crates = [package("app"), package("private", publish=[])]
        for matrix, message in (
            (["app", "private"], "'private' is marked publish = false"),
            (["app", "app"], "duplicate crate in publish matrix"),
            (["app", "unknown"], "'unknown' is not a workspace package"),
        ):
            self.assertIn(message, check(crates, matrix))


GIT = "git+https://github.com/Gilamonster-Foundation/newtui?rev=b7ce8ee"


class GitDependencies(unittest.TestCase):
    """v0.8.0: newt-core shipped a git-only `newtui` dep that crates.io lacked."""

    def test_git_only_dependency_missing_from_crates_io_fails(self):
        crates = [package("newt-core", [dependency("newtui", "^0.1.0", source=GIT)])]
        deps = git_dependencies(crates, ["newt-core"])
        self.assertEqual(deps, [("newt-core", "newtui", "^0.1.0")])
        self.assertTrue(registry_gaps(deps, lambda _: []))
        self.assertTrue(registry_gaps(deps, lambda _: ["0.1.0-rc.1"]))
        self.assertEqual(registry_gaps(deps, lambda _: ["0.1.0"]), [])

    def manifests(self, app, workspace=None):
        """An injected Cargo.toml loader: path -> parsed TOML (no filesystem)."""
        files = {"app/Cargo.toml": app, "Cargo.toml": workspace or {}}
        return lambda path: files[path]

    def dev_star(self, **extra):
        crate = package("app", [dependency("newtui", "*", "dev", source=GIT, **extra)])
        crate["manifest_path"] = "app/Cargo.toml"
        return crate

    def test_unversioned_dev_helpers_and_unpublished_crates_are_not_checked(self):
        """Cargo strips a dev-dependency with no version from the package."""
        crates = [
            self.dev_star(),
            package("tool", [dependency("newtui", "^0.1.0", source=GIT)], []),
        ]
        load = self.manifests({"dev-dependencies": {"newtui": {"git": "u"}}})
        self.assertEqual(git_dependencies(crates, ["app"], load), [])

    def test_explicit_wildcard_version_dev_dependency_is_checked(self):
        """Metadata says `req: "*"` both for an omitted version and for an
        explicit `version = "*"`; only the first is stripped, so the
        declaration decides (PR #2871 r2 P2-2)."""
        load = self.manifests(
            {"dev-dependencies": {"newtui": {"git": "u", "version": "*"}}}
        )
        deps = git_dependencies([self.dev_star()], ["app"], load)
        self.assertEqual(deps, [("app", "newtui", "*")])
        self.assertTrue(registry_gaps(deps, lambda _: []))

    def test_renamed_and_target_specific_declarations_are_found(self):
        renamed = {"dev-dependencies": {"tui": {"package": "newtui", "version": "*"}}}
        crate = self.dev_star(rename="tui")
        self.assertTrue(git_dependencies([crate], ["app"], self.manifests(renamed)))
        target = {
            "target": {
                "cfg(unix)": {"dev-dependencies": {"newtui": {"git": "u", "version": "*"}}}
            }
        }
        crate = self.dev_star(target="cfg(unix)")
        self.assertTrue(git_dependencies([crate], ["app"], self.manifests(target)))

    def test_workspace_inherited_dev_dependency_uses_the_workspace_entry(self):
        app = {"dev-dependencies": {"newtui": {"workspace": True}}}
        versioned = {"workspace": {"dependencies": {"newtui": {"git": "u", "version": "*"}}}}
        bare = {"workspace": {"dependencies": {"newtui": {"git": "u"}}}}
        crate = self.dev_star()
        self.assertTrue(git_dependencies([crate], ["app"], self.manifests(app, versioned)))
        self.assertEqual(git_dependencies([crate], ["app"], self.manifests(app, bare)), [])

    def test_unreadable_or_missing_declaration_fails_closed(self):
        """When the declaration cannot be found, check the dependency."""
        def broken(_):
            raise OSError("gone")

        self.assertTrue(git_dependencies([self.dev_star()], ["app"], broken))
        self.assertTrue(git_dependencies([self.dev_star()], ["app"], self.manifests({})))

    def test_versioned_dev_dependency_is_checked(self):
        """Cargo keeps a versioned dev-dependency in the published manifest, and
        `cargo package` fails when the registry lacks it (PR #2871 review P2-2)."""
        crates = [package("app", [dependency("newtui", "^0.1.0", "dev", source=GIT)])]
        deps = git_dependencies(crates, ["app"])
        self.assertEqual(deps, [("app", "newtui", "^0.1.0")])
        self.assertTrue(registry_gaps(deps, lambda _: []))

    def test_caret_semantics(self):
        for req, version, ok in (
            ("^0.1", "0.1.0", True),
            ("^0.1", "0.1.9", True),
            ("^0.1", "0.2.0", False),
            ("^0.1.2", "0.1.1", False),
            ("^1.2", "1.9.0", True),
            ("^1.2", "2.0.0", False),
            ("^0.0.3", "0.0.4", False),
            ("^0.1", "0.1.0-rc.1", False),
            ("0.1", "0.1.5", True),  # bare requirement is caret
            ("^0", "0.9.0", True),
        ):
            self.assertEqual(req_matches(req, version), ok, (req, version))

    def test_cargo_requirement_operators(self):
        """Cargo's requirement syntax, not just caret (PR #2871 review P2-1)."""
        for req, version, ok in (
            ("=0.1.0", "0.1.0", True),
            ("=0.1.0", "0.1.1", False),
            ("=0.1", "0.1.7", True),
            ("~0.1.0", "0.1.5", True),
            ("~0.1.2", "0.1.1", False),
            ("~0.1", "0.2.0", False),
            ("~1", "1.9.0", True),
            (">=0.1.0, <0.2.0", "0.1.3", True),
            (">=0.1.0, <0.2.0", "0.2.0", False),
            (">0.1.0", "0.1.0", False),
            ("<=0.1.0", "0.1.0", True),
            ("*", "3.4.5", True),
            ("0.1.*", "0.1.9", True),
            ("0.1.*", "0.2.0", False),
            ("1.x", "1.4.0", True),
        ):
            self.assertEqual(req_matches(req, version), ok, (req, version))

    def test_prereleases_match_only_when_requested(self):
        for req, version, ok in (
            ("^0.1.0-rc.1", "0.1.0-rc.1", True),
            ("^0.1.0-rc.1", "0.1.0-rc.2", True),
            ("^0.1.0-rc.1", "0.1.0", True),
            ("^0.1.0-rc.2", "0.1.0-rc.1", False),
            ("^0.1.0-rc.1", "0.1.1-rc.1", False),  # other triple's prerelease
            ("=0.1.0-alpha.10", "0.1.0-alpha.10", True),
            ("^0.1.0-alpha.2", "0.1.0-alpha.10", True),  # numeric identifiers
            ("^0.1.0-alpha", "0.1.0-alpha.1", True),
            (">=0.1.0-beta", "0.1.0-alpha", False),
            ("*", "1.0.0-rc.1", False),
        ):
            self.assertEqual(req_matches(req, version), ok, (req, version))

    def test_each_comparator_keeps_its_own_prerelease_rule(self):
        """A wildcard or partial tilde rejects a prerelease on its own; another
        comparator naming that prerelease cannot rescue it (PR #2871 r2 P2-1).
        Expected values are `semver::VersionReq::matches` 1.0.28."""
        for req, version, ok in (
            ("1.*, >=1.2.3-alpha", "1.2.3-alpha", False),
            ("~1.2, >=1.2.3-alpha", "1.2.3-alpha", False),
            ("1.2.*, >=1.2.3-alpha", "1.2.3-alpha", False),
            ("~1, >=1.2.3-alpha", "1.2.3-alpha", False),
            ("=1.2, >=1.2.3-alpha", "1.2.3-alpha", False),
            # Partial carets have no prerelease restriction of their own.
            ("^1.2, >=1.2.3-alpha", "1.2.3-alpha", True),
            ("^1, >=1.2.3-alpha", "1.2.3-alpha", True),
            ("~1.2.3-alpha", "1.2.3-alpha", True),
        ):
            self.assertEqual(req_matches(req, version), ok, (req, version))
        deps = [("app", "newtui", "1.*, >=1.2.3-alpha")]
        self.assertTrue(registry_gaps(deps, lambda _: ["1.2.3-alpha"]))

    def test_build_metadata_is_ignored(self):
        self.assertTrue(req_matches("^0.1.0", "0.1.0+build.1"))
        self.assertTrue(req_matches("=0.1.0", "0.1.0+build.1"))
        self.assertTrue(req_matches("^0.1.0-rc.1", "0.1.0-rc.1+sha.abc"))
        deps = [("newt-core", "newtui", "^0.1.0")]
        self.assertEqual(registry_gaps(deps, lambda _: ["0.1.0+build.1"]), [])

    def test_exact_pin_in_registry_is_not_a_gap(self):
        deps = [("newt-core", "newtui", "=0.1.0")]
        self.assertEqual(registry_gaps(deps, lambda _: ["0.1.0"]), [])
        self.assertTrue(registry_gaps(deps, lambda _: ["0.1.1"]))

    def test_unparseable_requirement_or_index_version_fails_closed(self):
        deps = [("newt-core", "newtui", "^not.a.version")]
        self.assertIn("cannot parse", registry_gaps(deps, lambda _: ["0.1.0"])[0])
        ok = [("newt-core", "newtui", "^0.1.0")]
        self.assertEqual(registry_gaps(ok, lambda _: ["garbage", "0.1.0"]), [])
        self.assertTrue(registry_gaps(ok, lambda _: ["garbage"]))

class RegistryLookup(unittest.TestCase):
    """The network half of the preflight is bounded and fails closed (P2-3)."""

    def opener(self, body=b"", error=None):
        calls = []

        def urlopen(url, timeout=None):
            calls.append((url, timeout))
            if error:
                raise error
            return io.BytesIO(body)

        return urlopen, calls

    def test_requests_carry_a_finite_timeout(self):
        body = b'{"vers":"0.1.0"}\n{"vers":"0.1.1","yanked":true}\n'
        urlopen, calls = self.opener(body)
        self.assertEqual(crates_io_versions("newtui", urlopen), ["0.1.0"])
        self.assertEqual(calls, [("https://index.crates.io/ne/wt/newtui", REGISTRY_TIMEOUT)])
        self.assertTrue(0 < REGISTRY_TIMEOUT < 120)

    def test_missing_crate_is_an_empty_release_list(self):
        error = urllib.error.HTTPError("u", 404, "Not Found", None, None)
        urlopen, _ = self.opener(error=error)
        self.assertEqual(crates_io_versions("newtui", urlopen), [])

    def test_fetch_errors_fail_closed_with_a_gap(self):
        deps = [("newt-core", "newtui", "^0.1.0")]
        for error in (
            urllib.error.HTTPError("u", 503, "Unavailable", None, None),
            urllib.error.URLError(TimeoutError("timed out")),
            TimeoutError("timed out"),
        ):
            urlopen, _ = self.opener(error=error)
            gaps = registry_gaps(deps, lambda n, o=urlopen: crates_io_versions(n, o))
            self.assertEqual(len(gaps), 1, error)
            self.assertIn("could not query crates.io", gaps[0])

    def test_malformed_index_fails_closed(self):
        urlopen, _ = self.opener(b"not json\n")
        deps = [("newt-core", "newtui", "^0.1.0")]
        gaps = registry_gaps(deps, lambda n: crates_io_versions(n, urlopen))
        self.assertIn("could not query crates.io", gaps[0])

    def test_repeated_lookups_for_a_crate_are_cached_within_a_run(self):
        seen = []
        deps = [
            ("newt-core", "newtui", "^0.1.0"),
            ("newt-tui", "newtui", "^0.1.0"),
            ("newt-tui", "precedence-ladder", "^0.1"),
        ]
        registry_gaps(deps, lambda n: seen.append(n) or ["0.1.0"])
        self.assertEqual(seen, ["newtui", "precedence-ladder"])


class PublishGates(unittest.TestCase):
    """#2873: v0.8.0 uploaded crates and npm packages before a gate went red."""

    def jobs(self):
        # As in release.yml: the gates run side by side, and nothing that
        # ships reaches an acceptance tier through a build job.
        jobs = {gate: {} for gate in (*RELEASE_GATES, CRATES_IO_GATE)}
        jobs.update({job: {"needs": list(RELEASE_GATES)} for job in PUBLISH_JOBS})
        for job in SOURCE_UPLOADS:
            jobs[job]["needs"].append(CRATES_IO_GATE)
            jobs[job]["if"] = f"startsWith(github.ref, 'refs/tags/') && {HOLD}"
        jobs[CRATES_IO_GATE]["steps"] = [
            {"run": "cargo metadata --locked --all-features --format-version 1 "
                    "| python3 scripts/check_publish_order.py --crates-io -"}
        ]
        acceptance = list(ACCEPTANCE)
        jobs["github-release"] = {"needs": ["build-binaries", *acceptance]}
        jobs["sbom-attest"] = {"needs": ["build-binaries", *acceptance]}
        return jobs

    def test_every_publish_job_waiting_on_every_gate_passes(self):
        self.assertEqual(gate_errors(self.jobs()), [])

    def test_transitive_need_counts(self):
        jobs = self.jobs()
        jobs["publish-npm-meta"] = {"needs": "build-npm"}
        self.assertEqual(gate_errors(jobs), [])

    def test_publish_racing_a_preflight_fails(self):
        jobs = self.jobs()
        jobs["publish-crates"]["needs"] = ["build-binaries", "check-publish-order"]
        errors = gate_errors(jobs)
        self.assertIn("'publish-crates' can publish before gate 'npm-preflight' passes", errors)
        # A build job no longer brings the acceptance tiers with it.
        self.assertIn("'publish-crates' can publish before gate 'setup-acceptance' passes", errors)

    def test_the_draft_release_and_the_attestation_wait_for_both_acceptance_tiers(self):
        """Builds no longer wait for acceptance, so a job that ships the built
        archives has to name both tiers itself."""
        for job in ("github-release", "sbom-attest"):
            jobs = self.jobs()
            jobs[job]["needs"] = ["build-binaries", "setup-acceptance"]
            self.assertEqual(
                gate_errors(jobs),
                [
                    f"'{job}' can publish before gate 'mcp-import-acceptance' passes",
                    f"'{job}' can publish before gate 'dock-drive-acceptance' passes",
                ],
            )

    def test_a_job_the_checker_does_not_know_waits_for_both_tiers(self):
        """The built archives exist before acceptance passes, so a new job
        that ships them is gated unless it is listed as publishing nothing."""
        jobs = self.jobs()
        jobs["push-to-a-tap"] = {"needs": ["build-binaries"]}
        self.assertEqual(
            gate_errors(jobs),
            [
                "'push-to-a-tap' can publish before gate 'setup-acceptance' passes",
                "'push-to-a-tap' can publish before gate 'mcp-import-acceptance' passes",
                "'push-to-a-tap' can publish before gate 'dock-drive-acceptance' passes",
            ],
        )

    def test_a_gated_job_cannot_run_after_a_failed_gate(self):
        """`needs:` holds a job back only while its `if:` lets a failure skip it."""
        jobs = self.jobs()
        jobs["github-release"]["if"] = "always() && startsWith(github.ref, 'refs/tags/')"
        self.assertEqual(
            gate_errors(jobs),
            ["'github-release' can run after a failed gate: its `if:` uses always()"],
        )
        # Any status function replaces GitHub's own "every need succeeded"
        # check, `success()` included, and the names are not case-sensitive.
        for condition, name in (
            ("success() || startsWith(github.ref, 'refs/tags/')", "success"),
            ("Always()", "Always"),
        ):
            jobs["github-release"]["if"] = condition
            self.assertEqual(
                gate_errors(jobs),
                [f"'github-release' can run after a failed gate: its `if:` uses {name}()"],
            )

    def test_a_gate_that_may_fail_holds_nothing_back(self):
        """`continue-on-error` on a needed job lets its dependants run after it fails."""
        jobs = self.jobs()
        jobs["build-binaries"]["continue-on-error"] = True
        self.assertEqual(
            gate_errors(jobs),
            ["gate 'build-binaries' holds nothing back: it sets continue-on-error"],
        )

    def test_only_a_gated_job_may_hold_a_write_token(self):
        """The builds start before either tier is green, so a token that can
        write to the repository must not reach them."""
        read, write = {"contents": "read"}, {"contents": "write"}
        workflow = {"permissions": read, "jobs": self.jobs()}
        workflow["jobs"]["github-release"]["permissions"] = write
        self.assertEqual(token_errors(workflow), [])
        self.assertEqual(
            token_errors({**workflow, "permissions": write}),
            ["release.yml gives every job a write token: grant write to gated jobs only"],
        )
        self.assertEqual(
            token_errors({"jobs": self.jobs()}),
            ["release.yml gives every job a write token: grant write to gated jobs only"],
        )
        workflow["jobs"]["build-binaries"]["permissions"] = {"contents": "read", "packages": "write"}
        self.assertEqual(
            token_errors(workflow),
            ["'build-binaries' holds a write token before the acceptance tiers pass"],
        )

    def test_missing_publish_job_fails(self):
        jobs = self.jobs()
        del jobs["publish-pypi"]
        self.assertIn("publish job 'publish-pypi' is missing from release.yml", gate_errors(jobs))

    def test_only_the_uploads_of_source_wait_for_the_crates_io_preflight(self):
        """#3163: crates that build only through a [patch] reached crates.io, and
        the PyPI sdist named [patch] paths it did not carry. The binaries, npm
        packages and wheels ship the patched build that was tested, so the
        fixture's other publish jobs pass without the gate."""
        self.assertEqual(SOURCE_UPLOADS, ("publish-crates", "publish-pypi-sdist"))
        for job in SOURCE_UPLOADS:
            jobs = self.jobs()
            jobs[job]["needs"].remove(CRATES_IO_GATE)
            self.assertEqual(
                gate_errors(jobs),
                [f"'{job}' can publish before gate 'crates-io-preflight' passes"],
            )
        jobs = self.jobs()
        jobs[CRATES_IO_GATE]["continue-on-error"] = True
        self.assertEqual(
            gate_errors(jobs),
            ["gate 'crates-io-preflight' holds nothing back: it sets continue-on-error"],
        )

    def test_the_uploads_of_source_require_the_preflight_verdict(self):
        """The preflight passes when it holds, so an upload that only `needs:`
        it would ship anyway; and a resolve without --all-features misses a
        patch that an optional feature reaches."""
        for job in SOURCE_UPLOADS:
            jobs = self.jobs()
            jobs[job]["if"] = "startsWith(github.ref, 'refs/tags/')"
            self.assertEqual(
                gate_errors(jobs),
                [f"'{job}' ignores the crates-io-preflight verdict: its `if:` must require {HOLD}"],
            )
        for command in (
            "cargo metadata --locked --format-version 1 | python3 scripts/check_publish_order.py --crates-io -",
            "cargo metadata --locked --all-features --format-version 1 | python3 scripts/check_publish_order.py -",
        ):
            jobs = self.jobs()
            jobs[CRATES_IO_GATE]["steps"] = [{"run": command}]
            self.assertEqual(
                gate_errors(jobs),
                ["gate 'crates-io-preflight' must run check_publish_order.py --crates-io "
                 "on the --all-features resolve"],
            )

    @staticmethod
    def release_run(job):
        """The run text of `job` in the real release.yml."""
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows/release.yml"
        steps = check_publish_order.yaml.safe_load(workflow.read_text())["jobs"][job]["steps"]
        return " ".join(s.get("run", "") for s in steps)

    def test_release_binaries_include_session_docking(self):
        """The distributed CLI needs the transport even when Cargo defaults omit it."""
        self.assertIn("--features newt-agent/mesh", self.release_run("build-binaries"))

    def test_the_github_release_does_not_attach_the_sdist(self):
        """#3163: the release's *.tar.gz glob also caught the sdist, so the
        v0.8.6 release carried one that could not build. Reads the real file."""
        self.assertIn("! -name 'newt_agent_py-*'", self.release_run("github-release"))

    def test_publish_pypi_uploads_only_the_wheels(self):
        """#3163: the sdist waits for the preflight in publish-pypi-sdist, so
        publish-pypi must not collect it and upload it unheld. Reads the real file."""
        run = self.release_run("publish-pypi")
        self.assertIn("-name 'newt_agent_py-*.whl'", run)
        self.assertNotIn(".tar.gz", run)


FORK = "0123456789abcdef0123456789abcdef01234567"
LATER = "fedcba9876543210fedcba9876543210fedcba98"


def accepted(rev=FORK, reason="it falls back", patch=None):
    """A manifest whose crossterm patch (at FORK unless `patch` replaces it) the
    workspace accepts for `rev` with `reason`."""
    return {
        "patch": {
            "crates-io": {
                "term": patch
                or {"git": "https://example.invalid/term", "rev": FORK, "package": "crossterm"}
            }
        },
        "workspace": {
            "metadata": {
                "newt": {"publish-unpatched": {"crossterm": {"rev": rev, "reason": reason}}}
            }
        },
    }


class PatchedBuilds(unittest.TestCase):
    """#3163: `[patch]` applies only in this workspace, so published newt-core
    0.8.x called agent-bridle APIs its crates.io dependencies lacked."""

    MANIFEST = {
        "patch": {
            "crates-io": {
                "agent-bridle-core": {"path": "vendor/agent-bridle-core"},
                "agent-bridle-tool-shell": {"path": "vendor/agent-bridle-tool-shell"},
                "term": {"git": "https://example.invalid/term", "package": "crossterm"},
                "unused": {"path": "vendor/unused"},
            }
        }
    }

    def metadata(self, edges, members=("newt-core", "newt-tui", "newt-fdguard")):
        """Resolve graph from `{crate: [(dependency, kind), ...]}`."""
        sources = {
            "agent-bridle": CRATES_IO,
            "agent-bridle-core": None,
            "agent-bridle-tool-shell": None,
            "crossterm": "git+https://example.invalid/term?rev=1#1",
            "unused": CRATES_IO,
            "serde": CRATES_IO,
        }
        names = set(edges) | {d for deps in edges.values() for d, _ in deps}
        return {
            "workspace_root": "/ws",
            "workspace_members": [n for n in members if n in names],
            "packages": [{"id": n, "name": n, "source": sources.get(n)} for n in names],
            "resolve": {
                "nodes": [
                    {
                        "id": n,
                        "deps": [
                            {"pkg": d, "dep_kinds": [{"kind": kind, "target": None}]}
                            for d, kind in edges.get(n, [])
                        ],
                    }
                    for n in names
                ]
            },
        }

    def test_a_published_crate_that_builds_a_patched_package_is_refused(self):
        metadata = self.metadata({
            "newt-tui": [("newt-core", None)],
            "newt-core": [
                ("agent-bridle", None),
                ("agent-bridle-tool-shell", None),
                ("crossterm", "build"),
            ],
            "agent-bridle": [("agent-bridle-core", None)],
        })
        self.assertEqual(
            patched_builds(metadata, ["newt-core", "newt-tui"], self.MANIFEST),
            {
                # Through a crates.io crate, a workspace crate and a build edge;
                # a renamed patch entry reports the package it replaces.
                "agent-bridle-core": ["newt-core", "newt-tui"],
                "agent-bridle-tool-shell": ["newt-core", "newt-tui"],
                "crossterm": ["newt-core", "newt-tui"],
            },
        )

    def test_what_a_crates_io_user_never_builds_is_not_refused(self):
        metadata = self.metadata({
            # A dev-dependency, an unpublished crate, and a patch that the
            # resolve left on its crates.io release.
            "newt-core": [("agent-bridle-core", "dev"), ("unused", None), ("serde", None)],
            "newt-fdguard": [("agent-bridle-core", None)],
        })
        self.assertEqual(patched_builds(metadata, ["newt-core"], self.MANIFEST), {})

    def preflight(self, metadata, manifest, compiles=None, matrix=("newt-core",)):
        """(exit status, recorded verdict, printed text) of one preflight run.

        `compiles` stands in for the unpatched build. Unless a test passes one,
        no build may run."""

        def unexpected(*_):
            raise AssertionError("a patch the manifest does not accept was built unpatched")

        out, recorded = io.StringIO(), {}
        with mock.patch("sys.stdout", out):
            code = crates_io_preflight(
                metadata,
                list(matrix),
                load=lambda _: manifest,
                record=recorded.__setitem__,
                compiles=compiles or unexpected,
            )
        return code, recorded, out.getvalue()

    ACCEPTED = accepted()

    def test_an_accepted_patch_ships_once_its_crates_compile_without_it(self):
        """crossterm: newt's fork adds `cursor::position_to`, and newt-tui calls it
        only when it builds the fork. The manifest records that crates.io users may
        get stock crossterm; the release still proves they can compile with it."""
        metadata = self.metadata({"newt-core": [("crossterm", None)]})
        calls = []

        def compiles(root, packages, crates):
            calls.append((root, packages, crates))
            return True

        two_lines = accepted(reason="it\n  falls back")
        code, recorded, out = self.preflight(metadata, two_lines, compiles)
        self.assertEqual((code, recorded), (0, {"source_release": "true"}))
        self.assertEqual(calls, [("/ws", {"crossterm"}, ["newt-core"])])
        self.assertIn(
            "::notice::crates.io: 'crossterm' ships without its [patch]: it falls back", out
        )
        self.assertNotIn("::warning::", out)

    def test_an_accepted_patch_holds_while_its_crates_need_it(self):
        """Acceptance is the decision, the build is the proof: neither alone ships."""
        metadata = self.metadata({"newt-core": [("crossterm", None)]})
        code, recorded, out = self.preflight(metadata, self.ACCEPTED, lambda *_: False)
        self.assertEqual((code, recorded), (0, {"source_release": "false"}))
        self.assertIn(
            "::warning::crates.io: 'crossterm' may ship without its [patch], but these "
            "crates do not compile without it: newt-core (#3163)",
            out,
        )

        def unremovable(*_):
            raise ValueError("no one-line [patch] entry")

        code, recorded, out = self.preflight(metadata, self.ACCEPTED, unremovable)
        self.assertEqual(recorded, {"source_release": "false"})
        self.assertIn("but its entry cannot be removed to check: no one-line [patch] entry", out)
        # Without the acceptance, nothing is built: `preflight` fails the test if it is.
        unaccepted = {"patch": self.ACCEPTED["patch"]}
        self.assertEqual(self.preflight(metadata, unaccepted)[1], {"source_release": "false"})

    def test_an_acceptance_counts_only_for_its_rev_and_with_a_reason(self):
        """An acceptance keyed by name alone would ship a later fork rev,
        one that may carry a fix the decision never weighed, under the old reason.
        Nothing is built for an acceptance that does not count."""
        metadata = self.metadata({"newt-core": [("crossterm", None)]})
        later = {"git": "https://example.invalid/term", "rev": LATER, "package": "crossterm"}
        code, recorded, out = self.preflight(metadata, accepted(patch=later))
        self.assertEqual((code, recorded), (0, {"source_release": "false"}))
        self.assertIn(
            "::warning::crates.io: 'crossterm' may not ship without its [patch]: "
            f"it was accepted for rev {FORK}, but its [patch] names rev {LATER} (#3163)",
            out,
        )
        for reason in ("", "  ", None, False, 42):
            code, recorded, out = self.preflight(metadata, accepted(reason=reason))
            self.assertEqual(recorded, {"source_release": "false"}, reason)
            self.assertIn("its acceptance gives no reason (#3163)", out)
        for entry in ("it falls back", ["it falls back"]):
            bare = accepted()
            bare["workspace"]["metadata"]["newt"]["publish-unpatched"]["crossterm"] = entry
            code, recorded, out = self.preflight(metadata, bare)
            self.assertEqual(recorded, {"source_release": "false"})
            self.assertIn("its acceptance is not a table with a rev and a reason (#3163)", out)

    def test_an_acceptance_covers_one_patch_entry_from_any_source(self):
        metadata = self.metadata({"newt-core": [("crossterm", None)]})
        twice = accepted()
        twice["patch"]["https://example.invalid/upstream"] = {
            "crossterm": {"git": "https://example.invalid/term", "rev": FORK}
        }
        code, recorded, out = self.preflight(metadata, twice)
        self.assertEqual(recorded, {"source_release": "false"})
        self.assertIn("its [patch] has 2 entries, and an acceptance covers one (#3163)", out)

    def test_an_acceptance_without_a_rev_says_so(self):
        """It counts for no patch, not for one that names no rev."""
        metadata = self.metadata({"newt-core": [("crossterm", None)]})
        branch = {"git": "https://example.invalid/term", "branch": "b", "package": "crossterm"}
        for rev in (None, "", ["x"]):
            with self.subTest(rev=rev):
                unpinned = accepted(patch=branch)
                entry = unpinned["workspace"]["metadata"]["newt"]["publish-unpatched"]["crossterm"]
                if rev is None:
                    del entry["rev"]
                else:
                    entry["rev"] = rev
                code, recorded, out = self.preflight(metadata, unpinned)
                self.assertEqual(recorded, {"source_release": "false"})
                self.assertIn("its acceptance names no rev (#3163)", out)

    def test_an_acceptance_counts_only_for_a_full_commit_id(self):
        """cargo also takes a ref as a rev, and a branch moves. An uppercase id
        is refused too, so that one spelling counts."""
        metadata = self.metadata({"newt-core": [("crossterm", None)]})
        for rev in (
            "refs/heads/main",
            "refs/heads/" + "b" * 29,
            FORK[:7],
            FORK[:39],
            FORK + "0",
            FORK.upper(),
        ):
            with self.subTest(rev=rev):
                pin = {"git": "https://example.invalid/term", "rev": rev, "package": "crossterm"}
                code, recorded, out = self.preflight(metadata, accepted(rev=rev, patch=pin))
                self.assertEqual(recorded, {"source_release": "false"})
                self.assertIn(
                    f"its acceptance names rev {rev}, not a full commit id in lowercase hex"
                    " (#3163)",
                    out,
                )

    def test_a_malformed_acceptance_table_holds_and_names_it(self):
        """A hold warns and exits 0, so a table that is not one must not crash the job."""
        metadata = self.metadata({"newt-core": [("crossterm", None)]})
        newt = ("workspace", "metadata", "newt")
        for path, value in (
            (newt + ("publish-unpatched",), "crossterm"),
            (newt + ("publish-unpatched",), ["crossterm"]),
            (newt, "crossterm"),
            (newt + ("publish-unpatched",), 5),
        ):
            with self.subTest(key=".".join(path), value=value):
                manifest = accepted()
                table = manifest
                for key in path[:-1]:
                    table = table[key]
                table[path[-1]] = value
                code, recorded, out = self.preflight(metadata, manifest)
                self.assertEqual((code, recorded), (0, {"source_release": "false"}))
                self.assertIn(f"[{'.'.join(path)}] is not a table (#3163)", out)

    def test_a_manifest_value_cannot_start_a_workflow_command(self):
        """A rev can hold a newline. Unescaped, it would end the warning and start
        a line that the runner reads as a command of its own. `%` is escaped first,
        as GitHub's toolkit does."""
        metadata = self.metadata({"newt-core": [("crossterm", None)]})
        rev = "x%y\r::error::cr\n::error::lf"
        code, recorded, out = self.preflight(metadata, accepted(rev=rev))
        self.assertEqual(recorded, {"source_release": "false"})
        self.assertNotIn("\n::error::", "\n" + out)
        self.assertIn("names rev x%25y%0D::error::cr%0A::error::lf, not a full commit id", out)

    def test_a_bare_version_patch_entry_holds_without_a_crash(self):
        """cargo takes `name = "=<version>"` in the [patch] of a git source, and
        fetches that version from crates.io. It names no rev, so an acceptance
        cannot count for it."""
        metadata = self.metadata({"newt-core": [("crossterm", None)]})
        manifest = accepted()
        manifest["patch"] = {"https://example.invalid/term": {"crossterm": "=0.28.1"}}
        code, recorded, out = self.preflight(metadata, manifest)
        self.assertEqual((code, recorded), (0, {"source_release": "false"}))
        self.assertIn(f"it was accepted for rev {FORK}, but its [patch] names no rev (#3163)", out)

    def test_a_path_patch_holds_whatever_the_acceptance_says(self):
        """The sdist never carries a patch path, and a path names no rev,
        so an acceptance can count for it neither way."""
        metadata = self.metadata({"newt-core": [("crossterm", None)]})
        path = {"path": "vendor/term", "package": "crossterm"}
        code, recorded, out = self.preflight(metadata, accepted(patch=path), lambda *_: True)
        self.assertEqual((code, recorded), (0, {"source_release": "false"}))
        self.assertIn("::warning::sdist: [patch] 'term' names a local path", out)
        self.assertIn(f"it was accepted for rev {FORK}, but its [patch] names no rev", out)

    def test_every_crate_that_builds_an_accepted_patch_is_checked(self):
        """One build, of all of them, not of the first."""
        metadata = self.metadata({
            "newt-core": [("crossterm", None)],
            "newt-tui": [("newt-core", None), ("crossterm", None)],
        })
        calls = []
        code, recorded, _ = self.preflight(
            metadata,
            self.ACCEPTED,
            lambda *args: calls.append(args) or True,
            matrix=("newt-core", "newt-tui"),
        )
        self.assertEqual(recorded, {"source_release": "true"})
        self.assertEqual(calls, [("/ws", {"crossterm"}, ["newt-core", "newt-tui"])])

    def test_the_preflight_holds_the_uploads_of_source_and_names_why(self):
        """A hold is a warning: the release run stays green and ships the rest."""
        metadata = self.metadata({"newt-core": [("agent-bridle-core", None)]})
        code, recorded, out = self.preflight(metadata, self.MANIFEST)
        self.assertEqual((code, recorded), (0, {"source_release": "false"}))
        self.assertIn(
            "::warning::crates.io: 'agent-bridle-core' comes from this workspace's [patch]",
            out,
        )
        self.assertNotIn("::error::", out)
        code, recorded, out = self.preflight(metadata, {})
        self.assertEqual((code, recorded), (0, {"source_release": "true"}))

    def test_an_unused_path_patch_still_holds_the_sdist(self):
        """Round 2 of #3664: maturin copies `[patch]` into the sdist but not
        `vendor/`, and cargo refuses a missing patch path even when nothing uses
        it. Before this, a patch no published crate reaches let the sdist ship."""
        metadata = self.metadata({"newt-core": [("serde", None)]})
        manifest = {"patch": {"crates-io": {"unused": {"path": "vendor/unused"}}}}
        self.assertEqual(patched_builds(metadata, ["newt-core"], manifest), {})
        code, recorded, out = self.preflight(metadata, manifest)
        self.assertEqual((code, recorded), (0, {"source_release": "false"}))
        self.assertIn("::warning::sdist: [patch] 'unused' names a local path", out)
        # A git patch nothing reaches is fetched, not missing.
        manifest = {"patch": {"crates-io": {"term": {"git": "https://example.invalid/term"}}}}
        self.assertEqual(self.preflight(metadata, manifest)[1], {"source_release": "true"})


class UnpatchedBuild(unittest.TestCase):
    """The build behind an accepted patch: without its `[patch]` line (#3163)."""

    TEXT = (
        "[workspace.dependencies]\n"
        'crossterm = "0.28"\n'
        "\n"
        "[patch.crates-io]\n"
        'agent-bridle-core = { path = "vendor/agent-bridle-core" }\n'
        'term = { git = "https://example.invalid/term", package = "crossterm" }\n'
        "\n"
        "[[bin]]\n"
        'name = "term"\n'
    )
    TERM = 'term = { git = "https://example.invalid/term", package = "crossterm" }\n'

    def test_only_the_patch_entries_for_the_package_go(self):
        """A dependency, a renamed entry and a `[[bin]]` key share the name."""
        self.assertEqual(
            without_patches(self.TEXT, {"crossterm"}), self.TEXT.replace(self.TERM, "")
        )

    def test_a_bare_version_entry_is_removed_like_a_table(self):
        bare = 'crossterm = "=0.28.1"\n'
        table = '\n[patch."https://example.invalid/term"]\n' + bare
        text = self.TEXT.replace(self.TERM, "") + table
        self.assertEqual(without_patches(text, {"crossterm"}), text.replace(bare, ""))

    def test_an_entry_it_cannot_remove_whole_is_an_error(self):
        table = self.TEXT.replace(
            self.TERM,
            '[patch.crates-io.term]\ngit = "https://example.invalid/term"\npackage = "crossterm"\n',
        )
        with self.assertRaisesRegex(ValueError, "no one-line"):
            without_patches(table, {"crossterm"})

    def test_the_build_runs_without_the_patch_and_both_files_come_back(self):
        with tempfile.TemporaryDirectory() as root:
            manifest, lock = Path(root, "Cargo.toml"), Path(root, "Cargo.lock")
            manifest.write_text(self.TEXT)
            lock.write_text("locked\n")
            builds = []

            def run(args, cwd, code):
                builds.append((args, cwd, manifest.read_text()))
                lock.write_text("re-resolved\n")  # cargo drops the patched source
                return mock.Mock(returncode=code)

            for code, compiled in ((0, True), (101, False)):
                self.assertEqual(
                    compiles_unpatched(
                        root,
                        {"crossterm"},
                        ["newt-core", "newt-tui"],
                        run=lambda args, cwd: run(args, cwd, code),
                    ),
                    compiled,
                )
                self.assertEqual((manifest.read_text(), lock.read_text()), (self.TEXT, "locked\n"))
        self.assertEqual(
            builds[0][:2], (["cargo", "check", "-p", "newt-core", "-p", "newt-tui"], root)
        )
        self.assertEqual(builds[0][2], self.TEXT.replace(self.TERM, ""))

    def test_a_lock_the_build_created_goes_with_it(self):
        """With no Cargo.lock before the build, the one cargo wrote goes."""
        with tempfile.TemporaryDirectory() as root:
            manifest, lock = Path(root, "Cargo.toml"), Path(root, "Cargo.lock")
            manifest.write_text(self.TEXT)

            def run(args, cwd):
                lock.write_text("resolved\n")
                return mock.Mock(returncode=0)

            self.assertTrue(compiles_unpatched(root, {"crossterm"}, ["newt-core"], run=run))
            self.assertEqual(manifest.read_text(), self.TEXT)
            self.assertFalse(lock.exists())

    def test_both_files_come_back_when_the_build_raises(self):
        """The restore runs on every way out, not only a normal return."""
        with tempfile.TemporaryDirectory() as root:
            manifest, lock = Path(root, "Cargo.toml"), Path(root, "Cargo.lock")
            manifest.write_text(self.TEXT)
            lock.write_text("locked\n")

            def run(args, cwd):
                lock.write_text("re-resolved\n")
                raise OSError("no cargo")

            with self.assertRaisesRegex(OSError, "no cargo"):
                compiles_unpatched(root, {"crossterm"}, ["newt-core"], run=run)
            self.assertEqual((manifest.read_text(), lock.read_text()), (self.TEXT, "locked\n"))


class CombinedMain(unittest.TestCase):
    """#2871 + #2891: main() must run BOTH the gate check and the registry
    preflight. A merge that keeps either side's `errors =` hunk alone stays
    green in every other test class and silently drops one gate."""

    def run_main(self, jobs, versions, permissions="read"):
        metadata = {
            "packages": [
                package("newt-core", [dependency("newtui", "^0.1.0", source=GIT)])
            ]
        }
        workflow = {"permissions": {"contents": permissions}, "jobs": jobs}
        workflow["jobs"]["publish-crates"]["strategy"] = {
            "matrix": {"crate": ["newt-core"]}
        }
        fake_path = mock.Mock(return_value=mock.Mock(read_text=lambda: ""))
        out = io.StringIO()
        with mock.patch.object(check_publish_order, "Path", fake_path), \
                mock.patch.object(check_publish_order.yaml, "safe_load", return_value=workflow), \
                mock.patch.object(check_publish_order, "crates_io_versions", lambda _: versions), \
                mock.patch("sys.argv", ["check_publish_order.py", "-"]), \
                mock.patch("sys.stdin", io.StringIO(json.dumps(metadata))), \
                mock.patch("sys.stdout", out):
            code = check_publish_order.main()
        return code, out.getvalue()

    def test_main_reports_both_gate_and_registry_errors(self):
        jobs = PublishGates().jobs()
        jobs["publish-crates"]["needs"] = ["check-publish-order"]
        code, out = self.run_main(jobs, [])
        self.assertEqual(code, 1)
        self.assertIn("'publish-crates' can publish before gate 'npm-preflight' passes", out)
        self.assertIn("crates.io has no release matching it", out)

    def test_main_reports_a_workflow_wide_write_token(self):
        code, out = self.run_main(PublishGates().jobs(), ["0.1.0"], permissions="write")
        self.assertEqual(code, 1)
        self.assertIn("release.yml gives every job a write token", out)

    def test_main_passes_when_both_hold(self):
        code, out = self.run_main(PublishGates().jobs(), ["0.1.0"])
        self.assertEqual(code, 0, out)

    def test_main_runs_the_crates_io_preflight_the_release_job_asks_for(self):
        """release.yml pipes the full resolve to `--crates-io -` (#3163)."""
        metadata = PatchedBuilds().metadata({"newt-core": [("agent-bridle-core", None)]})
        workflow = {"jobs": {"publish-crates": {"strategy": {"matrix": {"crate": ["newt-core"]}}}}}
        preflight = mock.Mock(return_value=1)
        with mock.patch.object(check_publish_order, "Path", mock.Mock()), \
                mock.patch.object(check_publish_order.yaml, "safe_load", return_value=workflow), \
                mock.patch.object(check_publish_order, "crates_io_preflight", preflight), \
                mock.patch("sys.argv", ["check_publish_order.py", "--crates-io", "-"]), \
                mock.patch("sys.stdin", io.StringIO(json.dumps(metadata))):
            code = check_publish_order.main()
        self.assertEqual(code, 1)
        preflight.assert_called_once_with(metadata, ["newt-core"])


class DockDriveTier(unittest.TestCase):
    """#4032: the dock drive greps text the TUI prints, and a change to that
    text did not run it. A stale driver first failed on the v0.9.1 tag, after
    the release run had started. It is an acceptance tier now: every release
    rehearsal runs it and a tag cannot publish past it."""

    ROOT = Path(__file__).resolve().parent.parent / ".github" / "workflows"

    def load(self, name):
        return yaml.safe_load((self.ROOT / name).read_text())

    def test_release_calls_the_drive_and_every_shipping_job_waits_for_it(self):
        jobs = self.load("release.yml")["jobs"]
        self.assertEqual(
            jobs["dock-drive-acceptance"]["uses"], "./.github/workflows/newt-web-drive.yml"
        )
        self.assertIn("dock-drive-acceptance", ACCEPTANCE)
        self.assertEqual(gate_errors(jobs), [])

    def test_the_drive_is_callable_and_a_tag_does_not_start_it_twice(self):
        drive = self.load("newt-web-drive.yml")
        # PyYAML reads the key `on` as the boolean True.
        on = drive.get("on", drive.get(True))
        self.assertIn("workflow_call", on)
        # A tag would start it once by itself and once from release.yml, in
        # one concurrency group that cancels the older run.
        self.assertNotIn("tags", on["push"])
        self.assertIn("github.workflow", drive["concurrency"]["group"])


if __name__ == "__main__":
    unittest.main()

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 14:58 EST | Date: 2026-12-29
