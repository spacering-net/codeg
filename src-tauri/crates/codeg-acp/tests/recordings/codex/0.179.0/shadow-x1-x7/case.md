# shadow-x1-x7

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `CODEX_SQLITE_HOME`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Base B0 = disposable CODEX_HOME; shadow S built per DESIGN §5A (SHARED-DIR/FILE symlinks to B0, private `auth.json` + catalog copy). S launched with `CODEX_SQLITE_HOME=<B0>`.
2. B0 app-server: thread + turn 1; unsubscribe; exit.
3. S app-server: `thread/resume` by id, turn 2, `thread/list`.
4. B0 app-server again: `thread/list`.

## What to look at

- Same rollout file grows (no new rollout); thread listed once on both; no `*.sqlite` in S (notes.txt).
