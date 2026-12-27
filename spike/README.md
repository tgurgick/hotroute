# Decision-call spike (2026-12-27)

Throwaway test kit, kept for reference. It runs agentgateway in front of a
mock provider, with model selection delegated to an external decision
service: first a Node stub, then Switchyard's `switchyard-server` 0.5.0.

- `mock.js` — mock provider on 4701 (chat completions and Anthropic messages;
  `TOOLMODE=1` makes it return a streamed shell tool call, then echo the result)
- `stub.js` — stub decision service on 4702; reads the model to pick from `pick.txt`
- `config.yaml` — agentgateway config (LLM port 4700; routes `auto` → stub, `sy` → Switchyard)
- `routes.toml` — Switchyard route config (port 4123)
- `bench.js` — latency comparison

Binaries used: agentgateway v1.8.1 and v1.9.0-alpha.1 (darwin-arm64 release
downloads, checksums verified), switchyard-server via `cargo install`.
Results are in `../docs/REQUIREMENTS.md`.
