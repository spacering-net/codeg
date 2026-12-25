# Claude Code 2.1.352 live recording: `transplant-c1`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.setup.ndjson`: cwd `/NDLIVE/w/transplant`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`
- `wire.ndjson`: cwd `/NDLIVE/w/transplant`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5 --resume 4d0139ea-fd6a-4c82-bd45-94a8073cc655`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. Home A (wire.setup.ndjson): t1 'Remember OSPREY-9' + Write data.txt=v1 (can_use_tool allowed); t2 Write data.txt=v2; t3 Task subagent.
2. Close A. Copy projects/<A bucket>/<id>.jsonl + <id>/ + file-history/<id>/ into home B (same cwd, same token).
3. Home B (wire.ndjson): --resume <id>; t4 'What was the code word?'; rewind_files{user_message_id:<t2 uuid>, dry_run:true}; rewind_files{user_message_id:<t2 uuid>}.

## What to look at

- C1: init session_id == id, reply OSPREY-9, B's jsonl grows (68 -> 81 lines), A's config tree byte-identical afterwards.
- C3: dry run {canRewind:true, filesChanged:[data.txt], insertions:1, deletions:1}; real {canRewind:true, skippedLinks:0}; data.txt is 'v1' again.
- transcript/A and transcript/B are the two config dirs' projects/ and file-history/.

## Driver notes (as observed)

```
A t1 u1=3256e6c7-4e61-4127-bc76-bbdf866cd88b {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '3256e6c7-4e61-4127-bc76-bbdf866cd88b', 'user_message_uuids': ['3256e6c7-4e61-4127-bc76-bbdf866cd88b'], 'resume_failed': None, 'session_id': '4d0139ea-fd6a-4c82-bd45-94a8073cc655', 'result': 'OK'}
A t2 u2=58a29a76-6481-407c-ad23-ee34176dc3a1 {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '58a29a76-6481-407c-ad23-ee34176dc3a1', 'user_message_uuids': ['58a29a76-6481-407c-ad23-ee34176dc3a1'], 'resume_failed': None, 'session_id': '4d0139ea-fd6a-4c82-bd45-94a8073cc655', 'result': 'OK'}
A t3 u3=2e781d86-ef39-45ec-8aaa-cc7c455c6c9e {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '2e781d86-ef39-45ec-8aaa-cc7c455c6c9e', 'user_message_uuids': ['2e781d86-ef39-45ec-8aaa-cc7c455c6c9e'], 'resume_failed': None, 'session_id': '4d0139ea-fd6a-4c82-bd45-94a8073cc655', 'result': '5'}
A exit 0
data.txt after A: 'v2'
copied into B: ['projects/-NDLIVE-w-transplant/4d0139ea-fd6a-4c82-bd45-94a8073cc655.jsonl', 'projects/-NDLIVE-w-transplant/4d0139ea-fd6a-4c82-bd45-94a8073cc655/', 'file-history/4d0139ea-fd6a-4c82-bd45-94a8073cc655/']
B t4 u4=7fa328e1-a3b8-4545-87a0-af0cbf12be1a {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '7fa328e1-a3b8-4545-87a0-af0cbf12be1a', 'user_message_uuids': ['7fa328e1-a3b8-4545-87a0-af0cbf12be1a'], 'resume_failed': None, 'session_id': '4d0139ea-fd6a-4c82-bd45-94a8073cc655', 'result': 'OSPREY-9'} init_session=4d0139ea-fd6a-4c82-bd45-94a8073cc655 expected=4d0139ea-fd6a-4c82-bd45-94a8073cc655
C3 rewind dry_run: {"subtype": "success", "request_id": "lchzlmvjcx9vj", "response": {"canRewind": true, "filesChanged": ["/NDLIVE/w/transplant/data.txt"], "insertions": 1, "deletions": 1}}
C3 rewind: {"subtype": "success", "request_id": "9kl30tofne07c", "response": {"canRewind": true, "skippedLinks": 0}}
data.txt after rewind in B: 'v1'
B exit 0
B jsonl lines before=68 after=81
A config files changed after B ran: []
```
