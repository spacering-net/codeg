# Pi 1.10.0 — No trust flag in an undecided folder with `.pi/settings.json` + `.pi/extensions/`

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --no-session`
  - cwd: `/NDLIVE/ws/trust-proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `approve` → `wire.approve.ndjson`
  - argv: `pi --mode rpc --no-session --approve`
  - cwd: `/NDLIVE/ws/trust-proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `no-approve` → `wire.no-approve.ndjson`
  - argv: `pi --mode rpc --no-session --no-approve`
  - cwd: `/NDLIVE/ws/trust-proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `saved-trust` → `wire.saved-trust.ndjson`
  - argv: `pi --mode rpc --no-session`
  - cwd: `/NDLIVE/ws/trust-proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `saved-deny` → `wire.saved-deny.ndjson`
  - argv: `pi --mode rpc --no-session`
  - cwd: `/NDLIVE/ws/trust-proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `saved-deny-approve` → `wire.saved-deny-approve.ndjson`
  - argv: `pi --mode rpc --no-session --approve`
  - cwd: `/NDLIVE/ws/trust-proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. Folder with `.pi/settings.json` (`steeringMode`/`followUpMode` = `all`) and a project extension registering `/proj-cmd`. Six processes (`--no-session`, no model calls): no flag (`main`), `--approve`, `--no-approve`, saved `true` in trust.json + no flag, saved `false` + no flag, saved `false` + `--approve`.

## What to look at

- No flag + undecided: first response in ~0.2 s, no hang, no stderr, project settings and extension **not** loaded.
- Saved decisions are honoured without a flag; `--approve` overrides a saved `false`.
- RPC never writes trust.json.

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False
- `approve`: rc 0, 0.008 s after stdin close, SIGKILL needed: False, process group left: False
- `no-approve`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False
- `saved-trust`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False
- `saved-deny`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False
- `saved-deny-approve`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
