# ZCode 4.2.1 — A stdio MCP server given at `createSession`, with a permission; a second session on the same server with its own token

- Program: ZCode desktop 4.2.1 for macOS arm64, `ZCode-4.2.1-mac-arm64.zip` from `https://cdn-zcode.z.ai/zcode/electron/releases/4.2.1/macos-arm64/` (sha256 `ffbf75ccf2225ddf44aca46ece00b4d4de8bc4d3b6ae9fcd2f003bc165af2108`; the sha512 is the one in the vendor's `latest.yml`). Its runtime calls itself 0.18.4 (`Contents/Resources/glm/zcode.cjs`).
- Run as `node zcode.cjs app-server --stdio` with Node 24.18.0: one JSON object per line, `{id, method, params}` without a `jsonrpc` field (the program refuses frames that carry one).
- Model: a scripted stand-in on the local machine (`scripts/agent-e2e/fake_llm.py` with two more orders, `TOOL <name> <json>` and `THINK`), so the answers mean nothing; the user's text is the order. No account.

## Environment

Clean environment: `HOME`, `ZCODE_STORAGE_DIR=<home>/.zcode`, `ZCODE_DATA_BASE_DIR=<home>`, `ZCODE_BUILTIN_PROVIDER_CONFIG_FILE=<app>/config/provider/zcode-builtin.json`, `ZCODE_PERSONAL_PROVIDER_CONFIG_FILE=<home>/provider.json` (one provider `custom:codeg`, api `anthropic-messages`), `TMPDIR`, `PATH`, `LANG`, `TERM`, `SHELL`, `NO_PROXY` and proxies that lead nowhere. Home, project and TMPDIR are `/NDLIVE/home-<case>`, `/NDLIVE/ws/<case>`, `/NDLIVE/tmp`.

## Steps

1. `v4/command createSession` (`mode: build`, `mcpServers: [{name, command, args, env: [{name, value}], isolation: "session"}]`), `v4/conversation/subscribe`, `SAY ready`.
2. The model calls `mcp__codeg-mcp__marker`; the permission is answered with the first option.
3. A second `createSession` (`mode: yolo`) whose server has another `PROBE_TOKEN`; the same tool.

## What to look at

- The tool's answer holds the token of its own session: each session runs its own copy of the MCP server.
- `interaction/requestOfficialMcpAuthHeaders` (for the program's own plugin) is answered with an error; nothing else suffers.
- The MCP tool isn't in the first model request of a session (the program offers `WaitForMcpServers` there); a call to it works all the same.

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to ZCode) or `a2c`; `ts_ms` counts from the start of the case and is shared by its files. Left out, so that `seq` has gaps: stderr (none of it is protocol) and the notifications `startup/storageState`, `computer-use/operation-event`, `process/mcpTelemetry`, `v4/telemetry/event`, `v4/telemetry/model-request-metrics`, `v4/telemetry/turn-admission`. `transcript/zcode-db.json`: the session's rows in `<ZCODE_STORAGE_DIR>/cli/db/db.sqlite` after the last program ended; long texts the program writes for its model alone are cut. The scripts are in `../../harness/`.
