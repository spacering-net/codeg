# Claude Code 2.1.352 live recording: `title`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.nonessential-off.ndjson`: cwd `/NDLIVE/w/title-nonessential-off`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`
- `wire.ndjson`: cwd `/NDLIVE/w/title-nonessential-default`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. wire.ndjson: same env as other cases but without CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC; one prompt.
2. wire.nonessential-off.ndjson: with CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1; one prompt; then generate_session_title{description, persist:true}.

## What to look at

- Without the variable the CLI writes {type:'ai-title'} into the transcript itself (twice, identical); no wire frame announces it.
- With the variable there is no ai-title until generate_session_title{persist:true}, which returns {title} and writes the ai-title line.

## Driver notes (as observed)

```
nonessential-off: {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '76329dea-629a-415a-a03a-eb850d2a444c', 'user_message_uuids': ['76329dea-629a-415a-a03a-eb850d2a444c'], 'resume_failed': None, 'session_id': 'f7974527-776c-4cab-b723-74d7acbf9fad', 'result': 'Juniper'}
nonessential-off: transcript has ai-title=False custom-title=False summary=False
generate_session_title: {"subtype": "success", "request_id": "6xaliq7rcse1y", "response": {"title": "Pet heron names"}}
nonessential-off: after generate_session_title ai-title=True custom-title=False
nonessential-off: exit 0
nonessential-default: {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '83b43ab8-84b6-4348-a626-382c43490e19', 'user_message_uuids': ['83b43ab8-84b6-4348-a626-382c43490e19'], 'resume_failed': None, 'session_id': 'bbaf9d8d-1a03-455d-9986-6e35360bf323', 'result': 'Juniper'}
nonessential-default: transcript has ai-title=True custom-title=False summary=False
nonessential-default: exit 0
```
