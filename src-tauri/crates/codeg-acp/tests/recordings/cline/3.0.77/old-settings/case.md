# Cline 3.0.77 — Old keys end up in a private provider file

- Program: `@cline/cli-darwin-arm64@3.0.77` from `https://registry.npmjs.org` (npm integrity `sha512-aeT6EdUWR/sY1Fc4bF3CFLZ7cDoFxF2kF2MF1StpOJqay0RtVP2uUaTCU8ROKEBu86nscqzyKpvsU1kt3HE7vg==`), unpacked, `bin/cline --acp`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `CLINE_DIR=<home>/cline`, `CLINE_DATA_DIR=<home>/cline/data`, `CLINE_NO_AUTO_UPDATE`, `CLINE_TELEMETRY_DISABLED`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere, plus `CLINE_PROVIDER_SETTINGS_PATH`, `CLINE_PROVIDER`, `CLINE_MODEL`, `CLINE_API_KEY`.

## Steps

`globalState.json` and `secrets.json` of an older Cline in the data folder, the provider file at `<folder>/providers.json`; a turn.

## What to look at

- Cline copies the keys of `secrets.json` into the file that `CLINE_PROVIDER_SETTINGS_PATH` names (`transcript/source/providers.json`: `tokenSource: migration`). It doesn't when that file is at `<folder>/settings/providers.json`: it then looks for old settings in `<folder>`.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Cline), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: the provider files the case wrote and the session's own files, texts over 700 characters cut. The scripts are in `../../harness/`.
