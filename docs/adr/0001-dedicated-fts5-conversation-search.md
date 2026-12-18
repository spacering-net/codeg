# Dedicated per-turn SQLite FTS5 index for conversation search

Cmd+K conversation search needs fast, cross-folder full-text matching (including CJK substrings) and direct jump-to-message navigation without re-parsing agent transcripts on every keystroke. We store a dedicated per-turn content table (`conversation_search_turn`) paired with an external-content SQLite FTS5 `trigram` virtual table (`conversation_search_fts`) and per-conversation sync state in the main `codeg.db` database, with a parameterized `LIKE` fallback for 1–2 character terms that trigrams cannot index.

## Considered Options

- **On-demand file parsing (no index, as in upstream PR #1051)**: Avoids schema migrations and storage overhead, but scales linearly with transcript count and size, making global cross-folder search slow.
- **Reusing `personal_agent_history_fts`**: Avoids a second FTS5 table, but the personal-agent index is dormant unless a primary personal assistant is configured, chunks heterogeneous sources (`timeline`, `message`, `task`, `session`) into 4,000-char overlapping slices, and couples conversation search lifecycle to personal-agent preferences.
- **Per-conversation row with adaptive scan/FTS mode switching (as in upstream PR #488)**: Reduces row count, but requires maintaining character `block_offsets` to map hits back to turns, introduces two distinct query paths and transactional mode transitions, and breaks `bm25()` under contentless non-full FTS layouts.

## Consequences

- Keeping the index in `codeg.db` allows SQL `JOIN conversation` filtering (`deleted_at`, `kind`, `parent_id`, `folder_id`, `agent_type`) *before* `LIMIT`, preventing folder-scoped recall loss, and makes index tables part of `VACUUM INTO` backups.
- Storing one row per searchable turn (`conversation_id`, `turn_index`, `turn_id`, `role`, truncated text) maps each FTS hit directly to `MessageListView`'s windowed pagination (`loadOlderTurnsThrough`) and merged assistant `sourceTurns` without offset arithmetic.
- Only `User` and `Assistant` `ContentBlock::Text` blocks (capped at 16 KB per turn) are indexed; thinking traces, tool calls/results, images, and system blocks are excluded to bound database growth.
