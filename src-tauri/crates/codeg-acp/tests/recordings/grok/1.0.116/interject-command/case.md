# Grok 1.0.116 — `_x.ai/interject`: a word into a running turn, and with none running

- Program: `@xai-official/grok-darwin-arm64@1.0.116` from `https://registry.npmjs.org` (npm integrity `sha512-isDYq1P4d5a2CV6TDopOmMgZgdidFuiaXBDl3FReqamtb+hvuYUK+y6JM0bjT0oscCOdtajUhh9fFXYSTXcUcA==`), `bin/grok.br` unpacked, `grok agent stdio`. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), named in `config.toml` as `[model."fake-1"]` with `base_url`, `env_key = "CODEG_GROK_KEY"`, `api_backend`, `context_window`. The answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `GROK_HOME=<home>/grok`, `CODEG_GROK_KEY`, `XAI_API_KEY` (a placeholder, unless said otherwise), `GROK_DISABLE_AUTOUPDATER`, `GROK_TELEMETRY_ENABLED=false`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere.

## Steps

`RUN sleep 3 && echo one`, after 1.5 s an interjection; `SLOW 6`, after 1 s an interjection; three seconds later an interjection with nothing running; one to an unknown session.

## What to look at

- Always answered `{result: {status: "queued"}}` inside the result, with `_x.ai/session/interjection {sessionId, text, interjectionId}` beside it, at once. Neither says that the model has read it.
- In a turn it is read with the next request to the model: after the command, or after the text that is being written, still inside the same `session/prompt`.
- With nothing running it starts a turn of its own: `_x.ai/queue/changed` with `runningPromptId: interject-fallback-<uuid>`, closed by `turn_completed` with that `prompt_id`; no `session/prompt` is answered and no `_x.ai/session/prompt_complete` comes.
- In `updates.jsonl` it is a `user_message_chunk` with `_meta.interjection: true`, wrapped in words of Grok's and `<user_query>`. With nothing running it is a plain message with a `promptIndex`.
- Unknown session: -32602, `data: session not found: ...`.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Grok), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: `updates.jsonl` and `summary.json` of the sessions, texts over 700 characters cut. The machine's name and the agent id made of it are replaced. The scripts are in `../../harness/`.
