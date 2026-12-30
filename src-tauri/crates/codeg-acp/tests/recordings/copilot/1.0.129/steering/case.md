# GitHub Copilot CLI 1.0.129 — `_session/steering`: a word into a running turn, and with none running

- Program: `@github/copilot-darwin-arm64@1.0.129` from `https://registry.npmjs.org` (npm integrity `sha512-fH9f3y6NFDHJboy/Gy0BmlrV19vC2Aq83HwHBmDhbHUDKgZURWu2NBu4t7SXpJgYyX/TJK/2swJOo3MdmN8SSg==`), `copilot --acp`. No account: a provider of one's own and offline mode.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `COPILOT_HOME=<home>/copilot`, `COPILOT_CACHE_HOME`, `COPILOT_OFFLINE=true`, `COPILOT_AUTO_UPDATE=false`, `COPILOT_TELEMETRY_DISABLED`, `COPILOT_DISABLE_LOGIN_SHELL_ENV`, `COPILOT_PROVIDER_BASE_URL`, `COPILOT_PROVIDER_TYPE`, `COPILOT_PROVIDER_WIRE_API`, `COPILOT_PROVIDER_API_KEY`, `COPILOT_MODEL`, `COPILOT_PROVIDER_MAX_PROMPT_TOKENS`, `COPILOT_PROVIDER_MAX_OUTPUT_TOKENS`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere.

## Steps

`RUN sleep 3 && echo one`, after 1.5 s a steer; `SLOW 8`, after 1.5 s two steers; a steer with nothing running, one to an unknown session, one without `idleBehavior`; a prompt with a steer right behind it. `wire.load.ndjson`: `session/load`.

## What to look at

- `initialize` says `_meta.steering.supported: true`. Answer `{outcome: "injected"}`; with nothing running `{outcome: "promptRequired", reason: "noRunningTurn"}`, always, whatever `idleBehavior` says.
- **During a command the model reads it at once**: the command goes on in the background, its tool call is `completed`, and when it ends the model is woken inside the same prompt.
- During a text it is read after the text, in the same prompt. Two steers go together, in order.
- `session/load` replays a steer as a user message where it was read.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Copilot), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: `events.jsonl` and `workspace.yaml` of the session, texts over 700 characters cut. The scripts are in `../../harness/`.
