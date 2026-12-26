# resume

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Process-per-conversation mode, two conversations A and B (sequential).
2. Per conversation: process 1 = `thread/start` + turn 1, then close stdin (exit).
3. Process 2 = `thread/resume{threadId, excludeTurns:true}` + `thread/turns/list` + turn 2 asking for the code word.

## What to look at

- Wire files: `wire.ndjson` (A p1), `wire-convA-p2`, `wire-convB-p1`, `wire-convB-p2`.
- Resume response shape (`initialTurnsPage`, cursors, `itemsRevision`), and that turn 2 appends to the same rollout.
