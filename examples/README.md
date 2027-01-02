# Newt-Agent Examples

This directory contains example usage snippets for the Newt-Agent codebase.

## Try a Monty rule for issue requests

Run the [interactive demo](monty-policy/demo.py) from the repository root
with [uv](https://docs.astral.sh/uv/). The first run may download Python and
the pinned Monty dependency. The demo uses synthetic requests. It has no
connection to GitHub and makes no changes to Newt's permissions.

```sh
uv run --script examples/monty-policy/demo.py
```

The demo starts with 22 milestone edits in one batch. The simulated host
requires one review. Try these commands in order.

| Command | What changes | Final decision |
| --- | --- | --- |
| `freeze` | Freeze milestone edits during a release | Deny |
| `list 30` | List 30 issues in the task repository | Allow |
| `limit 20` | Require review for reads over 20 issues | Ask |
| `grant` | Try a rule that returns `allow` once | Deny |
| `deny` | Have the host refuse before Monty runs | Deny |
| `reset` | Restore the initial batch and settings | Ask |

Edit [rule.py](monty-policy/rule.py) and press Enter to repeat the request.
For example, make the threshold inclusive by changing `count > limit` to
`count >= limit`, then try `list 50` after a reset. Type `source` to see the
rule or `q` to quit.

The host sends five values to Monty and keeps control of the decision.
The rule can preserve the host decision with `inherit`, require review with
`ask`, or refuse with `deny`. A missing rule, an evaluation error or any
other answer results in denial. The demo stops at the decision. It never
prompts for approval or executes an operation.

Restore the sample rule before running the [checks](monty-policy/test_demo.py).

```sh
uv run --script examples/monty-policy/demo.py --check
```
