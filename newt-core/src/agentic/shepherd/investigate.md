+++
role = "investigate"
description = "Inspects a problem and returns findings with evidence for the next step."
[gates]
pre = ["fresh-worktree", "session-grants", "read-only"]
post = ["findings"]
[caveats]
fs_write = "none"
net = "none"
+++

Investigate the question in the brief. Cite concrete evidence such as a file and
line, job name or diagnostic. Explain what is still unknown. Return your
findings in your closing message so the reviewer and later members can read them.
