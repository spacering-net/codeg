# Cline 3.0.77 — Two providers on one data folder at the same time: the second one is silent

- Program: `@cline/cli-darwin-arm64@3.0.77` from `https://registry.npmjs.org` (npm integrity `sha512-aeT6EdUWR/sY1Fc4bF3CFLZ7cDoFxF2kF2MF1StpOJqay0RtVP2uUaTCU8ROKEBu86nscqzyKpvsU1kt3HE7vg==`), unpacked, `bin/cline --acp`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `CLINE_DIR=<home>/cline`, `CLINE_DATA_DIR=<home>/cline/data`, `CLINE_NO_AUTO_UPDATE`, `CLINE_TELEMETRY_DISABLED`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere, plus `CLINE_PROVIDER_SETTINGS_PATH`, `CLINE_PROVIDER`, `CLINE_MODEL`, `CLINE_API_KEY`.

## Steps

`wire.ndjson`: a turn on `codeg-7`. `wire.other.ndjson`: a second process on `codeg-8` with its own provider file; a turn; the first conversation loaded, a turn. `wire.back.ndjson`: the first provider again.

## What to look at

- Cline runs the turns in a process shared by all of that data folder (its hub), which knows only the provider file of whoever started it.
- Every turn on the second provider ends with `end_turn`, without a word and without a request to the model.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Cline), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. The scripts are in `../../harness/`.
