# Pi 1.10.0 — Resume when the session's provider no longer exists (provider renamed `gs` → `gs2`)

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-gs2/agent/sessions/--NDLIVE-ws-proj-- --session /NDLIVE/home-gs2/agent/sessions/--NDLIVE-ws-proj--/2026-12-21T11-34-40-841Z_b99595c4-def2-447b-916a-9b5c81ffba13.jsonl`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. A copy of the `resume` session placed in an agent dir whose only provider is `gs2` (same endpoint and key); `get_state`; one prompt.

## What to look at

- stderr `Warning: Could not restore model gs/gpt-5.6-sol. Using gs2/gpt-5.6-sol`; `get_state.model` = `gs2/gpt-5.6-sol`.
- Pi appends **no** `model_change` entry: only a `system` patch of the `model` section, and the new assistant message names `provider:"gs2"`.

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
