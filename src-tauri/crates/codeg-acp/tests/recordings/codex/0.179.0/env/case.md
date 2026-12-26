# env

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. One app-server (pooled), two threads in one folder, each with per-thread `config.shell_environment_policy.set.CODEG_CLI_CALLER` and `config.mcp_servers.probe.env.CODEG_CLI_CALLER` (thread-A / thread-B). The app-server process itself has no CODEG_CLI_CALLER.
2. Both turns started concurrently: echo the variable in the shell, then call the probe MCP tool `show_env`.

## What to look at

- `results.json`: shell output and MCP result per thread.
- `mcp-probe.log`: one MCP server process per thread, each with its own CODEG_CLI_CALLER.
