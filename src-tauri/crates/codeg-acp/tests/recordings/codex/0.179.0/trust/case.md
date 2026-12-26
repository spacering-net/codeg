# trust

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file"` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Fresh CODEX_HOME whose config.toml has no `projects` table; one git repo per scenario.
2. `thread/start` per scenario (see `results.json`); after each, diff `config.toml` `projects`.
3. Thread with per-thread `config.hooks` (SessionStart + UserPromptSubmit command hooks writing a marker) + per-thread trusted project; `hooks/list{threadId}` and `hooks/list{cwds}`; one turn.

## What to look at

- `results.json` `config_toml_projects_added` per scenario; `config.toml.after` (secrets scrubbed).
- Hook marker contents and `hooks/list` trust status in `notes.txt`.
