# Claude Code 2.1.352 live recording: `steer`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.ndjson`: cwd `/NDLIVE/w/steer`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. Prompt u1 makes Bash run 'sleep 8; echo first'; 2 s after the tool_use assistant frame the host sends u2 with priority:'next'.

## What to look at

- u2: command_lifecycle queued at once, started only after the tool_result, isReplay echo after the tool_result.
- No intermediate result (L6): one root result with user_message_uuid=u1 and user_message_uuids=[u1,u2]; then lifecycle u1 completed; idle.

## Driver notes (as observed)

```
u1=47945a8e-8e5f-477a-bc20-d37c1f72cb27 u2(steer,next)=96509baf-6683-46ff-bb9e-7d87d91972f2
result: {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '47945a8e-8e5f-477a-bc20-d37c1f72cb27', 'user_message_uuids': ['47945a8e-8e5f-477a-bc20-d37c1f72cb27', '96509baf-6683-46ff-bb9e-7d87d91972f2'], 'resume_failed': None, 'session_id': 'e437d09b-89fd-4513-aa42-acaf80d89696', 'result': 'first\nSECOND'}
exit 0
```
