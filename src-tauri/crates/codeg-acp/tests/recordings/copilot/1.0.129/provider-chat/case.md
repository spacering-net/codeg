# GitHub Copilot CLI 1.0.129 — A provider of one's own, `COPILOT_PROVIDER_TYPE=openai, COPILOT_PROVIDER_WIRE_API=completions`

- Program: `@github/copilot-darwin-arm64@1.0.129` from `https://registry.npmjs.org` (npm integrity `sha512-fH9f3y6NFDHJboy/Gy0BmlrV19vC2Aq83HwHBmDhbHUDKgZURWu2NBu4t7SXpJgYyX/TJK/2swJOo3MdmN8SSg==`), `copilot --acp`. No account: a provider of one's own and offline mode.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `COPILOT_HOME=<home>/copilot`, `COPILOT_CACHE_HOME`, `COPILOT_OFFLINE=true`, `COPILOT_AUTO_UPDATE=false`, `COPILOT_TELEMETRY_DISABLED`, `COPILOT_DISABLE_LOGIN_SHELL_ENV`, `COPILOT_PROVIDER_BASE_URL`, `COPILOT_PROVIDER_TYPE`, `COPILOT_PROVIDER_WIRE_API`, `COPILOT_PROVIDER_API_KEY`, `COPILOT_MODEL`, `COPILOT_PROVIDER_MAX_PROMPT_TOKENS`, `COPILOT_PROVIDER_MAX_OUTPUT_TOKENS`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere.

## Steps

`initialize`, `session/new`, `SAY hello`, `RUN echo hi`, `FAIL 401`; `wire.load.ndjson`: `session/load` in a new process, a turn.

## What to look at

- `POST <address>/chat/completions`, `Authorization: Bearer`; the address needs its `/v1`.
- **A refused key ends the prompt with `end_turn`** and a message `Error: Authentication failed with provider at <address> (HTTP 401). ...`: the wire has no error.
- `usage` of the prompt's answer counts from the start of the process, not for this prompt alone; `usage_update {used, size}` is the context.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Copilot), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: `events.jsonl` and `workspace.yaml` of the session, texts over 700 characters cut. The scripts are in `../../harness/`.
