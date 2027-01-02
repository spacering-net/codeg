# Grok 1.0.116 — Which keys a start needs, and one conversation on two providers

- Program: `@xai-official/grok-darwin-arm64@1.0.116` from `https://registry.npmjs.org` (npm integrity `sha512-isDYq1P4d5a2CV6TDopOmMgZgdidFuiaXBDl3FReqamtb+hvuYUK+y6JM0bjT0oscCOdtajUhh9fFXYSTXcUcA==`), `bin/grok.br` unpacked, `grok agent stdio`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), named in `config.toml` as `[model."fake-1"]` with `base_url`, `env_key = "CODEG_GROK_KEY"`, `api_backend`, `context_window`. The answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `GROK_HOME=<home>/grok`, `CODEG_GROK_KEY`, `XAI_API_KEY` (a placeholder, unless said otherwise), `GROK_DISABLE_AUTOUPDATER`, `GROK_TELEMETRY_ENABLED=false`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere.

## Steps

`messages` unless said otherwise. `wire.1.ndjson`: no `XAI_API_KEY`. 2: neither key. 3: only the placeholder. 4: no `XAI_API_KEY`, `GROK_CONFIG={"models": {default, session_summary, web_search: "fake-1", allowed_models: ["fake-*"]}}`. 5: the same with `responses` and another key, then the conversation of 1 loaded and a turn.

## What to look at

- 1: the model's own key opens the session; no placeholder is needed. The title of the conversation is asked of `grok-4.6` at the provider's address.
- 2: `session/new` is -32000 `Authentication required`, `data: no auth method id provided`.
- 3: opens as well, and the requests have no key at all.
- 4: the menu has `fake-1` and `fake-2` only, the title is asked of `fake-1`.
- With `XAI_API_KEY` set, a placeholder or empty, the title request goes to `api.x.ai` instead (seen with a local proxy that noted the host and refused).

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Grok), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: `updates.jsonl` and `summary.json` of the sessions, texts over 700 characters cut. The machine's name and the agent id made of it are replaced. The scripts are in `../../harness/`.
