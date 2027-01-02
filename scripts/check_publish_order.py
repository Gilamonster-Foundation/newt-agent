"""Validate release coverage and dependency order from Cargo metadata."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib
import urllib.error
import urllib.request

import yaml

# Release jobs that upload to a registry, and the jobs that can fail without
# uploading. An upload cannot be taken back, so every publish job must reach
# every gate through `needs:` (#2873: v0.8.0 half-published twice).
PUBLISH_JOBS = (
    "publish-crates",
    "build-npm",
    "publish-npm-meta",
    "publish-pypi",
    "publish-pypi-sdist",
)
ACCEPTANCE = ("setup-acceptance", "mcp-import-acceptance", "dock-drive-acceptance")
RELEASE_GATES = (
    *ACCEPTANCE,
    "build-binaries",
    "build-wheels",
    "build-sdist",
    "check-publish-order",
    "npm-preflight",
)
# The uploads of source also wait for this gate's verdict. A `[patch]` applies
# only inside this workspace, so a crate from crates.io gets the unpatched
# release of a patched dependency, and the PyPI sdist keeps the `[patch]` table
# but not the paths it names (#3163). The binaries, npm packages and wheels ship
# what was built here, through the patch, so they do not wait. A hold is a
# warning, not a failure: the rest of the release stays green.
CRATES_IO_GATE = "crates-io-preflight"
SOURCE_UPLOADS = ("publish-crates", "publish-pypi-sdist")
SOURCE_RELEASE = "source_release"
HOLD = f"needs.{CRATES_IO_GATE}.outputs.{SOURCE_RELEASE} == 'true'"
# The builds run beside the acceptance tiers, not after them, so the built
# archives exist before acceptance passes. Every job in release.yml therefore
# waits for both tiers itself, unless it is listed here as publishing nothing:
# the gates, and `sbom`, which only leaves a run artifact. A new job that
# ships something is gated without anyone remembering to list it.
UNGATED = frozenset(RELEASE_GATES) | {CRATES_IO_GATE, "sbom"}
# `needs:` holds a job back only while GitHub's own "every need succeeded"
# check applies. Any status function in `if:` replaces that check, and
# `continue-on-error` on a gate makes its failure count as success.
STATUS_FUNCTION = re.compile(r"\b(always|cancelled|failure|success)\s*\(", re.IGNORECASE)


def gate_errors(jobs):
    """Errors for jobs that can ship before a release gate has passed."""
    errors = [
        f"publish job '{job}' is missing from release.yml"
        for job in PUBLISH_JOBS
        if job not in jobs
    ]
    errors += [
        f"gate '{gate}' holds nothing back: it sets continue-on-error"
        for gate in (*RELEASE_GATES, CRATES_IO_GATE)
        if jobs.get(gate, {}).get("continue-on-error")
    ]
    # The preflight passes when it holds, so `needs:` alone holds nothing.
    errors += [
        f"'{job}' ignores the {CRATES_IO_GATE} verdict: its `if:` must require {HOLD}"
        for job in SOURCE_UPLOADS
        if job in jobs and HOLD not in str(jobs[job].get("if", ""))
    ]
    run = " ".join(str(s.get("run", "")) for s in jobs.get(CRATES_IO_GATE, {}).get("steps", []))
    if CRATES_IO_GATE in jobs and not ("--crates-io" in run and "--all-features" in run):
        errors.append(
            f"gate '{CRATES_IO_GATE}' must run check_publish_order.py --crates-io "
            "on the --all-features resolve"
        )
    for job, spec in jobs.items():
        if job in SOURCE_UPLOADS:
            gates = (*RELEASE_GATES, CRATES_IO_GATE)
        elif job in PUBLISH_JOBS:
            gates = RELEASE_GATES
        elif job in UNGATED:
            continue
        else:
            gates = ACCEPTANCE
        seen, todo = set(), [job]
        while todo:
            needs = jobs.get(todo.pop(), {}).get("needs", [])
            for need in [needs] if isinstance(needs, str) else needs:
                if need not in seen:
                    seen.add(need)
                    todo.append(need)
        for gate in gates:
            if gate not in seen:
                errors.append(f"'{job}' can publish before gate '{gate}' passes")
        if status := STATUS_FUNCTION.search(str(spec.get("if", ""))):
            errors.append(
                f"'{job}' can run after a failed gate: its `if:` uses {status.group(1)}()"
            )
    return errors


def token_errors(workflow):
    """Errors for a repository write token on a job that the tiers do not gate.

    The exemption in `UNGATED` is by job name and the check cannot read steps,
    so an exempt job must not be able to write to the repository at all.
    """

    def writes(permissions):
        return permissions is None or "write" in str(permissions)

    errors = []
    if writes(workflow.get("permissions")):
        errors.append(
            "release.yml gives every job a write token: grant write to gated jobs only"
        )
    for job, spec in workflow["jobs"].items():
        if job in UNGATED and "permissions" in spec and writes(spec["permissions"]):
            errors.append(f"'{job}' holds a write token before the acceptance tiers pass")
    return errors


def check(packages, matrix):
    """Return actionable errors without dropping renamed or optional dependencies."""
    by_name = {p["name"]: p for p in packages}
    positions = {name: i for i, name in enumerate(matrix)}
    errors = []
    if len(positions) != len(matrix):
        errors.append("duplicate crate in publish matrix")
    for name, package in by_name.items():
        if package.get("publish") != [] and name not in positions:
            errors.append(
                f"'{name}' is publishable but missing from the publish matrix"
            )
    for name in matrix:
        if name not in by_name:
            errors.append(f"'{name}' is not a workspace package")
            continue
        package = by_name[name]
        if package.get("publish") == []:
            errors.append(f"'{name}' is marked publish = false")
        for dep in package["dependencies"]:
            if dep.get("kind") == "dev" and dep["req"] == "*":
                continue  # Cargo strips path-only test helpers; pinning can create cycles.
            target = dep["name"]  # Actual package name, not a local dependency alias.
            if dep["req"] == "*":
                errors.append(f"'{name}' has an unversioned dependency on '{target}'")
            if target not in by_name:
                continue
            expected = "=" + by_name[target]["version"]
            if dep["req"] != expected:
                errors.append(f"'{name}' must pin '{target}' to {expected}")
            if target not in positions:
                errors.append(f"'{name}' depends on missing '{target}'")
            elif positions[target] >= positions[name]:
                errors.append(f"'{name}' is published before dependency '{target}'")
    return errors


def _load_toml(path):
    with open(path, "rb") as f:
        return tomllib.load(f)


def _declares_version(package, dep, load, workspace_manifest):
    """Whether the dev-dependency's declaration carries a `version` key.

    Metadata reports `req: "*"` both for an omitted version (Cargo strips that
    dev helper) and for an explicit `version = "*"` (Cargo ships it), so only
    the declaration can tell them apart. Anything unreadable counts as
    versioned, which keeps the dependency checked (fail closed).
    """
    key = dep.get("rename") or dep["name"]
    try:
        manifest = load(package["manifest_path"])
        if dep.get("target"):
            manifest = manifest["target"][dep["target"]]
        table = manifest.get("dev-dependencies", manifest.get("dev_dependencies", {}))
        entry = table[key]
        if isinstance(entry, dict) and entry.get("workspace") is True:
            entry = load(workspace_manifest)["workspace"]["dependencies"][key]
    except (OSError, KeyError, TypeError, AttributeError, tomllib.TOMLDecodeError):
        return True
    return not isinstance(entry, dict) or "version" in entry


def git_dependencies(packages, matrix, load=_load_toml, workspace_manifest="Cargo.toml"):
    """(crate, dependency, req) for every shipped git dependency of a published crate.

    `cargo publish` drops the git source and resolves `req` on crates.io, so a
    git-only dependency blocks the upload (v0.8.0: newtui was never on crates.io).
    Cargo strips only a dev-dependency declared without a `version` key.
    """
    published = set(matrix)
    return [
        (p["name"], d["name"], d["req"])
        for p in packages
        if p["name"] in published
        for d in p["dependencies"]
        if (d.get("source") or "").startswith("git+")
        and not (
            d.get("kind") == "dev"
            and d["req"] == "*"
            and not _declares_version(p, d, load, workspace_manifest)
        )
    ]


_VERSION = re.compile(
    r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z.-]+)?"
)
_COMPARATOR = re.compile(
    r"(=|>=|>|<=|<|~|\^)?\s*(\d+|[*xX])(?:\.(\d+|[*xX]))?(?:\.(\d+|[*xX]))?"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z.-]+)?"
)


def _pre_key(pre):
    """SemVer precedence: a release outranks any prerelease of the same triple."""
    if not pre:
        return ((2,),)
    return tuple((0, int(i), "") if i.isdigit() else (1, 0, i) for i in pre.split("."))


def parse_version(text):
    """(major, minor, patch, pre); build metadata is dropped, as Cargo ignores it."""
    m = _VERSION.fullmatch(text.strip())
    if not m:
        raise ValueError(f"invalid version {text!r}")
    return int(m[1]), int(m[2]), int(m[3]), m[4] or ""


def parse_req(text):
    """Cargo requirement -> comparators (op, major, minor|None, patch|None, pre).

    `*` yields no comparators; a bare requirement is caret.
    """
    comparators = []
    for part in text.split(","):
        part = part.strip()
        m = _COMPARATOR.fullmatch(part)
        if not m:
            raise ValueError(f"cannot parse requirement {text!r}")
        op, *nums, pre = m.groups()
        fields = [None if n is None or n in "*xX" else int(n) for n in nums]
        wild = any(n is not None and n in "*xX" for n in nums)
        if wild:
            # A wildcard ends the version; nothing concrete may follow it.
            first = next(i for i, n in enumerate(nums) if n is not None and n in "*xX")
            if any(f is not None for f in fields[first:]) or pre or op not in (None, "="):
                raise ValueError(f"cannot parse requirement {text!r}")
            if fields[0] is None:
                if len(text.split(",")) > 1:
                    raise ValueError(f"cannot parse requirement {text!r}")
                continue  # `*`: matches every release
            op = "*"
        elif pre and fields[2] is None:
            raise ValueError(f"cannot parse requirement {text!r}")
        comparators.append((op or "^", *fields, pre or ""))
    return comparators


def _compare(op, major, minor, patch, pre, ver):
    vmaj, vmin, vpat, vpre = ver
    if op in ("=", "*"):
        return (
            vmaj == major
            and minor in (None, vmin)
            and patch in (None, vpat)
            and vpre == pre  # a wildcard, too, excludes prereleases on its own
        )
    if op in (">", "<"):
        sign = 1 if op == ">" else -1
        for want, have in ((major, vmaj), (minor, vmin), (patch, vpat)):
            if want is None:
                return False
            if have != want:
                return (have - want) * sign > 0
        return (_pre_key(vpre) > _pre_key(pre)) == (sign > 0) and vpre != pre
    if op in (">=", "<="):
        return _compare("=", major, minor, patch, pre, ver) or _compare(
            op[0], major, minor, patch, pre, ver
        )
    if vmaj != major:
        return False
    if op == "~":
        if minor is not None and vmin != minor:
            return False
        if patch is not None and vpat != patch:
            return vpat > patch
    else:  # caret: compatible up to the leftmost non-zero component
        if minor is None:
            return True  # `^1` is the one partial form with no prerelease rule
        if patch is None:
            return vmin >= minor if major > 0 else vmin == minor
        if vmin != minor:
            return major > 0 and vmin > minor
        if vpat != patch:
            return (major > 0 or minor > 0) and vpat > patch
    return _pre_key(vpre) >= _pre_key(pre)


def req_matches(req, version):
    """Cargo's `VersionReq::matches`: every comparator holds, and a prerelease
    matches only a comparator that names a prerelease of the same triple."""
    comparators = parse_req(req) if isinstance(req, str) else req
    ver = parse_version(version)
    if not all(_compare(*c, ver) for c in comparators):
        return False
    return not ver[3] or any(
        c[4] and c[1:4] == ver[:3] for c in comparators
    )


def registry_gaps(git_deps, versions_of):
    """Errors for git dependencies whose `req` no crates.io release satisfies.

    Each crate is looked up once per run; a failed lookup is a gap, never a pass.
    """
    errors = []
    seen = {}
    for crate, dep, req in git_deps:
        try:
            comparators = parse_req(req)
        except ValueError:
            errors.append(f"'{crate}' depends on '{dep}' with {req!r}: cannot parse it")
            continue
        if dep not in seen:
            try:
                seen[dep] = versions_of(dep)
            except RegistryError as error:
                seen[dep] = error
        if isinstance(seen[dep], RegistryError):
            errors.append(
                f"'{crate}' depends on '{dep}' {req} from git, but could not query "
                f"crates.io for it ({seen[dep]}); failing closed"
            )
            continue
        if not any(_matches_quietly(comparators, v) for v in seen[dep]):
            errors.append(
                f"'{crate}' depends on '{dep}' {req} from git, but crates.io has no "
                f"release matching it; publish '{dep}' to crates.io first"
            )
    return errors


def _matches_quietly(comparators, version):
    """An index entry we cannot parse satisfies nothing (fail closed)."""
    try:
        return req_matches(comparators, version)
    except ValueError:
        return False


REGISTRY_TIMEOUT = 20  # seconds per request; the hook and CI must not hang.


class RegistryError(RuntimeError):
    """crates.io could not be queried; the preflight treats this as a gap."""


def crates_io_versions(name, urlopen=urllib.request.urlopen):
    """Non-yanked versions from the crates.io sparse index.

    A 404 means "never published" and returns no versions; every other
    failure raises RegistryError so the caller fails closed.
    """
    lower = name.lower()
    if len(lower) <= 2:
        path = f"{len(lower)}/{lower}"
    elif len(lower) == 3:
        path = f"3/{lower[0]}/{lower}"
    else:
        path = f"{lower[:2]}/{lower[2:4]}/{lower}"
    try:
        with urlopen(
            f"https://index.crates.io/{path}", timeout=REGISTRY_TIMEOUT
        ) as resp:
            lines = resp.read().decode().splitlines()
        entries = [json.loads(line) for line in lines if line]
        return [e["vers"] for e in entries if not e.get("yanked")]
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return []
        raise RegistryError(f"HTTP {error.code}") from error
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise RegistryError(f"{type(error).__name__}: {error}") from error


CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def patch_entries(manifest):
    """Each `[patch]` entry as (source, key, table).

    cargo also takes a bare version requirement as an entry, which reads here as
    `{"version": requirement}`, so that every reader sees a table.
    """
    return [
        (source, key, entry if isinstance(entry, dict) else {"version": entry})
        for source, table in manifest.get("patch", {}).items()
        for key, entry in table.items()
    ]


def patched_builds(metadata, matrix, manifest):
    """{patched package: [published crates that build it]} (#3163).

    `[patch]` applies only inside this workspace, so a crates.io user builds the
    unpatched release instead: published newt-core 0.8.x called agent-bridle APIs
    that only the vendored patch carried, and did not compile. `metadata` is the
    `cargo metadata --all-features` resolve, so a patch reached only through an
    optional feature counts too. A dev-dependency is never built for a crates.io
    user, so dev edges are not followed.
    """
    names = {entry.get("package", key) for _, key, entry in patch_entries(manifest)}
    packages = {p["id"]: p for p in metadata["packages"]}
    deps = {
        node["id"]: [
            d["pkg"] for d in node["deps"] if any(k["kind"] != "dev" for k in d["dep_kinds"])
        ]
        for node in metadata["resolve"]["nodes"]
    }
    found = {}
    for root in metadata["workspace_members"]:
        if packages[root]["name"] not in matrix:
            continue
        seen, todo = set(), [root]
        while todo:
            for dep in deps[todo.pop()]:
                if dep not in seen:
                    seen.add(dep)
                    todo.append(dep)
        for dep in seen:
            if packages[dep]["name"] in names and packages[dep]["source"] != CRATES_IO:
                found.setdefault(packages[dep]["name"], []).append(packages[root]["name"])
    return {name: sorted(crates) for name, crates in sorted(found.items())}


def path_patches(manifest):
    """`[patch]` entries that name a local path (#3163).

    maturin copies the root manifest into the sdist but not the patched paths,
    and cargo refuses a missing patch path even when nothing uses it, so any one
    of them breaks the sdist build.
    """
    return sorted(key for _, key, entry in patch_entries(manifest) if "path" in entry)


# Where the root manifest names each patched package that may reach crates.io
# users without its `[patch]`, with the reason that is acceptable (#3163).
PUBLISH_UNPATCHED = ("workspace", "metadata", "newt", "publish-unpatched")


def unpatched_acceptances(manifest, names):
    """({package: reason}, {package: why it does not count}) for `names` (#3163).

    An acceptance is a `[workspace.metadata.newt.publish-unpatched.<package>]`
    table with a non-empty `reason` and the `rev` of the one `[patch]` it was
    decided for. A `[patch]` on another rev may carry a fix that decision never
    weighed, so its acceptance does not count until it is made again for that
    rev. The rev must be a full commit id, because cargo also takes a ref, and a
    branch moves.
    """
    table, accepted, refused = manifest, {}, {}
    for depth, key in enumerate(PUBLISH_UNPATCHED, 1):
        table = table.get(key, {})
        if not isinstance(table, dict):
            where = ".".join(PUBLISH_UNPATCHED[:depth])
            return accepted, {name: f"[{where}] is not a table" for name in names}
    for name in names:
        if name not in table:
            continue
        entry = table[name]
        if not isinstance(entry, dict):
            refused[name] = "its acceptance is not a table with a rev and a reason"
            continue
        reason, rev = entry.get("reason"), entry.get("rev")
        revs = [
            patch.get("rev")
            for _, key, patch in patch_entries(manifest)
            if patch.get("package", key) == name
        ]
        if not isinstance(reason, str) or not reason.strip():
            refused[name] = "its acceptance gives no reason"
        elif not isinstance(rev, str) or not rev:
            refused[name] = "its acceptance names no rev"
        elif not re.fullmatch(r"[0-9a-f]{40}", rev):
            refused[name] = (
                f"its acceptance names rev {rev}, not a full commit id in lowercase hex"
            )
        elif len(revs) != 1:
            refused[name] = f"its [patch] has {len(revs)} entries, and an acceptance covers one"
        elif revs != [rev]:
            named = f"rev {revs[0]}" if revs[0] else "no rev"
            refused[name] = f"it was accepted for rev {rev}, but its [patch] names {named}"
        else:
            accepted[name] = " ".join(reason.split())
    return accepted, refused


def without_patches(text, packages):
    """`Cargo.toml` text without the `[patch]` entries that replace `packages`.

    Each entry must be one line of its `[patch.<source>]` table, so removing the
    line removes the whole entry. Raises ValueError when one is not.
    """
    wanted = {
        (source, key)
        for source, key, entry in patch_entries(tomllib.loads(text))
        if entry.get("package", key) in packages
    }
    kept, removed, table = [], set(), ""
    for line in text.splitlines(keepends=True):
        if header := re.match(r"\s*\[\[?([^\[\]]+)\]", line):
            table = header.group(1).strip()
        key = re.match(r'\s*"?([\w.-]+)"?\s*=', line)
        if key and table.startswith("patch.") and line.count("{") == line.count("}"):
            entry = (table.removeprefix("patch.").strip('"'), key.group(1))
            if entry in wanted:
                removed.add(entry)
                continue
        kept.append(line)
    if missing := wanted - removed:
        raise ValueError(f"no one-line [patch] entry for {sorted(missing)}")
    return "".join(kept)


def compiles_unpatched(root, packages, crates, run=subprocess.run):
    """Whether `crates` compile once the `[patch]` entries for `packages` are gone.

    It rewrites `Cargo.toml` in place, and cargo then rewrites `Cargo.lock`, so it
    runs in the release preflight's throwaway checkout; it restores both files.
    The crates build with their default features, as `cargo install` builds
    them: CI proves no `--all-features` build (`embedded-cuda` needs CUDA).
    """
    manifest, lock = Path(root, "Cargo.toml"), Path(root, "Cargo.lock")
    text = manifest.read_text()
    locked = lock.read_text() if lock.exists() else None
    unpatched = without_patches(text, packages)
    try:
        manifest.write_text(unpatched)
        args = ["cargo", "check"]
        for crate in crates:
            args += ["-p", crate]
        return run(args, cwd=root).returncode == 0
    finally:
        manifest.write_text(text)
        if locked is None:
            lock.unlink(missing_ok=True)
        else:
            lock.write_text(locked)


def _record_output(key, value):
    """Append `key=value` to the GitHub step output, when there is one."""
    if path := os.environ.get("GITHUB_OUTPUT"):
        with open(path, "a", encoding="utf-8") as output:
            output.write(f"{key}={value}\n")


def _command(kind, message):
    """Print a workflow command, its message escaped as GitHub's toolkit does.

    A manifest value can hold a newline. Unescaped, it would end this command and
    start a line that the runner reads as a command of its own.
    """
    for raw, escaped in (("%", "%25"), ("\r", "%0D"), ("\n", "%0A")):
        message = message.replace(raw, escaped)
    print(f"::{kind}::{message}")


def crates_io_preflight(
    metadata, matrix, load=_load_toml, record=_record_output, compiles=compiles_unpatched
):
    """Record whether the uploads of source can ship (#3163).

    The verdict is the job's `source_release` output, which each upload of source
    requires. A hold warns and exits 0, so the binaries, npm packages and wheels
    ship from a green run.

    A patched package stops holding only when the root manifest accepts its
    absence for the patched rev (`unpatched_acceptances`), AND the published
    crates that build it compile without the patch. The acceptance is the
    decision: a patch that carries a security fix compiles without it too. The
    build is the proof that crates.io users can compile at all.
    """
    root = metadata.get("workspace_root", ".")
    manifest = load(os.path.join(root, "Cargo.toml"))
    found = patched_builds(metadata, matrix, manifest)
    paths = path_patches(manifest)
    accepted, refused = unpatched_acceptances(manifest, found)
    trial = {name: crates for name, crates in found.items() if name in accepted}
    shipped, why = set(), ""
    if trial:
        crates = sorted({crate for crates in trial.values() for crate in crates})
        try:
            if compiles(root, set(trial), crates):
                shipped = set(trial)
        except ValueError as error:
            why = f"its entry cannot be removed to check: {error}"
    for name, crates in found.items():
        if name in shipped:
            _command("notice", f"crates.io: '{name}' ships without its [patch]: {accepted[name]}")
        elif name in accepted:
            _command(
                "warning",
                f"crates.io: '{name}' may ship without its [patch], but "
                + (why or f"these crates do not compile without it: {', '.join(crates)}")
                + " (#3163)",
            )
        elif name in refused:
            _command(
                "warning",
                f"crates.io: '{name}' may not ship without its [patch]: {refused[name]} (#3163)",
            )
        else:
            _command(
                "warning",
                f"crates.io: '{name}' comes from this workspace's [patch], which "
                f"crates.io users do not get, and {len(crates)} published crates build it: "
                f"{', '.join(crates)}. Release the patched code upstream and remove the "
                "patch (#3163)",
            )
    for name in paths:
        _command(
            "warning",
            f"sdist: [patch] '{name}' names a local path, which the sdist "
            "does not carry, so pip cannot build it. Remove the path patch (#3163)",
        )
    held = bool(set(found) - shipped or paths)
    record(SOURCE_RELEASE, "false" if held else "true")
    if held:
        _command("notice", "Holding the crates.io upload and the PyPI sdist (#3163)")
    else:
        print(f"source preflight OK: none of {len(matrix)} crates needs a [patch] to compile")
    return 0


def topological_order(packages):
    """Return every publishable package in dependency order, or identify a cycle."""
    names = {p["name"] for p in packages if p.get("publish") != []}
    remaining = {
        p["name"]: {
            d["name"]
            for d in p["dependencies"]
            if d["name"] in names and (d.get("kind") != "dev" or d["req"] != "*")
        }
        for p in packages
        if p["name"] in names
    }
    order = []
    while remaining:
        ready = sorted(n for n, deps in remaining.items() if deps <= set(order))
        if not ready:
            raise ValueError("dependency cycle among: " + ", ".join(sorted(remaining)))
        order.extend(ready)
        for name in ready:
            del remaining[name]
    return order


def main():
    """`[--crates-io] <metadata.json | ->`: the publish checks, or the crates.io preflight."""
    source = sys.argv[-1]
    metadata = (
        json.load(sys.stdin)
        if source == "-"
        else json.loads(Path(source).read_text())
    )
    workflow = yaml.safe_load(Path(".github/workflows/release.yml").read_text())
    matrix = workflow["jobs"]["publish-crates"]["strategy"]["matrix"]["crate"]
    if sys.argv[1] == "--crates-io":
        return crates_io_preflight(metadata, matrix)
    errors = check(metadata["packages"], matrix) + gate_errors(workflow["jobs"])
    errors += token_errors(workflow)
    errors += registry_gaps(
        git_dependencies(
            metadata["packages"],
            matrix,
            workspace_manifest=os.path.join(metadata.get("workspace_root", "."), "Cargo.toml"),
        ),
        crates_io_versions,
    )
    for error in errors:
        _command("error", f"publish matrix: {error}")
    if errors:
        try:
            order = topological_order(metadata["packages"])
            print("A valid topological order would be:")
            for name in order:
                print(f"          - {name}")
        except ValueError as error:
            _command("error", str(error))
        return 1
    print(f"publish matrix OK: {len(matrix)} crates in topological order")
    return 0


if __name__ == "__main__":
    sys.exit(main())
