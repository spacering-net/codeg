# provider-x6-mismatch

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0 -c model_provider="openai"` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Copy of a thread recorded under provider `codeg` into fresh home H6; app-server with `-c model_provider="openai"`.
2. `thread/resume{path}` without provider override; then with `modelProvider:"openai"`. No turns.

## What to look at

- Error text/code for a provider change on resume (or which provider the resumed thread reports).
