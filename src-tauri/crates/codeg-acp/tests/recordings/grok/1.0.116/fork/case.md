# Grok 1.0.116 — `_x.ai/session/fork`

- Program: `@xai-official/grok-darwin-arm64@1.0.116` from `https://registry.npmjs.org` (npm integrity `sha512-isDYq1P4d5a2CV6TDopOmMgZgdidFuiaXBDl3FReqamtb+hvuYUK+y6JM0bjT0oscCOdtajUhh9fFXYSTXcUcA==`), `bin/grok.br` unpacked, `grok agent stdio`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), named in `config.toml` as `[model."fake-1"]` with `base_url`, `env_key = "CODEG_GROK_KEY"`, `api_backend`, `context_window`. The answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `GROK_HOME=<home>/grok`, `CODEG_GROK_KEY`, `XAI_API_KEY` (a placeholder, unless said otherwise), `GROK_DISABLE_AUTOUPDATER`, `GROK_TELEMETRY_ENABLED=false`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere.

## Steps

Three turns; forks with `targetPromptIndex` 2, 1, 0, 9 and without; each loaded with `session/load` in the same process and given a turn; the old conversation once more; a fork while a turn runs.

## What to look at

- `targetPromptIndex` counts from 0 and names the last turn that is kept; one that is too high, or none, keeps everything.
- Answer: `{newSessionId, chatMessagesCopied, updatesCopied, planStateCopied, newCwd, parentSessionId}`. It has to be loaded before a prompt.
- The model reads a reminder of Grok's in the fork, that the conversation is a copy. `summary.json` has `parent_session_id`, `session_kind: "fork"`.
- The old conversation isn't changed. While a turn runs the fork has the messages up to then.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Grok), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: `updates.jsonl` and `summary.json` of the sessions, texts over 700 characters cut. The machine's name and the agent id made of it are replaced. The scripts are in `../../harness/`.
