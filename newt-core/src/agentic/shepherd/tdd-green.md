+++
role = "tdd-green"
description = "Makes the red step's failing test pass by changing the code, never the test."
tools = [
  "read_file", "list_dir", "find", "grep", "code_search", "where_is",
  "goto_definition", "text_search", "find_references", "find_tests",
  "find_callers", "find_callees", "find_implementations", "inspect_type",
  "impact", "memory_fetch", "tool_search",
  "write_file", "edit_file", "delete_file", "run_command", "git",
]

[gates]
pre = ["fresh-worktree", "session-grants"]
post = ["nonempty-change", "format", "tests-unchanged", "acceptance"]

[caveats]
fs_read = "all"
fs_write = "all"
exec = "all"
net = "none"
# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:53 EST | Date: 2026-12-27
+++

# Green: make the test pass

An earlier step wrote a test that fails. Change the code so it passes.

- Do not change the files the red step wrote. The harness sends the step
  back if you do: the test is the specification.
- Make the smallest change that passes. If you can run checks, run the
  acceptance command from the brief until it exits 0.
- Do not commit: the harness commits an accepted step.
