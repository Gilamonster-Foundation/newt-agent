# Plan execution and flock members

Use `newt plan` to run a finite set of steps in a Git repository. In chat,
use `/flock` to manage members that can stay active across turns.

## Review a plan before running it

```sh
newt plan --goal "Add a regression test for empty input" --output steps.toml
newt plan steps.toml
```

The first command asks a model to write a plan. The second prints a preview
without calling a model. Review the dependencies, file permissions and
`verify` commands in the TOML. Authored plans start with restricted permissions.
Grant only the access needed for each step.

```sh
newt plan steps.toml --execute
```

This approves the file, including its acceptance commands. Shepherd assigns
a coder and reviewer to each leaf in dependency order. They work in an
isolated Git worktree. A step can succeed without a commit when the existing
tree already passes its check. A failed step stops execution.

The default limit is eight leaves. Use `--max-leaves` to set a different
limit. Once a step runs, Newt writes `steps.run.toml` next to the source and
leaves `steps.toml` alone. Changed steps land on `shepherd/*` branches.
Use the final `flock/*` branch and commit printed by a completed run to
review the combined changes.

The former `--shepherd` switch is accepted for one release. It has no
effect. Passing it with a file alone still previews that file.

## Run once with an independent check

```sh
newt plan --goal "Cover empty input in the parser tests" --one-shot --locked-verify "cargo test"
newt plan steps.toml --one-shot --locked-verify "cargo test"
```

Pick one of these commands. The first authors and runs a plan, then records
the run in `plan.run.toml` in the current directory. The second runs an
existing plan with the same one-shot policy and writes `steps.run.toml`.

One-shot grants each step worktree read and write access. The step grants
deny execution and network access. The host runs the acceptance check
separately. Newt discards `verify` commands supplied by the plan in this
mode. Use `--execute` after reviewing a file if its own restrictions and
checks are essential.

Newt chooses the first available check in this order.

1. `--locked-verify`, which applies to every step and requires `--one-shot`.
2. `shepherd_check` under `[tui]`.
3. The project check, in order of preference. A Justfile selects `just check`,
   a Cargo manifest selects `cargo test`, and `pyproject.toml`, `pytest.ini`
   or `tox.ini` selects `pytest -x`.

If no check is available, Newt stops. Review the project check and any
formatting commands before running an unfamiliar repository.
`NEWT_FLOCK_NORMALIZE` overrides the formatter. Set it to `none` to skip
formatting.

## Work with members in chat

- `/flock` lists members. Use `/flock new [name]` or `/flock stop <name>`
  to start or stop one.
- `/flock shepherd on` hands approved multi-step chat plans to a coder and
  reviewer. `/flock shepherd off` keeps implementation with the planner.
  This preference affects chat only. CLI plan execution always uses shepherd.
- `/settings shepherd-coder` and `/settings shepherd-reviewer` select member
  routes. To save a choice, set `shepherd_coder` or `shepherd_reviewer`
  under `[tui]` with a configured backend and optional model. See the
  [interactive controls](../../newt-tui/README.md#shepherd-mode-and-the-sub-agent-list).

## Migrate old configuration

Newt rejects `[crew]`, `[crews.<name>]`, `crews/*.toml` drop-ins and the
`crew` flag in persona front matter, including `false`. It leaves the
original files in place. There is no automatic translation of permissions.

1. Check the user and project configurations, adjacent drop-ins and active
   personas. Save a copy of any settings you intend to replace.
2. Review limits on files, commands, network access and calls. Preserve
   required restrictions in role profiles and permissions before using the
   new commands. If a limit cannot be represented, keep that workflow paused.
3. Move old drop-ins out of the active directories. Remove the old keys
   after review. Use `newt config` to confirm that configuration loads.

Use the member controls above in place of `/crew` and the old `/team`
guidance. For standalone tasks, replace `newt crew` with a reviewed plan or
an explicit one-shot run. The old `crew` and `compose_roster` tools are
gone. Setting `NEWT_TEAM` has no effect. Remove it from launch scripts.

## Read headless events

`newt headless --events` writes a contract record with
`contract_version = "3"`. Inspect `effective_config.flock` and, when
present, `receipt.features.flock`. A headless worker can serve as a member
but has no launcher for more members. It reports `off` and `unsupported`,
including with `--obsessive`. Requiring `flock` stops before inference.

Branch on the contract version when reading archived runs. Versions 1
and 2 used `crew` for a different runner. Keep those measurements separate.

Model: GPT-6 | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 17:48 EST | Date: 2026-12-23
