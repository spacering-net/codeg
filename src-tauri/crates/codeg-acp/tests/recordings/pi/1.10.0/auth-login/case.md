# Pi 1.10.0 — `pi auth login` in a PTY (aborted before entering anything)

- CLI: Pi 1.10.0 (`@earendil-works/pi-coding-agent`, npm)
- Model: `gs/gpt-5.6-sol`, thinking `off` (unless a step says otherwise)

## Environment

Every process was launched with a clean environment (no inherited variables). `PI_CODING_AGENT_DIR` points at a disposable agent dir holding a copy of a static `api_key` auth entry, the provider's `models.json` and a minimal `settings.json` (`defaultProvider`, `defaultModel` = `gpt-5.6-sol`, `defaultThinkingLevel` = `off`). Proxy variables were passed through. The gateway is an `openai-responses` provider named `gs`; its URL is scrubbed to `https://gateway.invalid`.

## Steps

1. PTY `pi auth login --help` (wire.ndjson).
2. PTY `pi auth login anthropic --no-browser`; wait 8 s; send Ctrl-C (wire.anthropic-no-browser.ndjson).
3. PTY `pi auth login` with no provider (wire.no-provider.ndjson).
4. 1.10.0 only: PTY `pi auth login anthropic` without `--no-browser` (this opens the system browser once; wire.anthropic-browser-flag-absent.ndjson).
5. Not recorded as wire: the same command with piped stdio prints `"pi auth login <provider> [--api-key] [--no-browser]" requires an interactive terminal` and exits 1; `pi auth check --provider gs --json --no-refresh` prints `{"status":"ready","provider":"gs","authType":"api_key"}` and exits 0.

## What to look at

- In PTY wires `a2c` lines are raw terminal text (ANSI kept) and `c2a` are keystrokes.
- `--no-browser` for Anthropic picks "Copy code login (headless)" and prompts `Paste the code Anthropic shows after you sign in: (code#state):`; Ctrl-C prints `Login cancelled.` and exits 1.
- OAuth `state`/`code_challenge` values are redacted.
- An aborted login leaves `auth.json` = `{}` and `models-store.json` = `{}` in the agent dir.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Pi, stdin), `a2c` (Pi stdout) or `stderr`; `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; the time it happened is listed under Exits. The driver, the test extensions and the MCP stand-in are in `../../harness/` (`.txt` suffix so repo tooling ignores them).
`transcript/`: the session files Pi wrote (copied after the case), byte-exact apart from scrubbing.
