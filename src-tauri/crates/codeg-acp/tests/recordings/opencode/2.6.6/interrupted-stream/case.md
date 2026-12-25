# OpenCode 2.6.6 — `session/cancel` while text streams, then while a shell command runs, then a normal turn

- CLI: OpenCode 2.6.6, official release archive `opencode-darwin-arm64.zip` (sha256 `bb743972e90a818371c432e7076646b7fb2872b94c8b3ebd31717de4c636253d`, the same as the GitHub release digest and the ACP registry entry; `codesign --verify --strict` passes), run as `opencode acp` over stdio.
- Model: `gw/gpt-5.6-sol`, effort `high`.

## Environment

Every process was launched with a clean environment (no inherited variables): `HOME` and the four `XDG_*` dirs point into a disposable home (`/NDLIVE/home-<case>`), `TMPDIR` into `/NDLIVE/tmp`, `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, proxy variables passed through. `opencode.json` in that home defines one provider `gw` (`package: @opencode/ai/providers/openai-compatible/responses`) whose `baseURL` and `apiKey` are `{env:NDLIVE_GW_URL}` / `{env:NDLIVE_GW_KEY}`, so neither is written to disk; the gateway URL is scrubbed to `https://gateway.invalid`. Model `gw/gpt-5.6-sol`; every new session gets `session/set_config_option effort=high` (an effort variant turns on reasoning summaries).

## Processes

- `wire.ndjson`
  - argv: `opencode acp`
  - cwd: `/NDLIVE/ws/interrupted-stream`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NDLIVE_GW_KEY`, `NDLIVE_GW_URL`, `NO_PROXY`, `PATH`, `TERM`, `TMPDIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `wire.load.ndjson`
  - argv: `opencode acp`
  - cwd: `/NDLIVE/ws/interrupted-stream`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NDLIVE_GW_KEY`, `NDLIVE_GW_URL`, `NO_PROXY`, `PATH`, `TERM`, `TMPDIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `wire.ndjson`: `initialize`, `session/new`, effort high; prompt to write the numbers one to two hundred, `session/cancel` 0.4 s after the first `agent_message_chunk` (`stopReason: cancelled`); prompt to run `sleep 25; echo finished`, `session/cancel` 1.5 s after the call is `in_progress` (`tool_call_update failed`, `stopReason: cancelled`); prompt "Reply with exactly: done"; close stdin.
2. `wire.load.ndjson`: `initialize`, `session/load` (replays all three turns), close stdin.

## What to look at

- The interrupted text part is stored with exactly the text the live chunks carried, including the chunk that arrived after `session/cancel`; its assistant row gets `finish: error`, `error {type: aborted, message: Step interrupted}`, and the `idle` row `outcome: interrupted`.
- The interrupted tool part is stored `state.status: error` (`metadata.interrupted`), same `call_id`.

## Exits (stdin closed, no signal)

- `wire.ndjson`: rc 0, 0.009 s after stdin close, SIGKILL needed: False
- `wire.load.ndjson`: rc 0, 0.004 s after stdin close, SIGKILL needed: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to OpenCode, stdin), `a2c` (OpenCode stdout) or `stderr` (none was written); `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; its time is listed under Exits. The client advertises `fs`, `terminal`, `elicitation.form` and `_meta["opencode/child-session-updates"]`, like Codeg; it answers `session/request_permission` with `allow_once` (none was asked). The driver is in `../../harness/` (`.txt` suffix so repo tooling ignores it).
`transcript/opencode-db.json`: the session tables of the `opencode.db` the case left (copied after the last process exited, read from a copy), i.e. the rows Codeg's OpenCode parser reads: `session_v2` (id, parent/fork columns, directory, title, version, agent, model, times), `session_message` and `session_part` (whole rows; `data` and the JSON columns parsed). 2.6.6 keeps every assistant part in `session_part` (`content: []` on the message row), ordered by `ordinal` across text, reasoning and tool parts.
