# Claude Code 2.1.352 live recording: `interrupted-stream`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.ndjson`: cwd `/NDLIVE/w/interrupted`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. Prompt asking for a long list; after 5 content_block_delta stream events the host sends control_request interrupt; then a second prompt 'Reply with just the word: done'.

## What to look at

- The model happened to start a Bash tool_use block; the interrupt cut it mid-stream.
- message_stop stream_event carries abandoned_blocks{api_message_id, from_block_index:0} (frame level): the half-streamed block never gets an assistant frame.
- Synthetic user frame '[Request interrupted by user]', then result subtype=error_during_execution, is_error=true, terminal_reason=aborted_streaming, result=null, user_message_uuids=[u1].
- interrupt response {still_queued:[]}; the next prompt runs normally.

## Driver notes (as observed)

```
interrupt response: {"subtype": "success", "request_id": "apjxq6zx38cg3", "response": {"still_queued": []}}
interrupted result: u1=3c52a59f-9eed-44de-ac5c-b4ec1f49123d {'subtype': 'error_during_execution', 'is_error': True, 'terminal_reason': 'aborted_streaming', 'user_message_uuid': '3c52a59f-9eed-44de-ac5c-b4ec1f49123d', 'user_message_uuids': ['3c52a59f-9eed-44de-ac5c-b4ec1f49123d'], 'resume_failed': None, 'session_id': 'b873b4d1-e7a2-4d8b-9150-0777f57f621c', 'result': None}
after-interrupt result: u2=09bdc46b-d804-4c34-8249-cb2c68cf3712 {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '09bdc46b-d804-4c34-8249-cb2c68cf3712', 'user_message_uuids': ['09bdc46b-d804-4c34-8249-cb2c68cf3712'], 'resume_failed': None, 'session_id': 'b873b4d1-e7a2-4d8b-9150-0777f57f621c', 'result': 'done'}
exit 0
```
