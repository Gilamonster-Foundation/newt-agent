# A failed Cargo build recorded as passed in replay 2488-r9

On September 23, 2026, headless replay `2488-r9` ran Newt 0.8.0 at
`6142ddb4a6e2`. The replay started at 07:43:18 UTC. Its first
`run_command` was tool call 15. [Newt revision](https://github.com/Gilamonster-Foundation/newt-agent/commit/6142ddb4a6e2da9e0ba1e1c8d3ad55bae7fbc7ed)

The console transcript (lines 119–123) records the command and the last
visible line from Cargo. The command is unwrapped here.

```sh
cargo +stable test -j 4 -p newt-core --test config_publishing_ratchet 2>&1 | tail -40
```

```text
warning: build failed, waiting for other jobs to finish...
```

The same call in the replay’s solve result (trace line 53, trajectory
entry 15, counting from one) records the shell execution as passed.

```json
{"args_digest":"command fs_read b3:451ab5d3d0156fe3","duration_ms":133782,"execution":"passed","ok":true,"tool":"run_command"}
```

The shell reported the status of the final `tail` process. Cargo’s output
records the build failure. The replay does not record Cargo’s numeric exit
code. The routing change that followed cites this same command. [PR #2549](https://github.com/Gilamonster-Foundation/newt-agent/pull/2549)
