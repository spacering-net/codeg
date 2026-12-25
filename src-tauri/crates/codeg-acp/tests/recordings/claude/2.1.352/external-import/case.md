# Claude Code 2.1.352 live recording: `external-import`

Recorded 2026-12-21 by P6a against a token gateway (`ANTHROPIC_AUTH_TOKEN` + custom `ANTHROPIC_BASE_URL`, first-party API shape, no rate_limit_event). Model `claude-haiku-5-5` unless argv says otherwise.

## Files

- `wire*.ndjson`: one file per CLI process, `{seq, ts_ms (since that process started), dir: c2a|a2c|stderr, line}`. `wire.ndjson` is the process the case is about; `wire.setup.ndjson` etc. are the other processes.
- `transcript/`: the `projects/` tree (and `file-history/` where relevant) of the config dir(s); `transcript/<label>/` when the case used several config dirs.
- Scrubbed: `/NDLIVE` = the disposable root, `/HOME` = the user's home, gateway host = `gateway.invalid`. Bucket names were scrubbed the same way. Everything else is byte-exact.

## Launches

argv[0] is the darwin-arm64 binary from @anthropic-ai/claude-code-darwin-arm64@2.1.352 (sha256 366bea1a…5148, equals the release manifest).

- `wire.ndjson`: cwd `/NDLIVE/w/l7-project`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`
- `wire.after-approve.ndjson`: cwd `/NDLIVE/w/l7-project`
  - argv: `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --setting-sources user,project,local --model claude-haiku-5-5`
  - env names: `ALL_PROXY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_ARTIFACT`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_CODE_SDK_READS_SESSION_STATE`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS`, `CLAUDE_CONFIG_DIR`, `DISABLE_AUTOUPDATER`, `HOME`, `HTTPS_PROXY`, `HTTP_PROXY`, `LANG`, `NO_PROXY`, `PATH`, `TERM`

Common env values: `CLAUDE_CODE_ENTRYPOINT=codeg`, `CLAUDE_CODE_ARTIFACT=0`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` (except where noted), `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, `CLAUDE_CODE_STARTUP_FAILURE_RESULTS=1`, `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`, `DISABLE_AUTOUPDATER=1`, `CLAUDE_CONFIG_DIR=<home>/config`, `HOME=<home>`. Every launch started from an empty env (no inherited variables). The first c2a frame is always `initialize` with only `appendSystemPrompt` (plus `forwardSubagentText` in `subagent`). Every cwd is a fresh `git init` repo.

## Steps

1. Project CLAUDE.md imports @<outside dir>/secret.md. Launch 1 asks for the password; then update_settings{source:'projectConfig', settings:{hasClaudeMdExternalIncludesApproved:'true'}}.
2. Launch 2 (wire.after-approve.ndjson) asks again.

## What to look at

- Launch 1: no dialog or control request about external includes; the import is not loaded; the model reads the file with Read, which asks via can_use_tool ('Path is outside allowed working directories').
- update_settings answers success; config .claude.json projects[<cwd>] gets hasClaudeMdExternalIncludesApproved:true and hasClaudeMdExternalIncludesWarningShown:true; launch 2 answers from context without tools.

## Driver notes (as observed)

```
first launch: u=e41f9d07-5da1-4b30-a59d-d30aca5b2a21 {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': 'e41f9d07-5da1-4b30-a59d-d30aca5b2a21', 'user_message_uuids': ['e41f9d07-5da1-4b30-a59d-d30aca5b2a21'], 'resume_failed': None, 'session_id': '6ef88687-97bd-4f21-a7be-36cb83665565', 'result': 'ALBATROSS-3'}
CLI->host control requests: ['can_use_tool']
update_settings projectConfig: {"subtype": "success", "request_id": "le9oan3entkqy", "response": {}}
exit 0
.claude.json projects entry: {"allowedTools": [], "mcpContextUris": [], "mcpServers": {}, "enabledMcpjsonServers": [], "disabledMcpjsonServers": [], "hasTrustDialogAccepted": false, "hasClaudeMdExternalIncludesApproved": true, "hasClaudeMdExternalIncludesWarningShown": true}
after approve: u=f214718d-d9f1-40a3-bb70-0a61e233a3de {'subtype': 'success', 'is_error': False, 'terminal_reason': 'completed', 'user_message_uuid': 'f214718d-d9f1-40a3-bb70-0a61e233a3de', 'user_message_uuids': ['f214718d-d9f1-40a3-bb70-0a61e233a3de'], 'resume_failed': None, 'session_id': 'a5f88e90-c854-47d7-9722-fe9c4fcd247b', 'result': 'ALBATROSS-3'}
exit 0
```
