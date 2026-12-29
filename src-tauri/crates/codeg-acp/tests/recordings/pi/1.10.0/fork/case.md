# Pi 1.10.0 — RPC `fork`/`get_tree` and a fresh-process `--fork <file> --session-id <uuid>`

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj-- --session-id 38d6cb4c-73e3-4717-8ad2-5f472d76c789`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `fresh-fork` → `wire.fresh-fork.ndjson`
  - argv: `pi --mode rpc --session-dir /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj-- --fork /NDLIVE/home-a/agent/sessions/--NDLIVE-ws-proj--/2026-12-21T11-35-02-206Z_38d6cb4c-73e3-4717-8ad2-5f472d76c789.jsonl --session-id e2b2b93b-9d33-4c0e-9294-b80482d136d0`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_CODING_AGENT_SESSION_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `main`: new session, prompts `alpha` and `beta`; `get_fork_messages`; `get_tree`; `fork{entryId}` on the `beta` user entry; `get_state`; `get_tree`; close stdin.
2. `fresh-fork`: `--session-dir <D> --fork <seed file> --session-id <uuid2>`; `get_state`; prompt `gamma`; `get_state`; close stdin.

## What to look at

- RPC `fork` returns `{text, cancelled:false}`, rebinds to a new file in `--session-dir` whose header id is a fresh UUIDv7 and has `parentSession`; it holds the branch before the forked user message.
- `--fork` + `--session-id` gives exactly `<uuid2>`, copies the whole active branch, keeps `parentSession`, and emits no stderr warning.
- Entry ids are copied unchanged into forks, so the same entry id exists in several files.

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.020 s after stdin close, SIGKILL needed: False, process group left: False
- `fresh-fork`: rc 0, 0.019 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
