# Pi 1.10.0 — Close stdin (the only trigger) while the model is streaming

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj-- --session-id c48ec8b1-c1c3-4fbe-a2f4-a398f33ff075`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. One process; long streaming prompt; after the first delta close stdin; wait for exit.

## What to look at

- Pi exits with rc 0 within tens of ms; **no** `agent_end`/`agent_settled` is emitted on stdout.
- The transcript still gets the partial assistant message with `stopReason:"aborted"`.

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.018 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
