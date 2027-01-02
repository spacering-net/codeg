# Claude Code 2.1.352 live recording: `subagent`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.ndjson`: cwd `/NDLIVE/w/subagent`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. initialize with forwardSubagentText:true; prompt asks the Task tool for a general-purpose subagent.

## What to look at

- Tool name in the frames is 'Agent' (init tools list says 'Task'); task_started is_backgrounded=true, tool_result 'Async agent launched successfully'.
- Root result for u1 arrives while the subagent still runs (no idle). Forwarded subagent words come as assistant frames with parent_tool_use_id=<Agent tool_use id> (a thinking block with empty text, then text).
- task_updated/task_notification, then a self-started turn: system/init and result with user_message_uuid(s)=null; idle only after it.
- transcript/projects/<bucket>/<id>/subagents/ holds the subagent transcript.

## Driver notes (as observed)

```
result: u=8808c7b0-11e0-401d-9dd1-413e6c1aa298 {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '8808c7b0-11e0-401d-9dd1-413e6c1aa298', 'user_message_uuids': ['8808c7b0-11e0-401d-9dd1-413e6c1aa298'], 'resume_failed': None, 'session_id': 'a9266da2-eb74-432f-81bc-6a8eb95658a1', 'result': "The subagent is still running. I'll reply with its result once the completion notification arrives."}
result: u=8808c7b0-11e0-401d-9dd1-413e6c1aa298 {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': None, 'user_message_uuids': None, 'resume_failed': None, 'session_id': 'a9266da2-eb74-432f-81bc-6a8eb95658a1', 'result': 'Herons are long-legged wading birds that stand motionless in shallow water before striking at fish with a quick thrust of their beak.\n\nDONE'}
frames with parent_tool_use_id: 2 types=[('assistant', None)]
exit 0
```
