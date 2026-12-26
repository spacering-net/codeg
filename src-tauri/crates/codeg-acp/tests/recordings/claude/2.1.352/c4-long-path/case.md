# Claude Code 2.1.352 live recording: `c4-long-path`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.
- Renamed here: the buckets under `transcript/` are cut to `-NDLIVE-w-c4-long-path` (B2's: `…-0000000`), because their real names (see the driver notes) make paths Windows can't check out.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.setup.ndjson`: cwd `/NDLIVE/w/c4-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-/another-long-path-segment-another-long-path-segment-another-long-path-segment-another-long-path-segment-another-long-path-segment-/proj`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`
- `wire.ndjson`: cwd `/NDLIVE/w/c4-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-/another-long-path-segment-another-long-path-segment-another-long-path-segment-another-long-path-segment-another-long-path-segment-/proj`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5 --resume 69cd9fbb-538a-45f3-8dad-e324b265c334`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`
- `wire.b2-wrong-bucket.ndjson`: cwd `/NDLIVE/w/c4-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-/another-long-path-segment-another-long-path-segment-another-long-path-segment-another-long-path-segment-another-long-path-segment-/proj`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5 --resume 69cd9fbb-538a-45f3-8dad-e324b265c334`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. cwd longer than 200 chars. Home A (wire.setup.ndjson): one turn. Copy into B keeping A's bucket name; B (wire.ndjson) resumes.
2. B2 (wire.b2-wrong-bucket.ndjson): same file under a bucket whose hash suffix is replaced by -0000000; resume.

## What to look at

- Bucket = first 200 sanitized chars + '-' + short base36 hash. The hash was computed over the real path; after scrubbing (/HOME, /NDLIVE) the prefix no longer matches its hash.
- B resumes; B2 also resumes (lookup by the 200-char prefix) and appends to the wrong-suffix file; the CLI additionally creates the correct-suffix bucket with only memory/.

## Driver notes (as observed)

```
cwd length=281
A u1=8e17d24d-4a27-48dd-a2fd-368930e9b05b {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '8e17d24d-4a27-48dd-a2fd-368930e9b05b', 'user_message_uuids': ['8e17d24d-4a27-48dd-a2fd-368930e9b05b'], 'resume_failed': None, 'session_id': '69cd9fbb-538a-45f3-8dad-e324b265c334', 'result': 'OK'}
A exit 0
A bucket='-NDLIVE-w-c4-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment--another-long-path-segment-another-long-path-segment-an-jo5zmm' len=207; copied=['projects/-NDLIVE-w-c4-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment--another-long-path-segment-another-long-path-segment-an-jo5zmm/69cd9fbb-538a-45f3-8dad-e324b265c334.jsonl']
B (same bucket name) u2=9741b187-d8c2-4e6a-bd02-d8cc51082abc {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '9741b187-d8c2-4e6a-bd02-d8cc51082abc', 'user_message_uuids': ['9741b187-d8c2-4e6a-bd02-d8cc51082abc'], 'resume_failed': None, 'session_id': '69cd9fbb-538a-45f3-8dad-e324b265c334', 'result': 'KESTREL-5'}
B exit 0
B buckets: ['-NDLIVE-w-c4-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment--another-long-path-segment-another-long-path-segment-an-jo5zmm']
B2 (wrong hash suffix -0000000) u3=33a3af95-095f-4931-a0e6-5d9a82a94a02 {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': '33a3af95-095f-4931-a0e6-5d9a82a94a02', 'user_message_uuids': ['33a3af95-095f-4931-a0e6-5d9a82a94a02'], 'resume_failed': None, 'session_id': '69cd9fbb-538a-45f3-8dad-e324b265c334', 'result': 'KESTREL-5'}
B2 exit 0
B2 buckets: ['-NDLIVE-w-c4-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment--another-long-path-segment-another-long-path-segment-an-0000000', '-NDLIVE-w-c4-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment-long-path-segment--another-long-path-segment-another-long-path-segment-an-jo5zmm']
```
