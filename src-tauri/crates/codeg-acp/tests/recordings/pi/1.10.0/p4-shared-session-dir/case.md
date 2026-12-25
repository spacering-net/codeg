# Pi 1.10.0 — R8 P4: B keeps its own agent dir but shares A's session dir

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj-- --session-id 35ab9ec5-d428-4858-9766-dba50259c349`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `b-resume-a` → `wire.b-resume-a.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj-- --session /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj--/2026-12-21T11-34-40-841Z_b99595c4-def2-447b-916a-9b5c81ffba13.jsonl`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `a-resume-b` → `wire.a-resume-b.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj-- --session /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj--/2026-12-21T11-41-15-239Z_35ab9ec5-d428-4858-9766-dba50259c349.jsonl`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `main`: B with `PI_CODING_AGENT_SESSION_DIR=<D_A>` and `--session-dir <D_A>` starts a new session; one prompt.
2. `b-resume-a`: B resumes a session A created, from `<D_A>`; one prompt.
3. `a-resume-b`: A resumes B's new session; `get_entries`; no prompt.

## What to look at

- B's new file lands in `<D_A>`; B's agent dir gets no new session file; A reads B's session and vice versa.
- Auth, settings and trust stay in each instance's own agent dir.

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.008 s after stdin close, SIGKILL needed: False, process group left: False
- `b-resume-a`: rc 0, 0.019 s after stdin close, SIGKILL needed: False, process group left: False
- `a-resume-b`: rc 0, 0.018 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
