# Cline 3.0.77 — What a provider of one's own needs

- Program: `@cline/cli-darwin-arm64@3.0.77` from `https://registry.npmjs.org` (npm integrity `sha512-aeT6EdUWR/sY1Fc4bF3CFLZ7cDoFxF2kF2MF1StpOJqay0RtVP2uUaTCU8ROKEBu86nscqzyKpvsU1kt3HE7vg==`), unpacked, `bin/cline --acp`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `CLINE_DIR=<home>/cline`, `CLINE_DATA_DIR=<home>/cline/data`, `CLINE_NO_AUTO_UPDATE`, `CLINE_TELEMETRY_DISABLED`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere, plus `CLINE_PROVIDER_SETTINGS_PATH`, `CLINE_PROVIDER`, `CLINE_MODEL`, `CLINE_API_KEY`.

## Steps

Eight starts, one per file: 1 anthropic without `client`, 2 anthropic without `protocol`, 3 anthropic with an address without `/v1`, 4 gemini without `client`, 5 gemini with an address without `/v1beta`, 6 responses without `client`, 7 no `CLINE_API_KEY`, 8 no `CLINE_MODEL`.

## What to look at

- `client` decides the format: without it anthropic (1) and gemini (4) are sent as Chat, with no error.
- 7: `session/new` is -32000 `Authentication required: Call authenticate before starting a session`, though the key is in the file.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Cline), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. The scripts are in `../../harness/`.
