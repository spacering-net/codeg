# Pi 1.10.0 — One approval request answered (extension `confirm`)

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj-- --session-id f7381ea3-6413-4bea-94e9-7f4f20cda3cd -e /NDLIVE/tools/ext/codeg-ext.ts`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `CODEG_LIVE_PERMISSION`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. One process with `-e codeg-ext.ts` and `CODEG_LIVE_PERMISSION=1`: the extension's `tool_call` hook calls `ctx.ui.confirm("__codeg_permission__", <JSON payload with nonce>)`; the client answers `{confirmed:true}`; the bash tool runs; the turn completes.

## What to look at

- `extension_ui_request{method:"confirm"}` arrives **after** `tool_execution_start` for that call (the `tool_call` hook runs inside tool execution) and before any `tool_execution_update`; the payload's `toolCallId` is the composite `call_…|fc_…` id.
- Pi has no native approvals; this is the only approval path (R3).

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
