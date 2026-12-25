# elicitation

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. One app-server; per variant a thread with a per-thread stdio MCP server `probe` (stdlib Python) whose `ask_user` tool sends a form `elicitation/create` back to Codex.
2. Variants: `approvalPolicy:never` + danger-full-access; same + `threadSource:"user"`; granular{mcp_elicitations:true, rest false} + danger-full-access.
3. The client accepts every server request (form answer `{answer:"blue"}`).

## What to look at

- `results.json` `server_requests` (did `mcpServer/elicitation/request` reach the client?) and `mcp_results` (what the MCP server got back).
- `mcp-probe.log`: the raw `elicitation/create` response seen by the server.
