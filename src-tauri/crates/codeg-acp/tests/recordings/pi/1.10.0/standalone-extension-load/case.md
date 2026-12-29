# Pi 1.10.0 — Standalone (Bun-compiled) binary loads a `-e` TypeScript extension

- CLI: Pi 1.10.0 standalone release binary `pi-darwin-arm64`
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --no-session -e /NDLIVE/tools/ext/codeg-ext.ts`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `CODEG_LIVE_MCP_SCRIPT`, `CODEG_LIVE_PYTHON`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_OFFLINE`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. Release asset `pi-darwin-arm64.tar.gz` (SHA-256 checked against the release `SHA256SUMS`); `--mode rpc --no-session -e codeg-ext.ts` with `PI_OFFLINE=1`; `get_state`, `get_commands`, `/codeg-tools`, `/codeg-ui`; no model call.

## What to look at

- `session_start` notify reports `runtimeImports=true` (host modules resolved through the binary's virtual modules).
- MCP tools from `registerMcpServer` are active in the standalone build too.

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.008 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
