# Pi 1.10.0 — Codeg-style `-e` extension: MCP server registered with `exposure:"direct"` plus dialogs

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj-- --session-id 565fd84c-f897-4f94-8873-1e26ade7c81c -e /NDLIVE/tools/ext/codeg-ext.ts`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `CODEG_LIVE_MCP_SCRIPT`, `CODEG_LIVE_PYTHON`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `-e codeg-ext.ts` (imports runtime values from `@earendil-works/pi-coding-agent` and `typebox`; registers tool `codeg_ping`, MCP server `codeg` = a stdlib Python stand-in for codeg-mcp with tools `get_session_info`/`check_user_feedback`, commands `/codeg-tools` and `/codeg-ui`).
2. `get_state`, `get_commands`; `/codeg-tools` (reports `pi.getActiveTools()` via notify); `/codeg-ui` (select → `beta`, input → `typed-text`, editor → `edited-text`, confirm → `false`, setStatus, notify); a prompt that calls `mcp__codeg__get_session_info`.

## What to look at

- Active tools include `mcp__codeg__get_session_info` and `mcp__codeg__check_user_feedback`; the model calls one.
- Extension commands return `disposition:"handled"` after their dialogs finish.
- stderr: `Warning: No project session found with id '<uuid>'; creating a new session with that id.` is printed for every new `--session-id`.

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.036 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
