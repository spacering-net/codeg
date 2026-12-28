# compact

- CLI: `@openai/codex` 0.179.0 (native `codex` binary from `@openai/codex-darwin-arm64`, launched directly, not via codex.js)
- Launch: `/usr/bin/env -i <env> /NDLIVE/cli-0.179.0/node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex app-server -c cli_auth_credentials_store="file" -c thread_unload_delay_secs=0` over stdio (JSONL, JSON-RPC without `jsonrpc` field)
- Env names set: `ALL_PROXY`, `CODEX_HOME`, `CODEX_MANAGED_BY_NPM`, `CODEX_MANAGED_PACKAGE_ROOT`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- Model: `gpt-5.6-luna` (effort `low`), provider `codeg` (custom Responses gateway, API-key auth)

## Steps

1. Turn 1 (MANGO), turn 2 (LIME); `thread/revert{beforeTurnId: turn2}`.
2. `thread/settings/update{effort:"medium"}`, then `thread/compact/start` and wait for that turn.
3. Turn 3 asks for the remembered fruits (expect MANGO only).

## What to look at

- Rollout files before/after revert and compaction (`notes.txt`): new segment file? `.jsonl.zst`?
- Compact response has no turn id; the compact turn's `contextCompaction` item.
