# Grok 1.0.116 — A model of one's own, `api_backend = "chat_completions"`

- Program: `@xai-official/grok-darwin-arm64@1.0.116` from `https://registry.npmjs.org` (npm integrity `sha512-isDYq1P4d5a2CV6TDopOmMgZgdidFuiaXBDl3FReqamtb+hvuYUK+y6JM0bjT0oscCOdtajUhh9fFXYSTXcUcA==`), `bin/grok.br` unpacked, `grok agent stdio`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), named in `config.toml` as `[model."fake-1"]` with `base_url`, `env_key = "CODEG_GROK_KEY"`, `api_backend`, `context_window`. The answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `GROK_HOME=<home>/grok`, `CODEG_GROK_KEY`, `XAI_API_KEY` (a placeholder, unless said otherwise), `GROK_DISABLE_AUTOUPDATER`, `GROK_TELEMETRY_ENABLED=false`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere.

## Steps

`initialize`, `session/new`, `SAY hello`, `RUN echo hi`, `FAIL 401`.

## What to look at

- `POST <base_url>/chat/completions`, `Authorization: Bearer <CODEG_GROK_KEY>`.
- A refused key is -32603 `Internal error` with `data.http_status: 401` and the address, model and program version in `data.message`.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Grok), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: `updates.jsonl` and `summary.json` of the sessions, texts over 700 characters cut. The machine's name and the agent id made of it are replaced. The scripts are in `../../harness/`.
