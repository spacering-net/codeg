# Claude Code 2.1.352 live recording: `repeated-prompt`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.ndjson`: cwd `/NDLIVE/w/repeated`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. One process; the same text 'Reply with just the word: ping' sent twice, each after the previous result.

## What to look at

- Two distinct client uuids; each result.user_message_uuid matches its own prompt; transcript user lines carry those uuids, so identical text never collides.

## Driver notes (as observed)

```
turn 0: u=73eb631a-3607-4ff8-a37f-2908b665f2d8 {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '73eb631a-3607-4ff8-a37f-2908b665f2d8', 'user_message_uuids': ['73eb631a-3607-4ff8-a37f-2908b665f2d8'], 'resume_failed': None, 'session_id': '7aa7c59b-f135-45c7-a6b2-372f9102dacc', 'result': 'ping'}
turn 1: u=2c2ad777-8498-45a5-b403-c20b494ce361 {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '2c2ad777-8498-45a5-b403-c20b494ce361', 'user_message_uuids': ['2c2ad777-8498-45a5-b403-c20b494ce361'], 'resume_failed': None, 'session_id': '7aa7c59b-f135-45c7-a6b2-372f9102dacc', 'result': 'ping'}
exit 0
```
