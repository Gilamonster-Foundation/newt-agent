# /// script
# requires-python = ">=3.12,<3.15"
# dependencies = ["pydantic-monty==1.7.0"]
# ///
"""Try a Monty rule against synthetic requests and host decisions."""

import sys
from dataclasses import asdict, dataclass, replace
from pathlib import Path

from pydantic_monty import Monty

RULE = Path(__file__).with_name("rule.py")
HOST = {"issue.edit.milestone": "ask", "issue.list": "allow"}
LIMITS = dict(
    max_memory=1_000_000,
    max_recursion_depth=20,
    max_suspensions=1,
    max_feed_duration_secs=0.05,
    max_turn_duration_secs=0.05,
    max_total_sleep_secs=0,
)
HELP = """  edit 22     Request a milestone batch    freeze     Toggle release freeze
  list 30     Read 30 issues               limit 20   Set the review threshold
  foreign     Toggle cross-repo reads      source     Show the current rule
  grant       Try returning 'allow'        fault      Try a failing rule
  deny        Simulate a host refusal      reset      Restore the opening case
  Enter       Repeat with the latest rule  q          Exit"""


@dataclass(frozen=True)
class Facts:
    op: str = "issue.edit.milestone"
    count: int = 22
    foreign: bool = False
    freeze: bool = False
    limit: int = 50


def decide(pool, host, facts, code=None):
    """Return the rule's advice and the final host decision."""
    if host not in ("allow", "ask"):
        return "skipped", "deny"
    try:
        # Read the rule as text. Only Monty evaluates it, with scalar
        # inputs, no mounted files and no host callbacks.
        if code is None:
            code = RULE.read_text(encoding="utf-8") + "\ndecide(op, count, foreign, freeze, limit)"
        with pool.checkout(limits=LIMITS) as vm:
            # Keep the decision trace on the host side. Discard rule prints.
            advice = vm.feed_run(
                code, inputs=asdict(facts), print_callback=lambda _stream, _text: None
            )
    except Exception:
        return "error", "deny"

    # Show the attempted grant in the trace, but never accept it.
    decisions = {"inherit": host, "ask": "ask", "deny": "deny", "allow": "deny"}
    if type(advice) is not str or advice not in decisions:
        return "invalid", "deny"
    return advice, decisions[advice]


def replay(pool, commands):
    facts = Facts()
    for line in commands:
        code = None
        match line.split():
            case [] | ["deny"]:
                pass
            case ["edit" | "list" | "limit" as key, value]:
                if not (
                    value.isascii()
                    and value.isdigit()
                    and len(value) <= 3
                    and 1 <= int(value) <= 100
                ):
                    print("  Use a number from 1 to 100.")
                    continue
                if key == "limit":
                    facts = replace(facts, limit=int(value))
                elif key == "edit":
                    facts = replace(
                        facts, op="issue.edit.milestone", count=int(value), foreign=False
                    )
                else:
                    facts = replace(facts, op="issue.list", count=int(value))
            case ["freeze"]:
                facts = replace(facts, freeze=not facts.freeze)
            case ["foreign"]:
                facts = replace(facts, op="issue.list", foreign=not facts.foreign)
            case ["grant"]:
                code = "'allow'"
            case ["fault"]:
                code = "1 / 0"
            case ["reset"]:
                facts = Facts()
            case ["source"]:
                try:
                    print(RULE.read_text(encoding="utf-8"))
                except (OSError, UnicodeError):
                    print("  Cannot read rule.py.")
                continue
            case ["q" | "quit" | "exit"]:
                break
            case _:
                print(HELP)
                continue

        host = "deny" if line.strip() == "deny" else HOST.get(facts.op, "deny")
        advice, result = decide(pool, host, facts, code)
        scope = "other repo" if facts.foreign else "task repo"
        freeze = "on" if facts.freeze else "off"
        print(f"  {facts.op}   n={facts.count}   {scope}   freeze={freeze}   limit={facts.limit}")
        print(f"  Host {host:<7}  ->  Monty {advice:<9}  ->  Decision {result.upper()}")


def interactive():
    print(HELP)
    yield ""
    while True:
        try:
            yield input("\nmonty > ")
        except (EOFError, KeyboardInterrupt):
            print()
            return


if __name__ == "__main__":
    if sys.argv[1:] == ["--check"]:
        import unittest

        unittest.main(module="test_demo", argv=sys.argv[:1], verbosity=2)
    print("Newt / Monty policy demo    Synthetic requests only")
    print("ASK means one human review. INHERIT keeps the host decision.\n")
    with Monty(max_processes=1) as pool:
        replay(pool, sys.argv[1:] or interactive())
