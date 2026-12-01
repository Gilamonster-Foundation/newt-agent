# newtd

Run `newtd` on the control machine to expose role names from already running vLLM engines. Clients can ask for `planner` or `coder` in an OpenAI-compatible chat request. The operator maps each role to a served model name, including any LoRA alias registered on that engine. Inference and model weights stay on the worker. The same arrangement works on one machine.

## Configure the roles

Save this example as `serving.toml`. Replace the example URLs with reachable, trusted, direct vLLM API bases. The served names must match the workers' registrations.

```toml
budget_mib = 98304

[profiles.plan]
endpoint = "http://127.0.0.1:8001/v1"
model = "nemotron"
worker_peak_mib = 32768

[profiles.code]
endpoint = "http://127.0.0.1:8002/v1"
model = "qwen"
worker_peak_mib = 20480

[profiles.mac]
endpoint = "http://127.0.0.1:8002/v1"
model = "qwen-macos-v1"
worker_peak_mib = 20480

[roles]
planner = "plan"
coder = "code"
macos_worker = "mac"
```

The capacity values above are illustrative. Set the worker budget after reserving memory for the OS and other services. Measure each worker's peak at its configured context, concurrency and adapter set. Profiles sharing a canonical API base refer to one directly addressed worker and share its peak. Use a unique direct address per worker. The preview estimates simultaneous fit from this configuration. It does not sample live memory, reserve capacity, or start and stop workers.

## Run and query

```sh
cargo build -p newtd
target/debug/newtd --config serving.toml plan planner coder macos_worker
```

The example requires 53,248 MiB for two engines. Preview works offline. Setting `NEWTD_TOKEN` to a secret bearer token in the service environment enables the HTTP API. Start the daemon with:

```sh
target/debug/newtd --config serving.toml
```

The default listener is loopback on port 8787. For remote use, put it behind a TLS reverse proxy and restrict access to worker endpoints. The credential grants access to every configured role. Use this version within one trust domain. Restart after changing the catalog.

```sh
curl -H "Authorization: Bearer ${NEWTD_TOKEN}" http://127.0.0.1:8787/v1/models

curl -H "Authorization: Bearer ${NEWTD_TOKEN}" -H 'Content-Type: application/json' \
  -d '{"roles":["planner","coder","macos_worker"]}' http://127.0.0.1:8787/control/v1/plans

curl -N -H "Authorization: Bearer ${NEWTD_TOKEN}" -H 'Content-Type: application/json' \
  -d '{"model":"planner","messages":[{"role":"user","content":"Plan a file export."}],"stream":true}' \
  http://127.0.0.1:8787/v1/chat/completions
```

Discovery lists configured roles. It does not probe worker health. A chat request selects exactly one configured upstream, rewrites the model field and passes chat messages, tool definitions and streaming output through. The client credential is scoped to the daemon. Configure network access between daemon and workers accordingly.

## License

Apache-2.0, as specified in the workspace license.
