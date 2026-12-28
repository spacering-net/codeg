# Kimi Code 2.11.0 — A model given by variables, `KIMI_MODEL_PROVIDER_TYPE=anthropic`

- Program: `@moonshot-ai/kimi-code@2.11.0` from `https://registry.npmjs.org` (npm integrity `sha512-iN2AVIKnSGhXGNMXM4KxAK65THA7dOoYxeX6lzoXOGdZlNLqXztQkEI+fys54z/PMjS2RDEq2YOv3jlHBi2Nqg==`), unpacked, `node dist/main.mjs acp` with Node 24.18.0. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `KIMI_CODE_HOME=<home>/kimi`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere, plus `KIMI_MODEL_NAME`, `KIMI_MODEL_API_KEY`, `KIMI_MODEL_BASE_URL`, `KIMI_MODEL_PROVIDER_TYPE`, `KIMI_MODEL_MAX_CONTEXT_SIZE`, `KIMI_MODEL_DISPLAY_NAME`.

## Steps

`initialize`, `session/new`, `SAY hello`, `RUN echo hi`, `FAIL 401`.

## What to look at

- No sign-in is asked for. The model menu has one entry, `__kimi_env_model__`, with the display name.
- A refused key is JSON-RPC error -32000 `Authentication required: fake 401`, the same code as a missing sign-in.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Kimi), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: the session's own files below `KIMI_CODE_HOME/sessions/`, texts over 700 characters cut and tool lists reduced to names. The scripts are in `../../harness/`.
