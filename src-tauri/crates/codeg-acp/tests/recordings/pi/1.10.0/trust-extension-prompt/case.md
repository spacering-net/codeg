# Pi 1.10.0 — Can a CLI `-e` extension ask the trust question over RPC?

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --no-session -e /NDLIVE/tools/ext/trust-ext.ts`
  - cwd: `/NDLIVE/ws/trust-proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `deny-session` → `wire.deny-session.ndjson`
  - argv: `pi --mode rpc --no-session -e /NDLIVE/tools/ext/trust-ext.ts`
  - cwd: `/NDLIVE/ws/trust-proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `saved-deny` → `wire.saved-deny.ndjson`
  - argv: `pi --mode rpc --no-session -e /NDLIVE/tools/ext/trust-ext.ts`
  - cwd: `/NDLIVE/ws/trust-proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `remember-trust` → `wire.remember-trust.ndjson`
  - argv: `pi --mode rpc --no-session -e /NDLIVE/tools/ext/trust-ext.ts`
  - cwd: `/NDLIVE/ws/trust-proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `-e trust-ext.ts` whose `project_trust` handler asks `ctx.ui.select` with the five native options when `ctx.hasUI`.

## What to look at

- No `extension_ui_request` is ever emitted: in RPC the trust context has `hasUI:false` (`dist/main.js:693`), so the handler returns `undecided` and the folder stays untrusted.

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False
- `deny-session`: rc 0, 0.021 s after stdin close, SIGKILL needed: False, process group left: False
- `saved-deny`: rc 0, 0.011 s after stdin close, SIGKILL needed: False, process group left: False
- `remember-trust`: rc 0, 0.025 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
