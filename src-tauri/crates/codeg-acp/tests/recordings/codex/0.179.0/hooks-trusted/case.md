# hooks-trusted

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Thread 1: per-thread `config.hooks` (SessionStart + UserPromptSubmit) + per-thread trusted project; `hooks/list{threadId}` gives each hook's key + `currentHash` (status untrusted).
2. Thread 2: same hooks plus per-thread `config.hooks.state.<key>.trusted_hash = currentHash`; `hooks/list{threadId}`; one turn.

## What to look at

- Whether per-thread `hooks.state` makes per-thread hooks trusted and run (marker file, hook notifications).
