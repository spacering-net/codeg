# rejoin-replay

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file"` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Default `thread_unload_delay_secs`. Turn runs a 10 s ticking shell command (never + danger-full-access).
2. ~2.5 s into the command: `thread/resume{excludeTurns:true}` while still subscribed (resume #1).
3. Then `thread/unsubscribe` while the turn runs, wait 1 s, `thread/resume` again (resume #2).

## What to look at

- After each resume response: replayed `item/started` (commandExecution with partial output, agentMessage) before live `outputDelta`s; `item/completed` without a fresh `item/started`.
