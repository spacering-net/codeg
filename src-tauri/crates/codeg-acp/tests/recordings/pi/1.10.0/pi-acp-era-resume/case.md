# Pi 1.10.0 — Native resume of a pi-acp-era conversation (synthetic file) with the Codeg extension

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj-- --session /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj--/2026-12-21T07-00-00-000Z_807c75dc-bcb8-4a52-aa96-79fc0319f5d7.jsonl -e /NDLIVE/tools/ext/codeg-ext.ts`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `CODEG_LIVE_MCP_SCRIPT`, `CODEG_LIVE_PYTHON`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `removed-codeg` → `wire.removed-codeg.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj-- --session /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj--/2026-12-21T07-00-00-000Z_f7e3131d-74c8-499b-9c3f-3345887694b5.jsonl -e /NDLIVE/tools/ext/codeg-ext.ts`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `CODEG_LIVE_MCP_SCRIPT`, `CODEG_LIVE_PYTHON`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `transcript/main-input/` is a synthetic session in pi-acp's shape: default per-cwd folder, header id = filename uuid, a `system` message declaring only `read,bash,edit,write`, a user message in pi-acp's prompt form (`[Context] file://…`), an assistant reply, a pi-acp auto-title `session_info`.
2. `main`: `--session-dir <D> --session <file> -e codeg-ext.ts`; `get_state`; `/codeg-tools`; a prompt calling `mcp__codeg__get_session_info`. `transcript/main/` is the file afterwards.
3. `removed-codeg`: same, but the input transcript added and then removed `mcp__codeg__get_session_info` (`toolsRemoved`); only `get_state` + `/codeg-tools`, no model call.

## What to look at

- After resume the active tools include `mcp__codeg__*` in both variants (even after an explicit `toolsRemoved`).
- On the first request Pi appends a `system` patch: `toolsAdded` = full new loadout incl. `mcp__codeg__*`, `toolsRemoved` = the old built-ins; the call succeeds.
- Pi appends a `thinking_level_change` on resume when the file has none; no `model_change` (model came from the last assistant message).

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False
- `removed-codeg`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
