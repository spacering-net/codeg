# Claude Code 2.1.352 live recording: `resume`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.setup.ndjson`: cwd `/NDLIVE/w/resume`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`
- `wire.ndjson`: cwd `/NDLIVE/w/resume`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5 --resume 2b23fda0-279c-4a1a-beb3-1dce35f8dca4`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. wire.setup.ndjson: initialize; prompt 'Remember the code word PELICAN-42. Reply only: OK'; close stdin.
2. wire.ndjson: relaunch with --resume <session_id> in the same config dir and cwd; initialize; prompt 'What was the code word?'.

## What to look at

- system/init.session_id after --resume equals the original id; the reply recalls PELICAN-42.
- result.user_message_uuid(s) == the uuid of the user frame Codeg sent (also echoed by the isReplay user frame and command_lifecycle.command_uuid).
- transcript: the resumed turn is appended to the same <id>.jsonl; no ai-title (CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1, see ../title).
- no rate_limit_event frames: this gateway does not emit them.

## Driver notes (as observed)

```
setup result: {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '7dd35d42-fb09-45fb-af1a-e67f5c22e07e', 'user_message_uuids': ['7dd35d42-fb09-45fb-af1a-e67f5c22e07e'], 'resume_failed': None, 'session_id': '2b23fda0-279c-4a1a-beb3-1dce35f8dca4', 'result': 'OK'} u1=7dd35d42-fb09-45fb-af1a-e67f5c22e07e
setup exit 0
resume result: {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '4cbd20e5-071c-437c-83b8-cc03eab79e1b', 'user_message_uuids': ['4cbd20e5-071c-437c-83b8-cc03eab79e1b'], 'resume_failed': None, 'session_id': '2b23fda0-279c-4a1a-beb3-1dce35f8dca4', 'result': 'PELICAN-42'} u2=4cbd20e5-071c-437c-83b8-cc03eab79e1b
resume init session_id=2b23fda0-279c-4a1a-beb3-1dce35f8dca4 expected=2b23fda0-279c-4a1a-beb3-1dce35f8dca4
resume exit 0
```
