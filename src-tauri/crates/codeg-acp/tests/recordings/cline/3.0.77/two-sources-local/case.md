# Cline 3.0.77 — The same with `CLINE_SESSION_BACKEND_MODE=local`: each on its own provider

- Program: `@cline/cli-darwin-arm64@3.0.77` from `https://registry.npmjs.org` (npm integrity `sha512-aeT6EdUWR/sY1Fc4bF3CFLZ7cDoFxF2kF2MF1StpOJqay0RtVP2uUaTCU8ROKEBu86nscqzyKpvsU1kt3HE7vg==`), unpacked, `bin/cline --acp`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `CLINE_DIR=<home>/cline`, `CLINE_DATA_DIR=<home>/cline/data`, `CLINE_NO_AUTO_UPDATE`, `CLINE_TELEMETRY_DISABLED`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere, plus `CLINE_PROVIDER_SETTINGS_PATH`, `CLINE_PROVIDER`, `CLINE_MODEL`, `CLINE_API_KEY`, `CLINE_SESSION_BACKEND_MODE=local`.

## Steps

Old `globalState.json` and `secrets.json` in the data folder. `wire.own.ndjson`: a turn on the user's own settings, whose hub stays. `wire.one.ndjson`, `wire.two.ndjson`: a turn each on `codeg-7` and `codeg-8`; then the conversations of the other two loaded on `codeg-8`, a turn each. `wire.own-again.ndjson`: the user's conversation back on the user's settings.

## What to look at

- Every turn goes to the provider it was started for. Conversations go along in both directions.
- The provider files are at `<folder>/settings/providers.json`, so the old keys in the data folder are not brought into them.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Cline), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: the provider files the case wrote and the session's own files, texts over 700 characters cut. The scripts are in `../../harness/`.
