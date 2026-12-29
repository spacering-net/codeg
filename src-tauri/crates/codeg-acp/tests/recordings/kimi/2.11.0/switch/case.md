# Kimi Code 2.11.0 — One conversation on two providers, without any, and beside a model of the user's own

- Program: `@moonshot-ai/kimi-code@2.11.0` from `https://registry.npmjs.org` (npm integrity `sha512-iN2AVIKnSGhXGNMXM4KxAK65THA7dOoYxeX6lzoXOGdZlNLqXztQkEI+fys54z/PMjS2RDEq2YOv3jlHBi2Nqg==`), unpacked, `node dist/main.mjs acp` with Node 24.18.0. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `KIMI_CODE_HOME=<home>/kimi`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere, plus `KIMI_MODEL_NAME`, `KIMI_MODEL_API_KEY`, `KIMI_MODEL_BASE_URL`, `KIMI_MODEL_PROVIDER_TYPE`, `KIMI_MODEL_MAX_CONTEXT_SIZE`, `KIMI_MODEL_DISPLAY_NAME`.

## Steps

`wire.ndjson`: a turn. `wire.other-provider.ndjson`: other variables, `session/load`, a turn. `wire.no-provider.ndjson`: no variables. `wire.no-key.ndjson`: the key missing. `wire.beside-own.ndjson`: `config.toml` with a model `mine`; a new session, the model set to `mine`, a turn. `wire.own-model-saved.ndjson`: that session loaded with the variables set. `wire.own-model-gone.ndjson`: the same, with `mine` gone from `config.toml`, then the model set.

## What to look at

- A conversation begun on one provider goes on on another one: the alias is the same.
- Without variables and sign-in `session/new` and `session/load` are -32000 `Authentication required`.
- A session that was set to `mine` stays there, whatever the variables say: the turn goes to the user's own key. With `mine` gone, the prompt fails with -32603 `Model "mine" is not configured in config.toml.` until the model is set.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Kimi), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: the session's own files below `KIMI_CODE_HOME/sessions/`, texts over 700 characters cut and tool lists reduced to names. The scripts are in `../../harness/`.
