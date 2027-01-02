# shadow-x8-deleted

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Thread created on shadow S (case shadow-x12-staging-login) stores `threads.rollout_path` under S's literal path (`threads-before-delete.json`). S is deleted (links unlinked first, then the directory).
2. B0 app-server: `thread/resume` by id; then by the real base path.
3. Recreate a husk `S/` holding only `sessions -> B0/sessions`; `thread/resume` by id; one turn.

## What to look at

- Resume by id fails (`no rollout found`), resume by real path fails (`stale path`); the husk makes it work.
