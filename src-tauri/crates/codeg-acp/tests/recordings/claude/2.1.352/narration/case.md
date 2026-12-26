# Claude Code 2.1.352 live recording: `narration`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.ndjson`: cwd `/NDLIVE/w/narration`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-opus-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENABLE_TODO_TOOLS`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. claude-opus-5-5, CLAUDE_CODE_ENABLE_TODO_TOOLS=1, a prompt asking for one sentence before each of three tool calls.

## What to look at

- No thinking blocks and no narration_block_indexes: the between-tool prose arrives as ordinary text blocks (thinking adaptive, display 'updates', effort medium per the transcript's api-request line).

## Driver notes (as observed)

```
opus+todo1 task-like tools=['Task', 'TaskCreate', 'TaskGet', 'TaskList', 'TaskStop', 'TaskUpdate'] ntools=29
result: u=b84b4f59-2b60-4ee4-8d55-d700ba047892 {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': 'b84b4f59-2b60-4ee4-8d55-d700ba047892', 'user_message_uuids': ['b84b4f59-2b60-4ee4-8d55-d700ba047892'], 'resume_failed': None, 'session_id': '9d350297-eb16-4679-a827-1d979c286b1c', 'result': 'alpha beta'}
assistant msg=msg_011CiEoKDHsDfsXwcdNK2HH5 blocks=['text'] narration_block_indexes=None
assistant msg=msg_011CiEoKDHsDfsXwcdNK2HH5 blocks=['tool_use'] narration_block_indexes=None
assistant msg=msg_011CiEoKMTzg9Xc8HFxD3ojd blocks=['text'] narration_block_indexes=None
assistant msg=msg_011CiEoKMTzg9Xc8HFxD3ojd blocks=['tool_use'] narration_block_indexes=None
assistant msg=msg_011CiEoKTX8HgzDRDnrk8LZL blocks=['text'] narration_block_indexes=None
assistant msg=msg_011CiEoKTX8HgzDRDnrk8LZL blocks=['tool_use'] narration_block_indexes=None
assistant msg=msg_011CiEoKb2KsX5kATvWUstri blocks=['text'] narration_block_indexes=None
exit 0
```
