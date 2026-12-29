# Grok 1.0.116 — `_x.ai/rewind/points` and `_x.ai/rewind/execute`

- Program: `@xai-official/grok-darwin-arm64@1.0.116` from `https://registry.npmjs.org` (npm integrity `sha512-isDYq1P4d5a2CV6TDopOmMgZgdidFuiaXBDl3FReqamtb+hvuYUK+y6JM0bjT0oscCOdtajUhh9fFXYSTXcUcA==`), `bin/grok.br` unpacked, `grok agent stdio`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), named in `config.toml` as `[model."fake-1"]` with `base_url`, `env_key = "CODEG_GROK_KEY"`, `api_backend`, `context_window`. The answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `GROK_HOME=<home>/grok`, `CODEG_GROK_KEY`, `XAI_API_KEY` (a placeholder, unless said otherwise), `GROK_DISABLE_AUTOUPDATER`, `GROK_TELEMETRY_ENABLED=false`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere.

## Steps

Four turns, two of them shell commands that write files; the points; a mode that doesn't exist; a target out of range; to 3 `conversation_only` without and to 1 `all` without and with `force`; a turn; one during a running turn. `wire.load.ndjson`: `session/load` in a new process.

## What to look at

- `force: false` changes nothing and answers `success: false, error: null`: it is the preview. `force: true` does it.
- `targetPromptIndex` counts from 0 and names the first message that goes. `prompt_text` is that message, for the input box.
- Files written by shell commands stay as they are; they aren't in the points.
- During a turn it is done as well and the running `session/prompt` fails with -32603.
- A target that isn't there: `success: false` and a text in `error`, not a JSON-RPC error.
- `updates.jsonl` keeps the removed messages and adds `_x.ai/session/update {sessionUpdate: "rewind_marker", target_prompt_index}`; `session/load` leaves them out.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Grok), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: `updates.jsonl` and `summary.json` of the sessions, texts over 700 characters cut. The machine's name and the agent id made of it are replaced. The scripts are in `../../harness/`.
