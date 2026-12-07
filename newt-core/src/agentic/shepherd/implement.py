"""One shepherd step: a coder, the harness's checks, a reviewer, and the
repair loop (#3409). What ShepherdRunner::round and judge do.

The host is the parent. Each request is one JSON object on stdout, and its
answer one line on stdin. The host composes every brief, holds every grant,
runs every gate and check, and keeps the record; this script decides what to
ask for next. When the host has ended the step it stops answering.
"""
import json
import sys


def call(op, **args):
    args["op"] = op
    sys.stdout.write(json.dumps(args) + "\n")
    sys.stdout.flush()
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


def verdict(kind, reasons):
    return {"kind": kind, "reasons": reasons}


def again(why):
    return verdict("continue", why)


EMPTY = {"tree": "", "diff": "", "paths": []}
# What the harness's move leaves in place of a coder's end.
MOVED = {"error": None, "never_started": False, "end": "unknown", "findings": None, "stopped": False}


class Attempt:
    """What one attempt saw: the last change the host returned, and whether a
    command or a reviewer judged it."""

    def __init__(self, ws):
        self.ws, self.change, self.judged = ws, EMPTY, False

    def read(self, **args):
        change = call("change", ws=self.ws, **args)
        if "error" not in change:
            self.change = change
        return change


def judge(at, commands, coder, sent_back, standing):
    findings = coder["findings"]
    investigation = findings is not None

    def unjudged(why):
        if standing is not None:
            why += "\nWhat an earlier attempt was sent back for still stands:\n" + standing
        return again(why)

    def turned_down(change):
        why = sent_back.get(change["tree"])
        if why is not None:
            return again("the coder left the change as it was when it was sent back:\n" + why)

    def unread(change):
        return verdict("blocked", "the step's change could not be read: " + change["error"])

    left = at.read()
    if "error" in left:
        return unread(left)
    if coder["error"] is not None and coder["never_started"]:
        return verdict("blocked", f"the coder seat ({coder['seat']}) could not start: {coder['error']}")
    if coder["error"] is not None:
        return unjudged("the coder did not finish: " + coder["error"])
    if investigation:
        if left["diff"].strip():
            return verdict("blocked", "the investigation changed its worktree")
        if coder["end"] != "completed" or not findings.strip():
            return again("return the investigation findings with their evidence")
        if findings in sent_back:
            return again("The report still needs the requested correction:\n" + sent_back[findings])
    elif not left["diff"].strip() and not commands:
        return unjudged(f"the coder changed nothing (it ended: {coder['end']})")
    if left["diff"].strip():
        down = turned_down(left)
        if down:
            return down
        change = at.read(format=True)
    else:
        change = at.read()
    if "error" in change:
        return unread(change)
    if investigation and change != left:
        return verdict("blocked", "the worktree changed during the investigation")
    if not investigation and not change["diff"].strip() and not commands:
        return unjudged("the coder's change was only layout, which the formatter undid")
    if change["diff"].strip():
        down = turned_down(change)
        if down:
            return down
    problem = call("gates", ws=at.ws)["problem"]
    if problem:
        return problem
    for command in commands:
        at.judged = True
        call("check", ws=at.ws, command=command)
    problem = call("gates", ws=at.ws, after=True)["problem"]
    if problem:
        return problem
    if not investigation and not change["diff"].strip():
        return verdict("complete", "nothing to change; its check passes")
    asked = False
    while True:
        at.judged = True
        review = call("run", ws=at.ws, role="reviewer", again=asked)
        if review["problem"]:
            return review["problem"]
        if asked or review["error"] is not None or review["said_verdict"]:
            if investigation and review["end"] != "completed":
                return verdict("blocked", "the report review did not finish")
            return review["verdict"]
        if not investigation and not review["verdict_required"]:
            return verdict("complete", "review finished; the role requires no verdict line")
        asked = True


def main():
    step = json.loads(sys.stdin.readline())
    opened = call("open", base=step["base"])
    ws, commands = opened["ws"], opened["commands"]
    sent_back, standing, carry, last = {}, None, None, None
    for attempt in range(1, step["attempts"] + 1):
        at = Attempt(ws)
        moved = attempt == 1 and not step["investigation"] and call("move", ws=ws, attempt=attempt)["moved"]
        coder = MOVED if moved else call("run", ws=ws, role="coder", attempt=attempt, carry=carry)
        if coder["stopped"]:
            at.read()
            last = verdict("blocked", "the operator stopped the coder")
        else:
            last = judge(at, commands, coder, sent_back, standing)
        if last["kind"] == "complete" and at.change["diff"].strip():
            landed = call("land", ws=ws, tree=at.change["tree"])
            if "error" in landed:
                last = verdict("blocked", "the step was accepted but could not be committed: " + landed["error"])
        if last["kind"] != "continue":
            break
        if at.judged:
            key = coder["findings"] if coder["findings"] is not None else at.change["tree"]
            sent_back[key] = standing = last["reasons"]
        carry = last["reasons"]
    call("close", ws=ws, verdict=last)


main()
