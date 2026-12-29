# Kimi Code 2.12.0-canary.20261228020153-fb475a2 — `/undo n` over ACP

- Program: `@moonshot-ai/kimi-code@2.12.0-canary.20261228020153-fb475a2` from `https://registry.npmjs.org` (tag `canary` of 2026-12-28; not a release), unpacked, `node dist/main.mjs acp` with Node 24.18.0. No account.
- Model: a scripted stand-in on the local machine (`../../../zcode/harness/fake2.py.txt`), so the answers mean nothing; the user's text is the order.

## Environment

Clean environment: `HOME`, `KIMI_CODE_HOME=<home>/kimi`, `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere, plus `KIMI_MODEL_NAME`, `KIMI_MODEL_API_KEY`, `KIMI_MODEL_BASE_URL`, `KIMI_MODEL_PROVIDER_TYPE`, `KIMI_MODEL_MAX_CONTEXT_SIZE`, `KIMI_MODEL_DISPLAY_NAME`.

## Steps

Four turns, `/undo 1`, `/undo 2`, `/undo 9`, `/undo x`, `/undo`, a turn. `wire.load.ndjson`: `session/load` in a new process, a turn, `/undo 1` while a turn runs.

## What to look at

- 2.11.0 and 2.11.1 answer `Unknown ACP command: /undo`; this build is the first seen that has it. It is in `available_commands_update` when it exists.
- Every answer is a message and `end_turn`, a failure as well (`/undo failed: ...`).
- Files stay as they are. The model and `session/load` no longer have the removed messages.
- `wire.jsonl` keeps them and adds `agent.switched {reason: "undo", base, turns}`, `context.undo {count}`, `context.undone {turns, fromTurnId}`.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to Kimi), `a2c` or `stderr`; `ts_ms` counts from the start of the case and is shared by its files. `transcript/`: the session's own files below `KIMI_CODE_HOME/sessions/`, texts over 700 characters cut and tool lists reduced to names. The scripts are in `../../harness/`.
