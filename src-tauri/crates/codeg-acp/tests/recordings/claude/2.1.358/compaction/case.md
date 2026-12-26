# Claude Code 2.1.358 live recording: `compaction`

Recorded 2026-12-24 by V1 against a token gateway, model `claude-haiku-5-5`, launched as the driver launches it. 2.1.352's recordings have no compaction.

## Files

- `wire.ndjson`: one stretch of a process, `{seq, ts_ms, dir: c2a|a2c, line}`: from the `/compact` prompt to the first answer to a rewind (seq 37 to 52). What came before were plain one-word turns.
- Scrubbed: `/NDLIVE` = the disposable root. Everything else is as it was.

## What to look at

- The order of a compaction that worked: `status: "compacting"`, `status: null` with `compact_result: "success"`, `system/init`, `compact_boundary`, the summary as a synthetic `user` frame, the command's output and the command as replays, a `result` with `num_turns: 0`.
- `compact_boundary` names what it kept (`preserved_messages`): the last reply. The transcript has the same in camelCase (`compactMetadata.preservedMessages.allUuids`).
- `rewind_conversation` to a prompt from before the compaction: `rewound: false`, `reason: "stale_target"`. `allow_target_behind_compaction` and `allow_summarized_target` change nothing. After a resume the reason is `target_not_found`, and `--resume-session-at` with an entry from before the compaction ends with `No message found with message.uuid of: …`, exit code 1. `--fork-session` with the same entry works.
