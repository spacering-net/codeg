# permission

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Process-per-conversation mode: conversation A runs in its own app-server (`wire.ndjson`), then B in another (`wire-convB.ndjson`). Same CODEX_HOME.
2. Each: `thread/start{approvalPolicy:"untrusted", sandbox:"workspace-write"}` + one turn that runs `touch perm-X.txt`; the client answers the command approval with `accept`.

## What to look at

- `item/commandExecution/requestApproval` params (approvalId null for the first prompt) and the `serverRequest/resolved` that follows the answer.
