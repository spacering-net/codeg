# shadow-x10-bundled-marketplace

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0 -c marketplaces.openai-bundled.source="/NDLIVE/home-x10/shadow-S/.tmp/bundled-marketplaces/openai-bundled"` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `CODEX_SQLITE_HOME`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Fresh base with a **synthetic** local marketplace at `<base>/.tmp/bundled-marketplaces/openai-bundled` (one plugin `codeg-probe`; Codex Desktop, which normally seeds it, is not installed) named in the shared config.toml.
2. `plugin/list` on B0; on S without override; on S with the P4 override (`marketplaces.openai-bundled.source`) pointing at S's private `.tmp` (empty); on S with the override and `S/.tmp/bundled-marketplaces` linked to the base.

## What to look at

- Which runs list `openai-bundled` / `codeg-probe` (notes.txt).
