# shadow-x2-writer-lock

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=600` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. B0 holder app-server (`thread_unload_delay_secs=600`) resumes the thread and keeps it loaded.
2. S app-server (shared `thread-writer-locks` link) tries `thread/resume` on the same id.
3. A second B0 app-server tries the same. `lsof -U` on holder and S for ipc sockets (X11).

## What to look at

- S / second B0 get `already has an active writer`; no shared unix socket between B0 and S.
