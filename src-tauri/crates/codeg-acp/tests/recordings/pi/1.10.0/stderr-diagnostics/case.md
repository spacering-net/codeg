# Pi 1.10.0 — stderr `Warning:`/`Error:` lines (no model calls)

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Processes

- `main` → `wire.ndjson`
  - argv: `pi --mode rpc --no-session`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `broken-models-json` → `wire.broken-models-json.ndjson`
  - argv: `pi --mode rpc --no-session`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `missing-extension` → `wire.missing-extension.ndjson`
  - argv: `pi --mode rpc --no-session -e /NDLIVE/tools/ext/does-not-exist.ts`
  - cwd: `/NDLIVE/ws/proj`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `PI_CODING_AGENT_DIR`, `PI_SKIP_VERSION_CHECK`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `main`: `enabledModels: ["no-such-model-*"]`.
2. `broken-models-json`: an extra provider entry that fails the models.json schema.
3. `missing-extension`: `-e` pointing at a file that does not exist.

## What to look at

- Unmatched `enabledModels` → one `Warning:` line; Pi runs normally.
- Invalid models.json → multi-line warning (indented continuation lines, a blank line, `File: …`) and **all** custom providers dropped: `get_state.model` = `unknown/unknown`, no available models.
- Missing `-e` extension → `Error: Failed to load extension …` + `Hint: …` and **exit 1 before any stdout record**.

## Exits (stdin closed, no signal)

- `main`: rc 0, 0.009 s after stdin close, SIGKILL needed: False, process group left: False
- `broken-models-json`: rc 0, 0.018 s after stdin close, SIGKILL needed: False, process group left: False
- `missing-extension`: rc 1, 0.000 s after stdin close, SIGKILL needed: False, process group left: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
