"""Newt's isolated, single-threaded Linux tool bootstrap.

No tool bytes are read until the supplemental kernel filter is active.
The parent has already constrained the filesystem and direct network.
"""

import ctypes
import json
import os
import resource
import sys


class _Instruction(ctypes.Structure):
    _fields_ = [
        ("code", ctypes.c_ushort),
        ("jt", ctypes.c_ubyte),
        ("jf", ctypes.c_ubyte),
        ("k", ctypes.c_uint),
    ]


class _Program(ctypes.Structure):
    _fields_ = [
        ("len", ctypes.c_ushort),
        ("filter", ctypes.POINTER(_Instruction)),
    ]


def _install() -> None:
    # linux/prctl.h and linux/seccomp.h
    pr_set_no_new_privs = 38
    pr_set_seccomp = 22
    seccomp_mode_filter = 2
    rows = json.loads(sys.argv[1])
    if not 0 < len(rows) <= 4096:
        raise RuntimeError("invalid user tool policy")
    instructions = (_Instruction * len(rows))(*(_Instruction(*row) for row in rows))
    policy = _Program(len(rows), instructions)
    prctl = ctypes.CDLL(None).prctl
    if prctl(pr_set_no_new_privs, 1, 0, 0, 0):
        raise RuntimeError("could not restrict process privileges")
    os.closerange(3, min(2**31 - 1, os.sysconf("SC_OPEN_MAX")))
    for axis, cap in (
        (resource.RLIMIT_CPU, 5),
        (resource.RLIMIT_CORE, 0),
        (resource.RLIMIT_AS, 256 * 1024 * 1024),
        (resource.RLIMIT_NOFILE, 64),
    ):
        current = resource.getrlimit(axis)[1]
        limit = cap if current == resource.RLIM_INFINITY else min(current, cap)
        resource.setrlimit(axis, (limit, limit))
    if prctl(pr_set_seccomp, seccomp_mode_filter, ctypes.byref(policy), 0, 0):
        raise RuntimeError("could not install the user tool policy")


_install()
# The packaging program is fixed by Newt. During invocation the first line
# contains the frozen runner. JSON arguments remain on stdin for that runner.
source = sys.argv[2] if len(sys.argv) == 3 else json.loads(sys.stdin.readline())
exec(compile(source, "<newt tool>", "exec"), {"__name__": "__main__"})

# Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 12:42 EST | Date: 2026-12-26
