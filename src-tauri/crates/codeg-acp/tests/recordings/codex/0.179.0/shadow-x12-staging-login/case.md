# shadow-x12-staging-login

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Staging home `S/.codeg-login-<uuid>` holding only a copy of the base `config.toml` (+ catalog).
2. Staging app-server: `account/login/start{type:"apiKey", apiKey:<invalid>}`; then one turn (fails).
3. sha256 of S and base `auth.json` before/after; S app-server then runs a normal turn.

## What to look at

- Staging turn failure shape with a bad key (`unauthorized`?) and that S/base credentials are untouched.
