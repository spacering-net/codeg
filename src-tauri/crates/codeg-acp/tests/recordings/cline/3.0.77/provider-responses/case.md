# Cline 3.0.77 — A provider of one's own, `protocol: openai-responses`, `client: openai`

- Program: `@cline/cli-darwin-arm64@3.0.77` from `https://registry.npmjs.org` (npm integrity `sha512-aeT6EdUWR/sY1Fc4bF3CFLZ7cDoFxF2kF2MF1StpOJqay0RtVP2uUaTCU8ROKEBu86nscqzyKpvsU1kt3HE7vg==`), unpacked, `bin/cline --acp`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `CLINE_DIR=<home>/cline`, `CLINE_DATA_DIR=<home>/cline/data`, `CLINE_NO_AUTO_UPDATE`, `CLINE_TELEMETRY_DISABLED`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere, plus `CLINE_PROVIDER_SETTINGS_PATH`, `CLINE_PROVIDER`, `CLINE_MODEL`, `CLINE_API_KEY`.

## Steps

`initialize`, `session/new`, `SAY hello`, `RUN echo hi`, `FAIL 401`; `wire.load.ndjson`: `session/load` in a new process, a turn.

## What to look at

- `POST <address>/responses`, `Authorization: Bearer <CLINE_API_KEY>`. The address needs its `/v1`.
- The stream's `response.created` must have `created_at`: Cline refuses the answer without it.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Cline), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: the provider files the case wrote and the session's own files, texts over 700 characters cut. The scripts are in `../../harness/`.
