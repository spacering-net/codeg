# OpenCode 2.6.6 — A session prompted in one process, then `session/load` and `session/resume` in fresh ones

- CLI: OpenCode 2.6.6, official release archive `opencode-darwin-arm64.zip` (sha256 `bb743972e90a818371c432e7076646b7fb2872b94c8b3ebd31717de4c636253d`, the same as the GitHub release digest and the ACP registry entry; `codesign --verify --strict` passes), run as `opencode acp` over stdio.
- Model: `gw/gpt-5.6-sol`, effort `high`.

## Environment

Every process was launched with a clean environment (no inherited variables): `HOME` and the four `XDG_*` dirs point into a disposable home (`/NDLIVE/home-<case>`), `TMPDIR` into `/NDLIVE/tmp`, `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, proxy variables passed through. `opencode.json` in that home defines one provider `gw` (`package: @opencode/ai/providers/openai-compatible/responses`) whose `baseURL` and `apiKey` are `{env:NDLIVE_GW_URL}` / `{env:NDLIVE_GW_KEY}`, so neither is written to disk; the gateway URL is scrubbed to `https://gateway.invalid`. Model `gw/gpt-5.6-sol`; every new session gets `session/set_config_option effort=high` (an effort variant turns on reasoning summaries).

## Processes

- `wire.seed.ndjson`
  - argv: `opencode acp`
  - cwd: `/NDLIVE/ws/resume`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NDLIVE_GW_KEY`, `NDLIVE_GW_URL`, `NO_PROXY`, `PATH`, `TERM`, `TMPDIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `wire.ndjson`
  - argv: `opencode acp`
  - cwd: `/NDLIVE/ws/resume`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NDLIVE_GW_KEY`, `NDLIVE_GW_URL`, `NO_PROXY`, `PATH`, `TERM`, `TMPDIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`
- `wire.resume.ndjson`
  - argv: `opencode acp`
  - cwd: `/NDLIVE/ws/resume`
  - env names: `ALL_PROXY`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NDLIVE_GW_KEY`, `NDLIVE_GW_URL`, `NO_PROXY`, `PATH`, `TERM`, `TMPDIR`, `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `all_proxy`, `http_proxy`, `https_proxy`, `no_proxy`

## Steps

1. `wire.seed.ndjson`: `initialize`, `session/new`, effort high, prompt "Use your read tool to read hello.txt. Then reply with only the number of vowels in the whole file." (one `read` call, then the answer), close stdin.
2. `wire.ndjson`: `initialize`, `session/load` (replays the first turn), prompt "Reply with exactly: ok", close stdin.
3. `wire.resume.ndjson`: `initialize`, `session/resume` (no replay), prompt "Reply with exactly: ok again", close stdin.

## What to look at

- Live text chunks carry `messageId` = the assistant `session_message.id`; reasoning chunks carry `<that id>:reasoning:<n>` (n counts reasoning parts only); tool frames carry `toolCallId` = the tool part's `id` (= `session_part.call_id`). The live prompt's own user message id appears on no live frame; only the `session/load` replay sends it (`user_message_chunk.messageId`).
- The second step of the first turn stores a reasoning part with empty text (no summary): live sends no thought chunk for it, the replay sends one with empty text.
- Each step is its own assistant row (`finish: tool-calls`, then `stop`); `idle` and `model-switched` rows are bookkeeping.

## Exits (stdin closed, no signal)

- `wire.seed.ndjson`: rc 0, 0.008 s after stdin close, SIGKILL needed: False
- `wire.ndjson`: rc 0, 0.021 s after stdin close, SIGKILL needed: False
- `wire.resume.ndjson`: rc 0, 0.009 s after stdin close, SIGKILL needed: False

## Files

`wire*.ndjson`: one record per line, `{seq, ts_ms, dir, line}`; `dir` is `c2a` (client to OpenCode, stdin), `a2c` (OpenCode stdout) or `stderr` (none was written); `ts_ms` counts from the case start and is shared by all wire files of the case. Closing stdin is not a frame; its time is listed under Exits. The client advertises `fs`, `terminal`, `elicitation.form` and `_meta["opencode/child-session-updates"]`, like Codeg; it answers `session/request_permission` with `allow_once` (none was asked). The driver is in `../../harness/` (`.txt` suffix so repo tooling ignores it).
`transcript/opencode-db.json`: the session tables of the `opencode.db` the case left (copied after the last process exited, read from a copy), i.e. the rows Codeg's OpenCode parser reads: `session_v2` (id, parent/fork columns, directory, title, version, agent, model, times), `session_message` and `session_part` (whole rows; `data` and the JSON columns parsed). 2.6.6 keeps every assistant part in `session_part` (`content: []` on the message row), ordered by `ordinal` across text, reasoning and tool parts.
