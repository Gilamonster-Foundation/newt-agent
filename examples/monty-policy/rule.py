"""Monty evaluates this function with synthetic facts from demo.py."""


def decide(op, count, foreign, freeze, limit):
    if op == "issue.edit.milestone" and freeze:
        return "deny"
    if op == "issue.list" and (foreign or count > limit):
        return "ask"
    return "inherit"
