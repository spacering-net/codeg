# Pi 1.10.0 — R8 P1: resume by path under a different `PI_CODING_AGENT_DIR`

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-b/agent/sessions/--NDLIVE-ws-proj-- --session /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj--/2026-12-21T11-35-22-467Z_6f4e0ae6-c52d-495e-9f28-39be4f3b4ec8.jsonl`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `transplant` → `wire.transplant.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-b/agent/sessions/--NDLIVE-ws-proj-- --session /NDLIVE/home-b/agent/sessions/--NDLIVE-ws-proj--/2026-12-21T11-35-22-467Z_6f4e0ae6-c52d-495e-9f28-39be4f3b4ec8.jsonl`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `main`: instance B (own agent dir, own `--session-dir <D_B>`) opens A's file with `--session <A path>`; one prompt.
2. `transplant`: A's file copied into `<D_B>`; B resumes the copy with `--session <copy>`; one prompt.

## What to look at

- (i) `get_state.sessionFile` stays A's path and B **appends to A's file** (8 → 10 lines); `<D_B>` is not created.
- (ii) the copy resumes with the same header id; A's file is untouched. `transcript/A` and `transcript/B` hold the two files.

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.008 s after stdin close, SIGKILL needed: False, process group left: False
- `transplant`: rc 0, 0.073 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
