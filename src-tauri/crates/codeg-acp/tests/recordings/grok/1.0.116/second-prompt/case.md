# Grok 1.0.116 — A second `session/prompt` during a turn

- Program: `@xai-official/grok-darwin-arm64@1.0.116` from `https://registry.npmjs.org` (npm integrity `sha512-isDYq1P4d5a2CV6TDopOmMgZgdidFuiaXBDl3FReqamtb+hvuYUK+y6JM0bjT0oscCOdtajUhh9fFXYSTXcUcA==`), `bin/grok.br` unpacked, `grok agent stdio`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), named in `config.toml` as `[model."fake-1"]` with `base_url`, `env_key = "CODEG_GROK_KEY"`, `api_backend`, `context_window`. The answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `GROK_HOME=<home>/grok`, `CODEG_GROK_KEY`, `XAI_API_KEY` (a placeholder, unless said otherwise), `GROK_DISABLE_AUTOUPDATER`, `GROK_TELEMETRY_ENABLED=false`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere.

## Steps

`RUN sleep 3 && echo one`, after 1.2 s a second prompt `SAY second`.

## What to look at

- It waits: it is run as the next turn and answered at its own end. It doesn't join the running one.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Grok), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: `updates.jsonl` and `summary.json` of the sessions, texts over 700 characters cut. The machine's name and the agent id made of it are replaced. The scripts are in `../../harness/`.
