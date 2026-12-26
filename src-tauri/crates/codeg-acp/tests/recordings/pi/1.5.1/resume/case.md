# Pi 1.5.1 — Resume an existing conversation by absolute path

- CLI: Pi 1.5.1 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `seed` → `wire.seed.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-151/agent/sessions/--NDLIVE-ws-proj-- --session-id 453fbae6-66e6-483b-a5e2-7510a4bc6e06`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-151/agent/sessions/--NDLIVE-ws-proj-- --session /NDLIVE/home-151/agent/sessions/--NDLIVE-ws-proj--/2026-12-21T11-41-30-642Z_453fbae6-66e6-483b-a5e2-7510a4bc6e06.jsonl`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `seed` process: new session with `--session-dir <D> --session-id <uuid>`; `get_state` (file not yet on disk); one prompt; `get_state`; close stdin.
2. `main` process: `--session-dir <D> --session <abs file>`; `get_state`; one prompt; `get_state`; close stdin.

## What to look at

- `get_state.sessionFile`/`sessionId`/`model` in `main` equal the seed's (no new file; the same file grows from 6 to 8 lines).
- The resumed process appends no new `system` message when the prompt and tools are unchanged.
- Every `prompt` carries `streamingBehavior` (§16.4); it is ignored while idle.

## Exits (stdin closed, no signal)

- `seed`: rc 0, 0.072 s after stdin close, SIGKILL needed: False, process group left: False
- `main`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
