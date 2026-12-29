# GitHub Copilot CLI 1.0.129 — A sub-agent in the background

- Program: `@github/copilot-darwin-arm64@1.0.129` from `https://registry.npmjs.org` (npm integrity `sha512-fH9f3y6NFDHJboy/Gy0BmlrV19vC2Aq83HwHBmDhbHUDKgZURWu2NBu4t7SXpJgYyX/TJK/2swJOo3MdmN8SSg==`), `copilot --acp`. No account: a provider of one's own and offline mode.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `COPILOT_HOME=<home>/copilot`, `COPILOT_CACHE_HOME`, `COPILOT_OFFLINE=true`, `COPILOT_AUTO_UPDATE=false`, `COPILOT_TELEMETRY_DISABLED`, `COPILOT_DISABLE_LOGIN_SHELL_ENV`, `COPILOT_PROVIDER_BASE_URL`, `COPILOT_PROVIDER_TYPE`, `COPILOT_PROVIDER_WIRE_API`, `COPILOT_PROVIDER_API_KEY`, `COPILOT_MODEL`, `COPILOT_PROVIDER_MAX_PROMPT_TOKENS`, `COPILOT_PROVIDER_MAX_OUTPUT_TOKENS`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere. The client asks for the events `assistant.turn_start`, `assistant.idle`, `session.idle` in `clientCapabilities._meta["github.com/copilot"].events` and says `interactive: true`.

## Steps

The model starts a sub-agent with the tool `task` (`mode: background`), which runs a command of 6 s.

## What to look at

- The prompt stays open until the sub-agent has ended and the model has read it.
- What the sub-agent says and does comes in the same session, with `update._meta["github.com/copilot"].agentId`; events have `params.agentId`.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Copilot), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: `events.jsonl` and `workspace.yaml` of the session, texts over 700 characters cut. The scripts are in `../../harness/`.
