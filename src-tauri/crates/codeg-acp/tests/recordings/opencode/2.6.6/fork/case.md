# OpenCode 2.6.6 — `session/fork` after a tool turn, a prompt on the fork, then `session/load` of the fork

- CLI: OpenCode 2.6.6, official release archive `opencode-darwin-arm64.zip` (sha256 `bb743972e90a818371c432e7076646b7fb2872b94c8b3ebd31717de4c636253d`, the same as the GitHub release digest and the ACP registry entry; `codesign --verify --strict` passes), run as `opencode acp` over stdio.
- Model: `gw/gpt-5.6-sol`, effort `high`.

## Environment

Every process was launched with a clean environment (no inherited variables): `HOME` and the four `XDG_*` dirs point into a disposable home (`/NDLIVE/home-<case>`), `TMPDIR` into `/NDLIVE/tmp`, `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, proxy variables passed through. `opencode.json` in that home defines one provider `gw` (`package: @opencode/ai/providers/openai-compatible/responses`) whose `baseURL` and `apiKey` are `{env:NDLIVE_GW_URL}` / `{env:NDLIVE_GW_KEY}`, so neither is written to disk; the gateway URL is scrubbed to `https://gateway.invalid`. Model `gw/gpt-5.6-sol`; every new session gets `session/set_config_option effort=high` (an effort variant turns on reasoning summaries).

## Processes

- `wire.ndjson`
  - argv: `opencode acp`
  - cwd: `/NDLIVE/ws/fork`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NDLIVE_GW_KEY`, `NDLIVE_GW_URL`, `NO_PROXY`, `PATH`, `TERM`, `TMPDIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `wire.load-fork.ndjson`
  - argv: `opencode acp`
  - cwd: `/NDLIVE/ws/fork`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NDLIVE_GW_KEY`, `NDLIVE_GW_URL`, `NO_PROXY`, `PATH`, `TERM`, `TMPDIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `wire.ndjson`: `initialize`, `session/new`, effort high, the `read` + answer prompt, `session/fork` (returns a new session id), prompt "Reply with exactly: beta" on the fork, close stdin.
2. `wire.load-fork.ndjson`: `initialize`, `session/load` of the fork (replays the copied turn and the fork's own), close stdin.

## What to look at

- The fork's copied rows get new ids `msg_<fork event>_<seq>` and keep their `seq`; the tool part keeps its `id`/`call_id` (`call_…` appears in both sessions).
- `session_v2.fork_session_id` / `fork_boundary {type: through, messageID}` name the parent; a synthetic `msg_fork_notice_<session>` row precedes the fork's first prompt (no frame, no item).

## Exits (stdin closed, no signal)

- `wire.ndjson`: rc 0, 0.006 s after stdin close, SIGKILL needed: False
- `wire.load-fork.ndjson`: rc 0, 0.009 s after stdin close, SIGKILL needed: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to OpenCode, stdin), `a2c` (OpenCode stdout) or `stderr` (none was written); `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; its time is listed under Exits. The client advertises `fs`, `terminal`, `elicitation.form` and `_meta["opencode/child-session-updates"]`, like Codeg; it answers `session/request_permission` with `allow_once` (none was asked). The driver is in `../../harness/` (`.txt` suffix so repo tooling ignores it).
`transcript/opencode-db.json`: the session tables of the `opencode.db` the case left (copied after the last process exited, read from a copy), i.e. the rows Codeg's OpenCode parser reads: `session_v2` (id, parent/fork columns, directory, title, version, agent, model, times), `session_message` and `session_part` (whole rows; `data` and the JSON columns parsed). 2.6.6 keeps every assistant part in `session_part` (`content: []` on the message row), ordered by `ordinal` across text, reasoning and tool parts.
