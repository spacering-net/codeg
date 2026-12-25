# child-unload

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. `-c thread_unload_delay_secs=0`; parent thread on `gpt-6.2-sol` (multi-agent v2 in the catalog), never + danger-full-access.
2. Turn 1: spawn one sub-agent, wait, report. Observe child `thread/started` / `thread/closed`.
3. `thread/read` on the closed child; turn 2 asks the parent to message the same sub-agent again.
4. Finally the client reloads the child with `thread/resume{excludeTurns:true}`.

## What to look at

- Child `thread/closed` timing (parent stays loaded); whether the parent's send/wait reloads the child (new `thread/started` for the child id); child rollouts in `transcript/`.
