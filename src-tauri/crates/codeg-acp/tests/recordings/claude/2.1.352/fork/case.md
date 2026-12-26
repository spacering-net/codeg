# Claude Code 2.1.352 live recording: `fork`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.setup.ndjson`: cwd `/NDLIVE/w/fork`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`
- `wire.ndjson`: cwd `/NDLIVE/w/fork`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5 --resume e09271ac-12aa-4d93-b609-00a2894c2670 --fork-session --session-id f2b33f9d-289f-4a70-b984-ffa27d35bdd1`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. wire.setup.ndjson: one turn 'Remember the code word HERON-7'.
2. wire.ndjson: --resume <id> --fork-session --session-id <new uuid chosen by the host>; prompt 'What was the code word?'.

## What to look at

- system/init.session_id == the host-chosen --session-id; the reply recalls HERON-7 (history copied).
- transcript/projects/<bucket>/ holds both <id>.jsonl (byte-identical to before the fork) and <new id>.jsonl.

## Driver notes (as observed)

```
setup result: {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '93672d7f-6a8c-4ef1-bcdd-df1131c575bd', 'user_message_uuids': ['93672d7f-6a8c-4ef1-bcdd-df1131c575bd'], 'resume_failed': None, 'session_id': 'e09271ac-12aa-4d93-b609-00a2894c2670', 'result': 'OK'} u1=93672d7f-6a8c-4ef1-bcdd-df1131c575bd
setup exit 0
fork result: {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '40cf965e-8d00-45c8-927a-24e650c530c6', 'user_message_uuids': ['40cf965e-8d00-45c8-927a-24e650c530c6'], 'resume_failed': None, 'session_id': 'f2b33f9d-289f-4a70-b984-ffa27d35bdd1', 'result': 'HERON-7'} u2=40cf965e-8d00-45c8-927a-24e650c530c6 requested_new_id=f2b33f9d-289f-4a70-b984-ffa27d35bdd1 init_session=f2b33f9d-289f-4a70-b984-ffa27d35bdd1
fork exit 0
source transcript unchanged: True
files: ['e09271ac-12aa-4d93-b609-00a2894c2670.jsonl', 'f2b33f9d-289f-4a70-b984-ffa27d35bdd1.jsonl']
```
