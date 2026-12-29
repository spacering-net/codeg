# ZCode 4.2.1 — The same session in a new program: by subscribing alone, and by `session/resume` with the MCP server

- Program: ZCode desktop 4.2.1 for macOS arm64, `ZCode-4.2.1-mac-arm64.zip` from `https://cdn-zcode.z.ai/zcode/electron/releases/4.2.1/macos-arm64/` (sha256 `ffbf75ccf2225ddf44aca46ece00b4d4de8bc4d3b6ae9fcd2f003bc165af2108`; the sha512 is the one in the vendor's `latest.yml`). Its runtime calls itself 0.18.4 (`Contents/Resources/glm/zcode.cjs`).
- Run as `node zcode.cjs app-server --stdio` with Node 24.18.0: one JSON object per line, `{id, method, params}` without a `jsonrpc` field (the program refuses frames that carry one).
- Model: a scripted stand-in on the local machine (`scripts/agent-e2e/fake_llm.py` with two more orders, `TOOL <name> <json>` and `THINK`), so the answers mean nothing; the user's text is the order. No account.

## Environment

Clean environment: `HOME`, `ZCODE_STORAGE_DIR=<home>/.zcode`, `ZCODE_DATA_BASE_DIR=<home>`, `ZCODE_BUILTIN_PROVIDER_CONFIG_FILE=<app>/config/provider/zcode-builtin.json`, `ZCODE_PERSONAL_PROVIDER_CONFIG_FILE=<home>/provider.json` (one provider `custom:codeg`, api `anthropic-messages`), `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere. Home, project and TMPDIR are `/NDLIVE/home-<case>`, `/NDLIVE/ws/<case>`, `/NDLIVE/tmp`.

## Steps

`wire.ndjson`: a session with the MCP server, two turns. `wire.subscribe.ndjson`: a new program, `v4/conversation/subscribe` alone, a turn that calls the MCP tool. `wire.resume.ndjson`: a new program, `session/resume{sessionId, workspace, mcpServers}`, then the subscription, the same tool.

## What to look at

- Subscribing alone restores the conversation (about 0.2 s) but not the MCP server: `tool_not_found`. After `session/resume` with `mcpServers` it is there.
- Rows keep their `rowId` and `entityId` across programs.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to ZCode) or `a2c`; `ts_ms` counts from the start of the case and is shared by its files. Left out, so that `seq` has gaps: stderr (none of it is protocol) and the notifications `startup/storageState`, `computer-use/operation-event`, `process/mcpTelemetry`, `v4/telemetry/event`, `v4/telemetry/model-request-metrics`, `v4/telemetry/turn-admission`. `transcript/zcode-db.json`: the session's rows in `<ZCODE_STORAGE_DIR>/cli/db/db.sqlite` after the last program ended; long texts the program writes for its model alone are cut. The scripts are in `../../harness/`.
