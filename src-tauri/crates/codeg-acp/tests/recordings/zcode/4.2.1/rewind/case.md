# ZCode 4.2.1 — Files of one turn put back; the last message edited in place; an earlier one refused

- Program: ZCode desktop 4.2.1 for macOS arm64, `ZCode-4.2.1-mac-arm64.zip` from `https://cdn-zcode.z.ai/zcode/electron/releases/4.2.1/macos-arm64/` (sha256 `ffbf75ccf2225ddf44aca46ece00b4d4de8bc4d3b6ae9fcd2f003bc165af2108`; the sha512 is the one in the vendor's `latest.yml`). Its runtime calls itself 0.18.4 (`Contents/Resources/glm/zcode.cjs`).
- Run as `node zcode.cjs app-server --stdio` with Node 24.18.0: one JSON object per line, `{id, method, params}` without a `jsonrpc` field (the program refuses frames that carry one).
- Model: a scripted stand-in on the local machine (`scripts/agent-e2e/fake_llm.py` with two more orders, `TOOL <name> <json>` and `THINK`), so the answers mean nothing; the user's text is the order. No account.

## Environment

Clean environment: `HOME`, `ZCODE_STORAGE_DIR=<home>/.zcode`, `ZCODE_DATA_BASE_DIR=<home>`, `ZCODE_BUILTIN_PROVIDER_CONFIG_FILE=<app>/config/provider/zcode-builtin.json`, `ZCODE_PERSONAL_PROVIDER_CONFIG_FILE=<home>/provider.json` (one provider `custom:codeg`, api `anthropic-messages`), `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere. Home, project and TMPDIR are `/NDLIVE/home-<case>`, `/NDLIVE/ws/<case>`, `/NDLIVE/tmp`.

## Steps

Three `Write` turns, one `Read`, one shell command that writes. 1. `applyFileRewind` at the fourth `turnHeader`. 2. `editUserQuery` at the last user row. 3. `editUserQuery` at the second. 4. `/rewind ...` as ordinary text.

## What to look at

- `turnHeader.fileChanges` and `actions.canRewindFiles` exist for changes by `Write`/`Edit`, not for what a shell command wrote.
- `editUserQuery` drops the row and what follows (`row.removed`) and runs the new text; only the last user message has `actions.canEdit`, others are `rejected`, `guard.actionUnavailable`.
- V4 `sendText` gives `/rewind ...` to the model as text: no command.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to ZCode) or `a2c`; `ts_ms` counts from the start of the case and is shared by its files. Left out, so that `seq` has gaps: stderr (none of it is protocol) and the notifications `startup/storageState`, `computer-use/operation-event`, `process/mcpTelemetry`, `v4/telemetry/event`, `v4/telemetry/model-request-metrics`, `v4/telemetry/turn-admission`. `transcript/zcode-db.json`: the session's rows in `<ZCODE_STORAGE_DIR>/cli/db/db.sqlite` after the last program ended; long texts the program writes for its model alone are cut. The scripts are in `../../harness/`.
