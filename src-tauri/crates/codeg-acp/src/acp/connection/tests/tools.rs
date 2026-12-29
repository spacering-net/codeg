//! Tests of the `tools` area.

use super::*;

#[test]
fn synthesize_edit_single_diff_makes_canonical_edit() {
    let content = vec![diff_content("/a.rs", Some("old line\n"), "new line\n")];
    let json = synthesize_edit_input_from_diffs(&content).expect("one diff -> canonical edit");
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["file_path"], "/a.rs");
    assert_eq!(v["old_string"], "old line\n");
    assert_eq!(v["new_string"], "new line\n");
    // Classifies as "edit" on the frontend via old_string/new_string.
    assert!(v.get("changes").is_none());
}

#[test]
fn synthesize_edit_new_file_uses_write_shape() {
    // codex-acp sends old_text=None for new files. Encode that as a write-
    // shaped input (`{file_path, content}`) so the frontend classifies it as
    // a creation (`inferFromInput` → "write" → `--- /dev/null` diff), not a
    // modification. Edit-shaped keys must be absent, or `inferFromInput`
    // would route it back to "edit".
    let content = vec![diff_content("/new.rs", None, "fn main() {}\n")];
    let json = synthesize_edit_input_from_diffs(&content).unwrap();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["file_path"], "/new.rs");
    assert_eq!(v["content"], "fn main() {}\n");
    assert!(v.get("old_string").is_none());
    assert!(v.get("new_string").is_none());
}

#[test]
fn build_new_file_diff_matches_frontend_write_builder() {
    // Format parity with session-files.ts's `write` diff builder: a
    // `--- /dev/null` header (so `isAddedFileDiff` fires) then every
    // `split("\n")` segment — including the trailing empty one — as a `+`
    // line, with `+1,N` counting those segments.
    assert_eq!(
        build_new_file_diff("src/x.rs", "a\nb\n"),
        "--- /dev/null\n+++ b/src/x.rs\n@@ -0,0 +1,3 @@\n+a\n+b\n+"
    );
}

#[test]
fn synthesize_edit_multi_diff_makes_changes_map() {
    let content = vec![
        diff_content("/a.rs", Some("a-old"), "a-new"),
        diff_content("/b.rs", None, "b-new"),
    ];
    let json = synthesize_edit_input_from_diffs(&content).unwrap();
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    // Object map keyed by path — the shape extractEditChangesPayload reads.
    // /a.rs is an edit → old/new text for the frontend's generateUnifiedDiff.
    assert_eq!(v["changes"]["/a.rs"]["old_text"], "a-old");
    assert_eq!(v["changes"]["/a.rs"]["new_text"], "a-new");
    // /b.rs is a new file (old_text=None) → a ready-made creation diff whose
    // `--- /dev/null` header makes `isAddedFileDiff` classify it as new;
    // it must NOT carry old_text/new_text (that path builds a `--- a/…`
    // modification diff instead).
    let b_diff = v["changes"]["/b.rs"]["diff"]
        .as_str()
        .expect("new-file entry carries a prebuilt diff");
    assert!(b_diff.contains("--- /dev/null"));
    assert!(b_diff.contains("+b-new"));
    assert!(v["changes"]["/b.rs"].get("old_text").is_none());
    assert!(v["changes"]["/b.rs"].get("new_text").is_none());
}

#[test]
fn synthesize_edit_returns_none_without_diff() {
    // No Diff block -> None, so callers keep the agent's own raw_input.
    assert!(synthesize_edit_input_from_diffs(&[]).is_none());
}

#[test]
fn synthesize_edit_combines_the_hunks_of_one_file() {
    // codex-acp 2.0.0 without a patch sends ONE block per hunk; claude
    // sends one per `structuredPatch` hunk after a multi-site Edit. Keyed
    // by path, every hunk but the last used to vanish.
    let content = vec![
        diff_content("/a.rs", Some("fn a() {\n    1\n}\n"), "fn a() {\n    2\n}\n"),
        diff_content("/a.rs", Some("fn z() {\n    1\n}"), "fn z() {\n    3\n}"),
    ];
    let v: serde_json::Value =
        serde_json::from_str(&synthesize_edit_input_from_diffs(&content).unwrap()).unwrap();
    assert_eq!(v["file_path"], "/a.rs");
    assert_eq!(
        v["old_string"],
        format!("fn a() {{\n    1\n}}\n{HUNK_SEPARATOR}\nfn z() {{\n    1\n}}")
    );
    assert_eq!(
        v["new_string"],
        format!("fn a() {{\n    2\n}}\n{HUNK_SEPARATOR}\nfn z() {{\n    3\n}}")
    );

    // Across several files, each file's hunks combine in its own entry.
    let content = vec![
        diff_content("/a.rs", Some("a1"), "A1"),
        diff_content("/b.rs", Some("b1"), "B1"),
        diff_content("/a.rs", Some("a2"), "A2"),
    ];
    let v: serde_json::Value =
        serde_json::from_str(&synthesize_edit_input_from_diffs(&content).unwrap()).unwrap();
    assert_eq!(v["changes"]["/a.rs"]["old_text"], format!("a1\n{HUNK_SEPARATOR}\na2"));
    assert_eq!(v["changes"]["/a.rs"]["new_text"], format!("A1\n{HUNK_SEPARATOR}\nA2"));
    assert_eq!(v["changes"]["/b.rs"]["old_text"], "b1");
}

#[test]
fn a_git_patch_keeps_added_deleted_and_renamed_headers() {
    let added = normalize_git_patch(
        "diff --git a/workspace/new.txt b/workspace/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/workspace/new.txt\n@@ -0,0 +1,2 @@\n+hello\n+world\n",
        "/workspace/new.txt",
    )
    .unwrap();
    assert_eq!(
        added,
        "new file mode 100644\n--- /dev/null\n+++ b//workspace/new.txt\n@@ -0,0 +1,2 @@\n+hello\n+world\n"
    );
    let deleted = normalize_git_patch(
        "diff --git a/workspace/old.txt b/workspace/old.txt\ndeleted file mode 100644\n--- a/workspace/old.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n",
        "/workspace/old.txt",
    )
    .unwrap();
    assert!(deleted.starts_with("deleted file mode 100644\n--- a//workspace/old.txt\n+++ /dev/null\n"));
    let renamed = normalize_git_patch(
        "diff --git a/workspace/before.ts b/workspace/after.ts\nrename from workspace/before.ts\nrename to workspace/after.ts\n--- a/workspace/before.ts\n+++ b/workspace/after.ts\n@@ -1 +1 @@\n-x\n+y\n",
        "/workspace/after.ts",
    )
    .unwrap();
    assert_eq!(
        renamed,
        "rename from /workspace/before.ts\nrename to /workspace/after.ts\n--- a//workspace/before.ts\n+++ b//workspace/after.ts\n@@ -1 +1 @@\n-x\n+y\n"
    );
    // A removed line that happens to start with `-- ` is content, not a
    // header, once the first hunk has begun.
    let tricky = normalize_git_patch(
        "--- a/w/f\n+++ b/w/f\n@@ -1 +1 @@\n--- not a header\n+++ nor this\n",
        "/w/f",
    )
    .unwrap();
    assert!(tricky.ends_with("@@ -1 +1 @@\n--- not a header\n+++ nor this\n"));
    // Windows: codex writes the drive path without a leading slash.
    assert_eq!(patch_header_path("a/C:/work/App.ts"), "C:/work/App.ts");
    assert_eq!(patch_header_path("\"a/w/with \\\"q\\\".ts\""), "/w/with \"q\".ts");
    assert_eq!(patch_header_path("b/w/has space.ts\t"), "/w/has space.ts");
    // Git's C quoting of a control character, and of a raw byte in octal.
    // A backslash is `\\`, a tab `\t`, a raw byte `\NNN` octal.
    assert_eq!(patch_header_path("\"a/w/back\\\\slash.ts\""), "/w/back\\slash.ts");
    assert_eq!(patch_header_path("\"a/w/tab\\there.ts\""), "/w/tab\there.ts");
    assert_eq!(patch_header_path("\"a/w/bell\\007.ts\""), "/w/bell\u{7}.ts");
    // No hunk, no patch.
    assert!(normalize_git_patch("--- a/w/f\n+++ b/w/f\n", "/w/f").is_none());
}

#[test]
fn a_git_patch_keeps_the_carriage_returns_of_its_hunks() {
    // "The patch keeps the provider bytes, including a carriage return."
    let normalized = normalize_git_patch(
        "diff --git a/w/f.txt b/w/f.txt\r\n--- a/w/f.txt\r\n+++ b/w/f.txt\r\n@@ -1 +1 @@\r\n-old\r\n+new\r\n",
        "/w/f.txt",
    )
    .unwrap();
    assert_eq!(
        normalized,
        "--- a//w/f.txt\n+++ b//w/f.txt\n@@ -1 +1 @@\r\n-old\r\n+new\r\n"
    );
    // Without a final newline, none is invented.
    assert_eq!(
        normalize_git_patch("--- a/w/f\n+++ b/w/f\n@@ -1 +1 @@\n-a\n+b", "/w/f").unwrap(),
        "--- a//w/f\n+++ b//w/f\n@@ -1 +1 @@\n-a\n+b"
    );
}

#[test]
fn an_unusable_patch_block_is_shown_as_nothing_not_as_an_empty_file() {
    // The contract: a receiver that rejects the patch "must show the
    // change as unavailable" — the `oldText: null` / `newText: ""`
    // placeholders must never read as a freshly created empty file.
    for bad in [
        serde_json::json!({"version": 2, "format": "git_patch", "text": "@@ -1 +1 @@\n-a\n+b\n"}),
        serde_json::json!({"version": 1, "format": "unified", "text": "@@ -1 +1 @@\n-a\n+b\n"}),
        serde_json::json!({"version": 1, "format": "git_patch", "text": "no hunk"}),
        serde_json::json!({"version": 1, "format": "git_patch"}),
    ] {
        let content = vec![patch_block("/w/f", bad.clone())];
        assert!(
            synthesize_edit_input_from_diffs(&content).is_none(),
            "{bad} must not synthesize an edit"
        );
        assert!(serialize_tool_call_content(&content, true).is_none());
    }
}

#[test]
fn serialize_excludes_diffs_when_hoisted_to_raw_input() {
    let content = vec![diff_content("/a.rs", Some("old"), "new")];
    // Default keeps the diff (unchanged behavior for non-hoisted content).
    assert!(serialize_tool_call_content(&content, true)
        .unwrap()
        .contains("--- /a.rs"));
    // When the edit is hoisted into raw_input, the diff is dropped so it
    // isn't shipped twice and the header stats don't read the full-file blob.
    assert!(serialize_tool_call_content(&content, false).is_none());
}

#[test]
fn a_withheld_channel_is_refused_as_method_not_found() {
    // Every channel codeg stops advertising must also stop being SERVED.
    // Advertisement is a declaration; an agent that calls the method anyway
    // (or a future adapter that ignores client capabilities) would otherwise
    // land the operation back in codeg's unsandboxed process — the bug.
    for method in [
        "fs/read_text_file",
        "fs/write_text_file",
        "terminal/create",
        "terminal/output",
        "terminal/wait_for_exit",
        "terminal/kill",
        "terminal/release",
    ] {
        let error = unadvertised_channel_error(method);
        assert_eq!(error.code, agent_client_protocol::Error::method_not_found().code);
        let text = error.to_string();
        // The knob has to be named: a bare "Method not found" on a channel
        // that worked yesterday reads as a codeg bug, not as a setting.
        assert!(text.contains(method), "{text}");
        assert!(text.contains(HOST_TOOLS_ENV), "{text}");
    }
}

/// OpenCode spells its edit arguments in camelCase on the wire, so the
/// canonical-key lookup found nothing and a live edit's hunks restarted at
/// line 1 — while the same call, reloaded from history, was labelled with
/// the real line (`parsers::opencode` reads it out of `metadata.diff`).
#[test]
fn live_start_line_resolves_opencodes_camel_case_edit_input() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("app.ts");
    std::fs::write(&file, "one\ntwo\nthree\nneedle\nfive\n").expect("write");

    let mut camel = serde_json::json!({
        "filePath": file.to_string_lossy(),
        "oldString": "needle",
        "newString": "haystack",
    });
    assert!(inject_start_line(&mut camel, None));
    assert_eq!(camel["_start_line"], serde_json::json!(4));

    // The canonical spelling every other agent uses is untouched.
    let mut snake = serde_json::json!({
        "file_path": file.to_string_lossy(),
        "old_string": "three",
    });
    assert!(inject_start_line(&mut snake, None));
    assert_eq!(snake["_start_line"], serde_json::json!(3));

    // A string that is not in the file leaves the input alone rather than
    // stamping a wrong number.
    let mut absent = serde_json::json!({
        "filePath": file.to_string_lossy(),
        "oldString": "not-in-the-file",
    });
    assert!(!inject_start_line(&mut absent, None));
    assert!(absent.get("_start_line").is_none());
}

/// A call that shows a terminal is polled for the terminal's output, its
/// `_meta` notwithstanding, and the card holds the placeholder until then.
#[tokio::test]
async fn a_calls_terminal_is_polled_for_its_output() {
    let wire = serde_json::json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call_1",
        "title": "node --version",
        "kind": "execute",
        "status": "pending",
        "content": [{"type": "terminal", "terminalId": "term_1"}],
        "_meta": {"terminal_info": {"terminal_id": "term_1", "cwd": "/w"}},
    });
    let update: SessionUpdate =
        serde_json::from_value(wire.clone()).expect("valid tool_call wire shape");
    let mut tracked = HashMap::new();
    assert!(track_terminal_tool_calls(&update, &mut tracked));
    assert!(tracked.contains_key("call_1"));

    let (content, raw_input, raw_output, _) = pi_emit(
        AgentType::ClaudeCode,
        &mut ToolCallOutputCache::default(),
        &mut CodeBuddyLiveState::default(),
        wire,
    )
    .await;
    assert_eq!(content.as_deref(), Some("[Terminal: term_1]"));
    assert!(raw_input.is_none(), "{raw_input:?}");
    assert!(raw_output.is_none(), "{raw_output:?}");
}

/// gemini ships no `rawInput` (`dialect::gemini`): the call arrives with the
/// input rebuilt from its title, on the opening frame and on the completion
/// that is all a permission-gated call gets, and an edit keeps the input its
/// `Diff` rebuilds. Another agent's frame of the same shape gets none.
#[tokio::test]
async fn a_gemini_call_arrives_with_the_input_its_title_identifies() {
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let (_, raw_input, _, _) = pi_emit(
        AgentType::Gemini,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "g1",
            "title": "pnpm eslint .",
            "kind": "execute",
            "status": "pending",
        }),
    )
    .await;
    assert_eq!(raw_input.as_deref(), Some(r#"{"command":"pnpm eslint ."}"#));

    let (_, raw_input, _, _) = pi_emit(
        AgentType::Gemini,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "g2",
            "title": "src/lib.rs",
            "kind": "read",
            "status": "completed",
            "locations": [{"path": "/repo/src/lib.rs", "line": 42}],
        }),
    )
    .await;
    assert_eq!(
        raw_input.as_deref(),
        Some(r#"{"file_path":"/repo/src/lib.rs","offset":42}"#)
    );

    let (_, raw_input, _, _) = pi_emit(
        AgentType::Gemini,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "g3",
            "title": "Writing to src/main.rs",
            "kind": "edit",
            "status": "pending",
            "content": [{"type": "diff", "path": "/repo/src/main.rs", "oldText": "a\n", "newText": "b\n"}],
        }),
    )
    .await;
    let edit: serde_json::Value = serde_json::from_str(&raw_input.expect("the diff's edit")).unwrap();
    assert_eq!(edit["file_path"], "/repo/src/main.rs");
    assert_eq!(edit["new_string"], "b\n");

    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();
    let (_, raw_input, _, _) = pi_emit(
        AgentType::ClaudeCode,
        &mut cache,
        &mut cb,
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c1",
            "title": "pnpm eslint .",
            "kind": "execute",
            "status": "pending",
        }),
    )
    .await;
    assert_eq!(raw_input, None, "agents that send a real rawInput never get one");
}

// ─── ToolCallOutputCache ────────────────────────────────────────────

#[test]
fn cache_first_update_emits_full_replace() {
    let mut cache = ToolCallOutputCache::default();
    let (payload, append) = cache.consume("t1", "hello world").expect("should emit");
    assert_eq!(payload, "hello world");
    assert!(!append, "first emit must be replacement");
}

#[test]
fn cache_repeated_identical_snapshot_is_noop() {
    let mut cache = ToolCallOutputCache::default();
    cache.consume("t1", "same").unwrap();
    assert!(
        cache.consume("t1", "same").is_none(),
        "identical snapshot must not emit"
    );
}

#[test]
fn cache_prefix_extension_emits_suffix_with_append() {
    let mut cache = ToolCallOutputCache::default();
    cache.consume("t1", "line-1\n").unwrap();
    let (payload, append) = cache
        .consume("t1", "line-1\nline-2\n")
        .expect("should emit");
    assert_eq!(payload, "line-2\n");
    assert!(append, "prefix extension must emit with append=true");
}

#[test]
fn cache_divergent_snapshot_falls_back_to_replace() {
    let mut cache = ToolCallOutputCache::default();
    cache.consume("t1", "hello world").unwrap();
    let (payload, append) = cache.consume("t1", "foo bar baz").expect("should emit");
    assert_eq!(payload, "foo bar baz");
    assert!(!append, "non-extension snapshot must replace");
}

#[test]
fn cache_tracks_extensions_past_cached_tail_boundary() {
    // Regression test for the original bug: when cumulative raw_output
    // exceeds MAX_CACHED_TAIL_BYTES, subsequent extensions must still be
    // detectable by comparing the cached tail against the expected
    // offset in the incoming snapshot.
    let mut cache = ToolCallOutputCache::default();
    // First snapshot: 10 KB of 'a' + unique 4 KB marker at the end.
    let prefix = "a".repeat(10 * 1024);
    let marker = "M".repeat(4 * 1024);
    let first = format!("{prefix}{marker}");
    cache.consume("t1", &first).unwrap();

    // Second snapshot extends first by 16 KB of 'Z'.
    let delta = "Z".repeat(16 * 1024);
    let second = format!("{first}{delta}");
    let (payload, append) = cache.consume("t1", &second).expect("should emit");
    assert!(
        append,
        "extension beyond cached tail must still be detected"
    );
    // The emitted payload should carry the delta (or its tail when
    // truncated at MAX_SINGLE_EMIT_BYTES). For a 16 KB delta that's
    // well below the 64 KB cap, we expect it verbatim.
    assert_eq!(payload, delta);
}

#[test]
fn cache_extension_larger_than_emit_cap_gets_truncated() {
    let mut cache = ToolCallOutputCache::default();
    cache.consume("t1", "seed").unwrap();
    // Build a delta much larger than MAX_SINGLE_EMIT_BYTES.
    let big_delta = "X".repeat(MAX_SINGLE_EMIT_BYTES * 2);
    let second = format!("seed{big_delta}");
    let (payload, append) = cache.consume("t1", &second).expect("should emit");
    assert!(append);
    assert!(
        payload.starts_with(TRUNCATION_MARKER),
        "oversized delta must be prefixed with truncation marker"
    );
    // Payload length: marker + at most MAX_SINGLE_EMIT_BYTES of tail.
    assert!(payload.len() <= TRUNCATION_MARKER.len() + MAX_SINGLE_EMIT_BYTES);
}

#[test]
fn cache_respects_utf8_char_boundary_on_truncation() {
    let mut cache = ToolCallOutputCache::default();
    // Single first-update whose byte length forces truncation at a
    // position that would otherwise fall mid-codepoint. 中 is 3 bytes
    // (E4 B8 AD) and MAX_SINGLE_EMIT_BYTES (65536) is not a multiple
    // of 3, so naïve byte slicing would land mid-char.
    let chinese_block = "中".repeat((MAX_SINGLE_EMIT_BYTES / 3) + 100);
    let (payload, _append) = cache.consume("t1", &chinese_block).expect("should emit");
    // Payload must start with the truncation marker (since size > cap).
    assert!(
        payload.starts_with(TRUNCATION_MARKER),
        "oversized snapshot must be truncated"
    );
    // Body after the marker must be valid UTF-8 consisting only of 中.
    let body = &payload[TRUNCATION_MARKER.len()..];
    assert!(!body.is_empty());
    assert!(
        body.chars().all(|c| c == '中'),
        "truncation boundary must land on a UTF-8 codepoint edge"
    );
}

#[test]
fn cache_final_status_clears_entry() {
    let mut cache = ToolCallOutputCache::default();
    cache.consume("t1", "hello").unwrap();
    assert!(cache.entries.contains_key("t1"));
    cache.remove_if_final("t1", Some("completed"));
    assert!(!cache.entries.contains_key("t1"));

    cache.consume("t2", "x").unwrap();
    cache.remove_if_final("t2", Some("cancelled"));
    assert!(!cache.entries.contains_key("t2"));

    cache.consume("t3", "x").unwrap();
    cache.remove_if_final("t3", Some("in_progress"));
    assert!(
        cache.entries.contains_key("t3"),
        "in-progress status must not clear cache"
    );
}

#[test]
fn cache_enforces_entry_cap_via_fifo_eviction() {
    let mut cache = ToolCallOutputCache::default();
    for i in 0..(MAX_CACHE_ENTRIES + 50) {
        cache.consume(&format!("tool-{i}"), "body").unwrap();
    }
    assert_eq!(cache.entries.len(), MAX_CACHE_ENTRIES);
    // Oldest entries should have been evicted; newest must still exist.
    assert!(!cache.entries.contains_key("tool-0"));
    assert!(cache
        .entries
        .contains_key(&format!("tool-{}", MAX_CACHE_ENTRIES + 49)));
}

#[test]
fn cache_seed_always_replaces_and_caches() {
    let mut cache = ToolCallOutputCache::default();
    cache.consume("t1", "stale").unwrap();
    // A hypothetical replay would send another ToolCall for the same
    // id — seed() must install the new snapshot without trying to
    // diff against the stale prior entry.
    let payload = cache.seed("t1", "fresh").expect("seed emits");
    assert_eq!(payload, "fresh");
    // Next consume should diff against "fresh", not "stale".
    let (p2, append) = cache.consume("t1", "fresh+more").expect("emit");
    assert!(append, "should detect extension of freshly seeded entry");
    assert_eq!(p2, "+more");
}

// ─── trim_partial_ansi_tail ─────────────────────────────────────────

#[test]
fn ansi_trim_leaves_pure_text_unchanged() {
    assert_eq!(trim_partial_ansi_tail("plain text"), "plain text");
}

#[test]
fn ansi_trim_keeps_completed_sequences() {
    let s = "\x1b[31mRED\x1b[0m done";
    assert_eq!(trim_partial_ansi_tail(s), s);
}

#[test]
fn ansi_trim_cuts_unterminated_trailing_sequence() {
    let s = "hello \x1b[31";
    assert_eq!(trim_partial_ansi_tail(s), "hello ");
}

#[test]
fn ansi_trim_handles_bare_escape_at_end() {
    let s = "hello\x1b";
    assert_eq!(trim_partial_ansi_tail(s), "hello");
}

// ─── truncate_tail_at_char_boundary ─────────────────────────────────

#[test]
fn truncate_under_cap_returns_as_is() {
    assert_eq!(truncate_tail_at_char_boundary("abc", 10), "abc");
}

#[test]
fn truncate_returns_tail_on_overflow() {
    assert_eq!(truncate_tail_at_char_boundary("abcdef", 3), "def");
}

#[test]
fn truncate_respects_multibyte_utf8_boundary() {
    // "中中中" is 9 bytes; asking for 4 bytes would land mid-char.
    let s = "中中中";
    let out = truncate_tail_at_char_boundary(s, 4);
    // Must be valid UTF-8 (indexing an invalid boundary would have
    // panicked at slicing time).
    assert!(out.chars().all(|c| c == '中'));
    assert!(out.len() <= 6); // at most 2 chars (6 bytes)
}

#[test]
fn subagent_gates_on_supported_agent_types() {
    // OpenCode and CodeBuddy both rewrite a `subagent_type`-bearing call to
    // the Agent card; other agents stay excluded so a generic `subagent_type`
    // field never triggers a cross-agent collision.
    let input = Some(r#"{"subagent_type":"x"}"#.to_string());
    assert!(is_subagent_invocation(AgentType::OpenCode, &input));
    assert!(is_subagent_invocation(AgentType::CodeBuddy, &input));
    assert!(!is_subagent_invocation(AgentType::ClaudeCode, &input));
    assert!(!is_subagent_invocation(AgentType::Codex, &input));
}

#[test]
fn subagent_rejects_empty_or_non_string_subagent_type() {
    for raw in [
        r#"{"subagent_type":""}"#,
        r#"{"subagent_type":null}"#,
        r#"{"subagent_type":42}"#,
        r#"{"subagent_type":["a"]}"#,
    ] {
        assert!(
            !is_subagent_invocation(AgentType::OpenCode, &Some(raw.to_string())),
            "expected false for raw_input={raw}"
        );
    }
}

#[test]
fn subagent_rejects_none_malformed_or_non_object_root() {
    assert!(!is_subagent_invocation(AgentType::OpenCode, &None));
    for raw in [
        "not json",
        "{}",
        r#""string""#,
        "[1,2,3]",
        // Substring guard short-circuits this before JSON parsing;
        // verify both code paths agree on the result.
        "12345",
        // Field name present as substring but not as object key — the
        // substring guard lets this through but JSON parsing rejects
        // it (the value is a number, not an object with that key).
        r#"{"note":"contains the word subagent_type as text"}"#,
    ] {
        assert!(
            !is_subagent_invocation(AgentType::OpenCode, &Some(raw.to_string())),
            "expected false for raw_input={raw}"
        );
    }
}

#[test]
fn subagent_rejects_when_subagent_type_appears_only_as_value() {
    // The cheap substring guard lets this through (the bytes
    // "subagent_type" appear in the JSON text), but JSON parsing
    // correctly finds no top-level `subagent_type` key, so the helper
    // returns false. Regression guard against any future "optimisation"
    // that conflates the substring check with the field check.
    let input = Some(r#"{"description":"use subagent_type=foo"}"#.to_string());
    assert!(!is_subagent_invocation(
        AgentType::OpenCode,
        &input
    ));
}

#[test]
fn subagent_detects_when_raw_input_has_other_fields_ahead_of_subagent_type() {
    // Mirrors the OpenCode wire shape `{description, prompt, subagent_type}`
    // — the field order in JSON doesn't matter, but exercise a realistic
    // payload (with non-trivial sizes) end-to-end.
    let input = Some(
        r#"{"description":"Explore project structure","prompt":"Look at the repo layout and summarise the stack.","subagent_type":"general-purpose"}"#
            .to_string(),
    );
    assert!(is_subagent_invocation(AgentType::OpenCode, &input));
}

// ─── resolve_rewritten_title (title state across updates) ────────────

#[test]
fn rewritten_title_persists_across_status_only_updates() {
    let mut overrides: HashMap<String, String> = HashMap::new();
    let subagent = Some(
        r#"{"description":"Run pnpm build","subagent_type":"general-purpose"}"#.to_string(),
    );
    // Initial event carrying the subagent marker → "agent", recorded.
    assert_eq!(
        resolve_rewritten_title(AgentType::CodeBuddy, &subagent, "tc1", false, false, &mut overrides)
            .as_deref(),
        Some("agent")
    );
    // The bug: a later status-only update lost the marker (raw_input None).
    // The override must be RE-ASSERTED, not downgraded to the event's title.
    assert_eq!(
        resolve_rewritten_title(AgentType::CodeBuddy, &None, "tc1", true, false, &mut overrides)
            .as_deref(),
        Some("agent"),
        "a status-only update must not downgrade the Agent card mid-stream"
    );
    // Even an update whose raw_input looks like a different tool keeps it.
    let bash = Some(r#"{"command":"ls"}"#.to_string());
    assert_eq!(
        resolve_rewritten_title(AgentType::CodeBuddy, &bash, "tc1", true, false, &mut overrides)
            .as_deref(),
        Some("agent")
    );
    // A never-classified tool call returns None → caller uses its own title.
    assert_eq!(
        resolve_rewritten_title(AgentType::CodeBuddy, &None, "tc2", true, false, &mut overrides),
        None
    );
    // A title a dialect recorded (CodeBuddy's deferred inner MCP name) is
    // re-asserted on a bare update.
    overrides.insert(
        "tc3".to_string(),
        "mcp__codeg-mcp__delegate_to_agent".to_string(),
    );
    assert_eq!(
        resolve_rewritten_title(AgentType::CodeBuddy, &None, "tc3", true, false, &mut overrides)
            .as_deref(),
        Some("mcp__codeg-mcp__delegate_to_agent")
    );
    // Non-CodeBuddy agent with no prior classification: never rewritten.
    assert_eq!(
        resolve_rewritten_title(AgentType::OpenCode, &None, "tc9", true, false, &mut overrides),
        None
    );
}

#[test]
fn rewritten_title_fires_on_meta_before_raw_input() {
    let mut overrides: HashMap<String, String> = HashMap::new();
    // Frame 1: `raw_input` has NO `subagent_type` yet, but `_meta` already
    // marks it (the early, reliable signal). Title must already be "agent".
    assert_eq!(
        resolve_rewritten_title(AgentType::CodeBuddy, &None, "tc1", false, true, &mut overrides)
            .as_deref(),
        Some("agent")
    );
    // Later sparse frames carry NEITHER signal — the override is re-asserted,
    // so the pill never flickers back to a generic tool mid-stream.
    assert_eq!(
        resolve_rewritten_title(AgentType::CodeBuddy, &None, "tc1", true, false, &mut overrides)
            .as_deref(),
        Some("agent"),
        "meta-classified Agent pill must stay 'agent' across signal-less frames"
    );
}

#[test]
fn terminals_get_the_git_helper_and_the_connection_id_but_no_secrets() {
    let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
    let caller = crate::cli_run::CLI_CALLER_ENV;
    let runtime_env = BTreeMap::from([
        pair("GIT_CONFIG_COUNT", "1"),
        pair("GIT_CONFIG_KEY_0", "credential.helper"),
        pair("ANTHROPIC_API_KEY", "sk-secret"),
        pair(caller, "conn-7"),
    ]);
    assert_eq!(
        terminal_env_from_runtime(&runtime_env),
        BTreeMap::from([
            pair("GIT_CONFIG_COUNT", "1"),
            pair("GIT_CONFIG_KEY_0", "credential.helper"),
            pair(caller, "conn-7"),
        ])
    );
}
