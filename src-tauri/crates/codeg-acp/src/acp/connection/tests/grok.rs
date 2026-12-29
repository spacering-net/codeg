//! Grok tests.

use super::*;
use crate::acp::dialect::grok::ext::{
    grok_workflow_state, map_grok_ext_notification, map_grok_subagent_notification,
    IMAGE_DROPPED_ERROR_CODE,
};
use crate::acp::dialect::grok::launch::apply_grok_env_policy;
use crate::acp::dialect::grok::memory::{track_grok_spawn_call, GrokMemory};
use crate::acp::dialect::grok::prompt::{grok_decodes_image_mime, normalize_grok_image_blocks};
use crate::acp::dialect::grok::selectors::{GROK_EFFORT_OPTION_ID, GROK_MODEL_OPTION_ID};
use crate::acp::dialect::grok::tools::{
    grok_live_tool_output, grok_mcp_output_text, unwrap_grok_use_tool,
};
use crate::acp::dialect::{dialect_for, DialectState};
use crate::acp::session_state::Transcript;

#[test]
fn grok_ask_ext_request_routes_and_parses_captured_wire_shape() {
    use agent_client_protocol::JsonRpcMessage;
    // Routing: the derive matches ONLY the underscore-prefixed ext method
    // (the runtime routes typed handlers on the raw wire method — verified against
    // grok 0.2.101, where the missing underscore made codeg answer "unhandled"
    // and grok fall back to inert rendering).
    assert!(GrokAskUserQuestionRequest::matches_method(
        "_x.ai/ask_user_question"
    ));
    assert!(!GrokAskUserQuestionRequest::matches_method(
        "x.ai/ask_user_question"
    ));
    assert!(!GrokAskUserQuestionRequest::matches_method("session/prompt"));

    // The exact params grok sends (captured from a real 0.2.101 run): the
    // transparent newtype must deserialize them and the raw object must parse
    // into register-valid specs.
    let params = serde_json::json!({
        "sessionId": "019f70eb-32e5-7692-ae92-86fb6cb916a5",
        "toolCallId": "call-1af86ae7-ed54-440e-a983-2c5d22aa6682-0",
        "questions": [{
            "question": "What is your favorite color?",
            "options": [
                { "label": "Red", "description": "Red" },
                { "label": "Green", "description": "Green" },
                { "label": "Blue", "description": "Blue" }
            ],
            "multiSelect": false
        }],
        "mode": "default"
    });
    let req: GrokAskUserQuestionRequest = serde_json::from_value(params).unwrap();
    let specs = crate::acp::question::parse_grok_ext_questions(&req.0).unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].question, "What is your favorite color?");
    assert_eq!(specs[0].options.len(), 3);
    assert!(!specs[0].multi_select);
    crate::acp::question::validate_specs(&specs).unwrap();
}

#[test]
fn grok_env_policy_clears_inherited_key_only_in_subscription() {
    let sub: BTreeMap<String, String> =
        [("GROK_AUTH_MODE".to_string(), "subscription".to_string())].into();

    // Subscription with no configured key → inject empty (⇒ spawn strips the
    // inherited XAI_API_KEY so `grok login` is used).
    let mut merged = vec![("PATH".to_string(), "/usr/bin".to_string())];
    apply_grok_env_policy(&mut merged, &sub);
    assert!(merged.iter().any(|(k, v)| k == "XAI_API_KEY" && v.is_empty()));

    // A configured key is preserved even in subscription mode (explicit wins).
    let mut with_key = vec![("XAI_API_KEY".to_string(), "xai-abc".to_string())];
    apply_grok_env_policy(&mut with_key, &sub);
    assert!(with_key
        .iter()
        .any(|(k, v)| k == "XAI_API_KEY" && v == "xai-abc"));

    // api_key mode and legacy/no-mode rows are left untouched.
    for mode in [Some("api_key"), None] {
        let rt: BTreeMap<String, String> = mode
            .map(|m| [("GROK_AUTH_MODE".to_string(), m.to_string())].into())
            .unwrap_or_default();
        let mut env = vec![("PATH".to_string(), "/usr/bin".to_string())];
        apply_grok_env_policy(&mut env, &rt);
        assert!(!env.iter().any(|(k, _)| k == "XAI_API_KEY"));
    }
}

/// The five `_x.ai/session/setup` frames grok 1.0.40 emits BEFORE the
/// session id exists, captured verbatim off `grok agent stdio` during
/// `session/new`. Each carries `"sessionId": null`, which is what killed the
/// connection in #794 — the runtime treats the present-but-null field as
/// session-bound, and `sacp` 11 then failed to parse it into a `SessionId`.
#[test]
fn null_session_id_is_recognized_on_grok_setup_frames() {
    for phase in [
        "auth",
        "resolve_workspace",
        "folder_trust",
        "plugin_registry",
        "mcp_merge",
    ] {
        let raw = UntypedMessage::new(
            "_x.ai/session/setup",
            serde_json::json!({
                "method": "session/new",
                "phase": phase,
                "sessionId": serde_json::Value::Null
            }),
        )
        .unwrap();
        assert!(
            has_null_session_id(&raw),
            "phase {phase} should be recognized as a null sessionId"
        );
    }
}

/// The exact `_x.ai/session_notification` envelope captured from grok 0.2.111
/// running `/compact` — `auto_compact_completed` under `params.update`, with
/// the token delta and an `_meta.eventId`.
#[test]
fn map_grok_ext_notification_maps_auto_compact_completed() {
    let raw = UntypedMessage::new(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionId": "019f9475-c67f-7390-9ee5-a09d29986a6c",
            "update": {
                "sessionUpdate": "auto_compact_completed",
                "tokens_before": 45389,
                "tokens_after": 16486,
                "summary_preview": null
            },
            "_meta": {
                "eventId": "019f9475-c67f-7390-9ee5-a09d29986a6c-4",
                "agentTimestampMs": 1784902203750u64
            }
        }),
    )
    .unwrap();

    let event = map_grok_ext_notification(&raw_of(&raw))
        .expect("auto_compact_completed should map to a compaction card");
    match event {
        AcpEvent::ToolCall {
            tool_call_id,
            status,
            meta,
            ..
        } => {
            assert_eq!(tool_call_id, "019f9475-c67f-7390-9ee5-a09d29986a6c-4");
            assert_eq!(status, "completed");
            let meta = meta.expect("compaction card needs meta");
            assert_eq!(meta.get("contextCompaction").and_then(|v| v.as_bool()), Some(true));
            assert_eq!(meta.get("tokensBefore").and_then(|v| v.as_u64()), Some(45389));
            assert_eq!(meta.get("tokensAfter").and_then(|v| v.as_u64()), Some(16486));
        }
        other => panic!("expected ToolCall, got {other:?}"),
    }
}

/// The same variant may arrive on the sibling `_x.ai/session/update` method.
#[test]
fn map_grok_ext_notification_handles_session_update_method() {
    let raw = UntypedMessage::new(
        "_x.ai/session/update",
        serde_json::json!({
            "sessionId": "s",
            "update": { "sessionUpdate": "auto_compact_completed", "tokens_before": 100, "tokens_after": 100 }
        }),
    )
    .unwrap();
    // No `_meta.eventId` → a generated id, but it must still map.
    assert!(matches!(
        map_grok_ext_notification(&raw_of(&raw)),
        Some(AcpEvent::ToolCall { .. })
    ));
}

#[test]
fn map_grok_ext_notification_image_dropped_surfaces_error() {
    let raw = UntypedMessage::new(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionId": "s",
            "update": {
                "sessionUpdate": "image_dropped",
                "notes": [
                    "Image 1 was dropped before send: too small (1×1); images must be at least 8×8 pixels."
                ]
            }
        }),
    )
    .unwrap();
    match map_grok_ext_notification(&raw_of(&raw)) {
        Some(AcpEvent::Error {
            message,
            terminal,
            code,
            ..
        }) => {
            // The stable code is what lets the frontend treat this as the
            // answer to a click (the user just attached this image) rather
            // than as the session's standing error.
            assert_eq!(code.as_deref(), Some(IMAGE_DROPPED_ERROR_CODE));
            assert!(
                message.contains("too small"),
                "error should carry grok's drop reason; got: {message}"
            );
            // grok's note already opens with "Image 1 was dropped before
            // send"; a prefix here would stutter it back at the user.
            assert!(
                message.starts_with("Image 1 was dropped"),
                "grok's own sentence must be shown verbatim; got: {message}"
            );
            assert!(!terminal, "a dropped image must not kill the connection");
        }
        other => panic!("expected non-terminal Error, got {other:?}"),
    }
}

/// Without `notes` there is no sentence to show, so the fallback has to
/// supply the subject itself.
#[test]
fn map_grok_ext_notification_image_dropped_without_notes_still_names_the_subject() {
    let raw = UntypedMessage::new(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionId": "s",
            "update": { "sessionUpdate": "image_dropped", "reason": "decode failed" }
        }),
    )
    .unwrap();
    match map_grok_ext_notification(&raw_of(&raw)) {
        Some(AcpEvent::Error { message, .. }) => {
            assert_eq!(message, "Image dropped: decode failed");
        }
        other => panic!("expected Error, got {other:?}"),
    }

    let bare = UntypedMessage::new(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionId": "s",
            "update": { "sessionUpdate": "image_dropped", "notes": [] }
        }),
    )
    .unwrap();
    match map_grok_ext_notification(&raw_of(&bare)) {
        Some(AcpEvent::Error { message, .. }) => {
            assert!(
                message.to_lowercase().contains("image"),
                "a note-less drop must still say what happened; got: {message}"
            );
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn normalize_grok_image_blocks_lifts_decodable_image_blobs_only() {
    let blocks = vec![
        PromptInputBlock::Text {
            text: "see this".into(),
        },
        PromptInputBlock::Resource {
            uri: "clipboard://shot.png-abc".into(),
            mime_type: Some("image/png".into()),
            text: None,
            blob: Some("aGk=".into()),
        },
        PromptInputBlock::Resource {
            uri: "clipboard://notes.md".into(),
            mime_type: Some("text/markdown".into()),
            text: Some("hi".into()),
            blob: None,
        },
        PromptInputBlock::Image {
            data: "already".into(),
            mime_type: "image/jpeg".into(),
            uri: None,
        },
    ];
    let out = normalize_grok_image_blocks(blocks);
    assert!(matches!(&out[0], PromptInputBlock::Text { text } if text == "see this"));
    assert!(
        matches!(
            &out[1],
            PromptInputBlock::Image { data, mime_type, uri: Some(u) }
                if data == "aGk="
                    && mime_type == "image/png"
                    && u == "clipboard://shot.png-abc"
        ),
        "{:?}",
        out[1]
    );
    assert!(matches!(
        &out[2],
        PromptInputBlock::Resource {
            mime_type: Some(m),
            ..
        } if m == "text/markdown"
    ));
    assert!(matches!(
        &out[3],
        PromptInputBlock::Image { data, .. } if data == "already"
    ));
}

/// grok's validator rejects `image/svg+xml` outright ("unsupported or
/// unrecognised image format") and the model then sees nothing at all. As a
/// resource blob the same file lands in the session's assets, where the
/// model can read the source — so an undecodable mime must NOT ride the
/// native carriage, whichever producer built the block.
#[test]
fn normalize_grok_image_blocks_demotes_mimes_grok_cannot_decode() {
    let blocks = vec![
        PromptInputBlock::Image {
            data: "PHN2Zy8+".into(),
            mime_type: "image/svg+xml".into(),
            uri: Some("file:///tmp/diagram.svg".into()),
        },
        // Path-less (pasted): the demotion has to invent a stable uri.
        // Upper-cased on purpose — the "is it an image at all" guard and the
        // allow-list must read the same string the same way, or an
        // undecodable format sails through as native.
        PromptInputBlock::Image {
            data: "PHN2Zy8+".into(),
            mime_type: "IMAGE/SVG+XML".into(),
            uri: None,
        },
        // Already on the resource carriage and undecodable — left alone,
        // never promoted.
        PromptInputBlock::Resource {
            uri: "clipboard://icon.svg".into(),
            mime_type: Some("image/svg+xml".into()),
            text: None,
            blob: Some("PHN2Zy8+".into()),
        },
    ];
    let out = normalize_grok_image_blocks(blocks);
    assert!(
        matches!(
            &out[0],
            PromptInputBlock::Resource { uri, mime_type: Some(m), text: None, blob: Some(b) }
                if uri == "file:///tmp/diagram.svg"
                    && m == "image/svg+xml"
                    && b == "PHN2Zy8+"
        ),
        "{:?}",
        out[0]
    );
    assert!(
        matches!(
            &out[1],
            PromptInputBlock::Resource { uri, blob: Some(b), .. }
                if uri == "clipboard://grok-image-1" && b == "PHN2Zy8+"
        ),
        "{:?}",
        out[1]
    );
    assert!(
        matches!(
            &out[2],
            PromptInputBlock::Resource { mime_type: Some(m), .. } if m == "image/svg+xml"
        ),
        "{:?}",
        out[2]
    );
}

/// The allow-list is the boundary between the two carriages, so pin it:
/// grok's own raster set in, everything else out.
#[test]
fn grok_decodes_image_mime_covers_groks_raster_set_only() {
    for mime in [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/bmp",
        "image/tiff",
        "IMAGE/PNG",
    ] {
        assert!(grok_decodes_image_mime(mime), "{mime} should be decodable");
    }
    for mime in [
        "image/svg+xml",
        "image/avif",
        "image/heic",
        "image/x-icon",
        "text/markdown",
        "",
    ] {
        assert!(
            !grok_decodes_image_mime(mime),
            "{mime} must keep the resource carriage"
        );
    }
}

/// A failed auto-compaction renders the shared compaction card in its
/// failed state — where every other compaction outcome shows — not a
/// session error under the composer.
#[test]
fn map_grok_ext_notification_auto_compact_failed_renders_failed_compaction_card() {
    let raw = UntypedMessage::new(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionId": "s",
            "update": { "sessionUpdate": "auto_compact_failed", "reason": " API error (status 503) " },
            "_meta": { "eventId": "ev-compact-failed" }
        }),
    )
    .unwrap();
    match map_grok_ext_notification(&raw_of(&raw)) {
        Some(AcpEvent::ToolCall {
            tool_call_id,
            status,
            meta,
            ..
        }) => {
            assert_eq!(tool_call_id, "ev-compact-failed");
            assert_eq!(status, "failed");
            assert_eq!(
                meta,
                Some(serde_json::json!({
                    "contextCompaction": { "version": 1, "error": "API error (status 503)" }
                }))
            );
        }
        other => panic!("expected a failed compaction card, got {other:?}"),
    }

    // No reason: still a failed card, just without hover text.
    let bare = UntypedMessage::new(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionId": "s",
            "update": { "sessionUpdate": "auto_compact_failed", "reason": "  " }
        }),
    )
    .unwrap();
    match map_grok_ext_notification(&raw_of(&bare)) {
        Some(AcpEvent::ToolCall { status, meta, .. }) => {
            assert_eq!(status, "failed");
            assert_eq!(
                meta,
                Some(serde_json::json!({ "contextCompaction": { "version": 1 } }))
            );
        }
        other => panic!("expected a failed compaction card, got {other:?}"),
    }
}

#[test]
fn map_grok_ext_notification_is_grok_gated_and_scoped() {
    let compact = serde_json::json!({
        "sessionId": "s",
        "update": { "sessionUpdate": "auto_compact_completed", "tokens_before": 1, "tokens_after": 1 }
    });
    // Non-grok agent: ignored even for the same payload.
    let raw = UntypedMessage::new("_x.ai/session_notification", compact.clone()).unwrap();
    assert!(dialect_for(AgentType::Codex)
        .ext_notification(&raw_of(&raw), false, &mut DialectState::default())
        .is_none());

    // Turn-level state is intentionally left to the prompt-response path.
    let turn = UntypedMessage::new(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionId": "s",
            "update": { "sessionUpdate": "turn_completed", "stop_reason": "error", "agent_result": "boom" }
        }),
    )
    .unwrap();
    assert!(map_grok_ext_notification(&raw_of(&turn)).is_none());

    // Unrelated method: ignored.
    let other = UntypedMessage::new("session/update", compact).unwrap();
    assert!(map_grok_ext_notification(&raw_of(&other)).is_none());
}

#[test]
fn track_grok_spawn_call_pairs_dedupes_and_drops_failed() {
    let mut cb = GrokMemory::default();
    // Announce (pending) — re-announce on a later frame must not re-queue.
    track_grok_spawn_call(&mut cb, true, Some("pending"), "call-1", &None);
    track_grok_spawn_call(&mut cb, true, None, "call-1", &None);
    assert_eq!(cb.pending_spawn_ids.len(), 1);
    // A status-only update WITHOUT the meta marker still tracks a seen id.
    track_grok_spawn_call(&mut cb, false, Some("completed"), "call-1", &None);
    assert!(cb.settled_spawn_ids.contains("call-1"));
    // A failed spawn leaves the pairing queue so later pairs can't shift.
    track_grok_spawn_call(&mut cb, true, Some("pending"), "call-2", &None);
    track_grok_spawn_call(&mut cb, false, Some("failed"), "call-2", &None);
    assert!(!cb
        .pending_spawn_ids
        .iter()
        .any(|p| p.call_id == "call-2"));
    // A never-seen id (another tool) is entirely ignored.
    track_grok_spawn_call(&mut cb, false, Some("completed"), "call-x", &None);
    assert!(!cb.settled_spawn_ids.contains("call-x"));
}

/// Full background-subagent lifecycle over the stateful mapper: spawned
/// pairs FIFO, progress lands as a meta-only ToolCallUpdate on the paired
/// call, and finished settles over the BackgroundActivity channel with the
/// launch call's id (so the frontend flips its marker card in-memory).
#[test]
fn map_grok_subagent_notification_background_lifecycle() {
    let mut cb = GrokMemory::default();
    track_grok_spawn_call(&mut cb, true, Some("pending"), "call-1", &None);
    // Background: the launch call settles before the pairing arrives.
    track_grok_spawn_call(&mut cb, true, Some("completed"), "call-1", &None);

    let spawned = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_spawned",
        "subagent_id": "sub-1",
        "child_session_id": "sub-1",
        "subagent_type": "explore"
    }));
    // Pairing consumed the pending slot; the already-settled call means a
    // background child is now outstanding (idle-sweep exemption). Passed
    // with turn_active=false: the BackgroundActivity channel is
    // out-of-turn-safe by design and must not be gated.
    match map_grok_subagent_notification(&raw_of(&spawned), false, &mut cb).as_slice() {
        // Out of turn there is no session stamp (it would resurrect a ghost
        // live_message) — only the background report.
        [AcpEvent::BackgroundActivity {
            outstanding,
            outstanding_tasks,
            settled,
            ..
        }] => {
            assert_eq!(*outstanding, 1);
            assert!(settled.is_empty());
            // …and listed: the child by the id its settle will carry,
            // pointing at its launch call.
            assert_eq!(outstanding_tasks.len(), 1);
            assert_eq!(outstanding_tasks[0].task_id, "sub-1");
            assert_eq!(
                outstanding_tasks[0].kind,
                crate::acp::types::BackgroundTaskKind::Agent
            );
            assert_eq!(outstanding_tasks[0].tool_use_id.as_deref(), Some("call-1"));
            assert!(outstanding_tasks[0].started_at_ms > 0);
        }
        other => panic!("expected one BackgroundActivity, got {other:?}"),
    }
    assert!(cb.pending_spawn_ids.is_empty());
    // The child's session id is remembered for the card, whether or not it
    // was emitted this time.
    assert_eq!(
        cb.call_child_session.get("call-1").map(String::as_str),
        Some("sub-1")
    );

    let progress = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_progress",
        "subagent_id": "sub-1",
        "duration_ms": 4200,
        "turn_count": 1,
        "tool_call_count": 7,
        "context_usage_pct": 12.5,
        "tools_used": ["read_file"]
    }));
    // Out-of-turn tick (grok's usual timing for a background child: the
    // launch returns at once and the turn answers): NOT a ToolCallUpdate —
    // after TurnComplete that would resurrect a ghost `live_message` in
    // the SessionState snapshot (the apply arm lazily creates it), while
    // the frontend diverts it out of the transcript anyway — but the
    // out-of-turn-safe BackgroundTaskProgress the frontend patches onto
    // the promoted launch card.
    let assert_background_tick = |events: Vec<AcpEvent>, why: &str| match events.as_slice() {
        [AcpEvent::BackgroundTaskProgress {
            session_id,
            tool_use_id,
            task_id,
            meta,
        }] => {
            assert_eq!(session_id, "sess-1", "{why}");
            assert_eq!(tool_use_id, "call-1", "{why}");
            assert_eq!(task_id, "sub-1", "{why}");
            assert_eq!(
                meta.pointer("/grokSubagentProgress/toolCallCount")
                    .and_then(|v| v.as_u64()),
                Some(7),
                "{why}"
            );
            assert_eq!(
                meta.pointer("/grokSubagentSession/childSessionId")
                    .and_then(|v| v.as_str()),
                Some("sub-1"),
                "{why}"
            );
        }
        other => panic!("{why}: expected one BackgroundTaskProgress, got {other:?}"),
    };
    assert_background_tick(
        map_grok_subagent_notification(&raw_of(&progress), false, &mut cb),
        "a tick outside any turn",
    );
    // Cross-turn tick: the launch turn ended and a LATER turn is Prompting
    // (turn_active=true) — the per-turn eligibility clear must still keep
    // it off the wire-update path, or the old tool id would be appended
    // into the NEW turn's live message as a ghost card.
    let eligibility_backup = cb.progress_eligible.clone();
    cb.progress_eligible.clear();
    assert_background_tick(
        map_grok_subagent_notification(&raw_of(&progress), true, &mut cb),
        "a prior turn's background child ticking during a later turn",
    );
    cb.progress_eligible = eligibility_backup;
    match map_grok_subagent_notification(&raw_of(&progress), true, &mut cb).as_slice() {
        [AcpEvent::ToolCallUpdate {
            tool_call_id,
            status,
            meta,
            ..
        }] => {
            assert_eq!(tool_call_id, "call-1");
            assert_eq!(*status, None, "progress must not touch the status");
            let progress = meta
                .as_ref()
                .and_then(|m| m.get("grokSubagentProgress"))
                .expect("progress meta");
            assert_eq!(progress.get("toolCallCount").and_then(|v| v.as_u64()), Some(7));
            assert_eq!(progress.get("durationMs").and_then(|v| v.as_u64()), Some(4200));
            assert_eq!(
                progress.get("contextUsagePct").and_then(|v| v.as_f64()),
                Some(12.5)
            );
            // Meta is REPLACED on apply, so every tick must re-send the
            // session ids or the "open child session" affordance vanishes
            // the moment the first progress tick lands.
            assert_eq!(
                meta.as_ref()
                    .and_then(|m| m.get("grokSubagentSession"))
                    .and_then(|s| s.get("childSessionId"))
                    .and_then(|v| v.as_str()),
                Some("sub-1")
            );
        }
        other => panic!("expected one ToolCallUpdate, got {other:?}"),
    }

    let finished = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_finished",
        "subagent_id": "sub-1",
        "child_session_id": "sub-1",
        "status": "completed",
        "tool_calls": 7,
        "duration_ms": 63775,
        "output": "## Findings"
    }));
    // The settle is likewise out-of-turn-safe (a background child usually
    // finishes after its launch turn ended).
    match map_grok_subagent_notification(&raw_of(&finished), false, &mut cb).as_slice() {
        [AcpEvent::BackgroundActivity {
            session_id,
            outstanding,
            outstanding_tasks,
            settled,
            ..
        }] => {
            assert_eq!(session_id, "sess-1");
            assert_eq!(*outstanding, 0, "the settled child leaves the count");
            assert!(outstanding_tasks.is_empty(), "…and the list");
            assert_eq!(settled.len(), 1);
            let s = &settled[0];
            assert_eq!(s.task_id, "sub-1");
            assert_eq!(s.status, "completed");
            assert_eq!(s.tool_use_id.as_deref(), Some("call-1"));
            assert_eq!(s.result.as_deref(), Some("## Findings"));
        }
        other => panic!("expected BackgroundActivity, got {other:?}"),
    }
    // Lifecycle over: a duplicate finished no longer routes anywhere.
    assert!(map_grok_subagent_notification(&raw_of(&finished), false, &mut cb)
        .is_empty());
    // Nor does a straggling tick: it must not paint progress back onto a
    // card that has already settled.
    assert!(
        map_grok_subagent_notification(&raw_of(&progress), false, &mut cb).is_empty(),
        "a tick after the finish has no card to update"
    );
}

/// A BLOCKING spawn (call not yet settled when the child finishes) must NOT
/// emit a settle — its own completion frame carries the output; a duplicate
/// marker would double-render it. Non-grok agents never route at all.
#[test]
fn map_grok_subagent_notification_skips_blocking_and_other_agents() {
    let mut cb = GrokMemory::default();
    track_grok_spawn_call(&mut cb, true, Some("pending"), "call-1", &None);
    let spawned = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_spawned",
        "subagent_id": "sub-1"
    }));
    // Blocking: the call is still in_progress at pairing time, so there is
    // no background report — only the session stamp, which is exactly what
    // lets the user open a blocking child's transcript while it runs (its
    // launch call stays output-less until the very end).
    match map_grok_subagent_notification(&raw_of(&spawned), true, &mut cb).as_slice() {
        [AcpEvent::ToolCallUpdate {
            tool_call_id, meta, ..
        }] => {
            assert_eq!(tool_call_id, "call-1");
            // No `child_session_id` on this wire shape → fall back to the
            // subagent id, which is the same value in every capture.
            assert_eq!(
                meta.as_ref()
                    .and_then(|m| m.get("grokSubagentSession"))
                    .and_then(|s| s.get("childSessionId"))
                    .and_then(|v| v.as_str()),
                Some("sub-1")
            );
        }
        other => panic!("expected one ToolCallUpdate, got {other:?}"),
    }
    // A blocking child's tick outside its launch turn (the turn was
    // cancelled under it) has no card to land on: its call never settled
    // into history as a background launch, so nothing is emitted at all.
    let progress = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_progress",
        "subagent_id": "sub-1",
        "duration_ms": 1000,
        "tool_call_count": 1
    }));
    assert!(
        map_grok_subagent_notification(&raw_of(&progress), false, &mut cb).is_empty(),
        "a blocking child's out-of-turn tick is dropped"
    );
    let finished = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_finished",
        "subagent_id": "sub-1",
        "status": "completed",
        "output": "done"
    }));
    assert!(
        map_grok_subagent_notification(&raw_of(&finished), true, &mut cb).is_empty(),
        "blocking spawn settles via its own completion frame"
    );

    // Gating: same payload from a non-grok agent is untouched (and state
    // untouched — the pending queue keeps its entry).
    let mut state2 = DialectState::default();
    track_grok_spawn_call(
        state2.get_or_default::<GrokMemory>(),
        true,
        Some("pending"),
        "call-9",
        &None,
    );
    let spawned2 = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_spawned",
        "subagent_id": "sub-9"
    }));
    assert!(dialect_for(AgentType::Codex)
        .ext_notification(&raw_of(&spawned2), true, &mut state2)
        .is_none());
    assert_eq!(
        state2
            .get::<GrokMemory>()
            .map(|memory| memory.pending_spawn_ids.len()),
        Some(1)
    );
}

/// A traversal-shaped `child_session_id` must not reach the card: the
/// frontend hands that value to `get_conversation`, which resolves a session
/// directory by it, so the live path applies the same `is_safe_subagent_id`
/// gate the history parser (`grok::subagent_stats`) does. The stamp still
/// carries the subagent id — the run is identified, there is just no session
/// offered to open.
#[test]
fn map_grok_subagent_notification_rejects_unsafe_child_session_id() {
    let mut cb = GrokMemory::default();
    track_grok_spawn_call(&mut cb, true, Some("pending"), "call-1", &None);
    let spawned = grok_subagent_notif(serde_json::json!({
        "sessionUpdate": "subagent_spawned",
        "subagent_id": "sub-1",
        "child_session_id": "../../../etc/passwd"
    }));
    match map_grok_subagent_notification(&raw_of(&spawned), true, &mut cb).as_slice() {
        [AcpEvent::ToolCallUpdate { meta, .. }] => {
            let session = meta
                .as_ref()
                .and_then(|m| m.get("grokSubagentSession"))
                .expect("session meta");
            assert_eq!(
                session.get("subagentId").and_then(|v| v.as_str()),
                Some("sub-1")
            );
            assert!(
                session.get("childSessionId").is_none(),
                "a traversal-shaped child id must not reach the viewer"
            );
        }
        other => panic!("expected one ToolCallUpdate, got {other:?}"),
    }
    // Nothing memorized either — a later progress tick has nothing to
    // re-send, so the rejection holds for the whole run.
    assert!(cb.call_child_session.is_empty());
}

/// The turn-loop consults this to keep a compaction-only `/compact` turn
/// from being reclassified as `"empty"` (which re-surfaces a spurious error).
/// It must count exactly the compaction outcomes that emit a card/error.
#[test]
fn grok_ext_notification_is_turn_output_marks_compaction_outcomes() {
    let notif = |variant: &str| {
        Dispatch::Notification(
            UntypedMessage::new(
                "_x.ai/session_notification",
                serde_json::json!({
                    "sessionId": "s",
                    "update": {
                        "sessionUpdate": variant,
                        "tokens_before": 9, "tokens_after": 8, "reason": "x"
                    }
                }),
            )
            .unwrap(),
        )
    };
    // Both compaction outcomes are visible turn output.
    assert!(grok_ext_notification_is_turn_output(&notif("auto_compact_completed"), AgentType::Grok));
    assert!(grok_ext_notification_is_turn_output(&notif("auto_compact_failed"), AgentType::Grok));
    // turn_completed is deliberately left to the prompt-response path — it is
    // NOT counted here (otherwise a genuinely empty turn would be masked).
    assert!(!grok_ext_notification_is_turn_output(&notif("turn_completed"), AgentType::Grok));
    // Never fires for a non-grok agent.
    assert!(!grok_ext_notification_is_turn_output(
        &notif("auto_compact_completed"),
        AgentType::Codex
    ));
}

/// The `session/load` replay drains a PAST session. Every grok ext outcome
/// is skipped there: an alert would report a historical failure as if it
/// were happening now, and a compaction card would linger in the live state
/// as in-flight content (grok's transcript gets its cards from the history
/// parser instead).
#[test]
fn grok_ext_notification_skipped_on_replay_covers_every_mapped_outcome() {
    let notif = |variant: &str| {
        Dispatch::Notification(
            UntypedMessage::new(
                "_x.ai/session_notification",
                serde_json::json!({
                    "sessionId": "s",
                    "update": {
                        "sessionUpdate": variant,
                        "tokens_before": 9, "tokens_after": 8, "reason": "x",
                        "notes": ["Image 1 was dropped before send: too small."]
                    }
                }),
            )
            .unwrap(),
        )
    };
    for variant in ["image_dropped", "auto_compact_completed", "auto_compact_failed"] {
        assert!(
            grok_ext_notification_skipped_on_replay(&notif(variant), AgentType::Grok),
            "{variant} must not replay into the live state"
        );
    }
    // Unmapped variants and non-grok agents are left to the normal path.
    assert!(!grok_ext_notification_skipped_on_replay(
        &notif("turn_completed"),
        AgentType::Grok
    ));
    assert!(!grok_ext_notification_skipped_on_replay(
        &notif("image_dropped"),
        AgentType::Codex
    ));
}

#[test]
fn grok_live_tool_output_prefers_content() {
    // The clean content channel carries the output → don't ship raw_output
    // at all (frontend renders `content`, matching the parser's precedence).
    let content = Some("build ok\n".to_string());
    let raw = Some(serde_json::json!({
        "output_for_prompt": "exit: 0\n\nbuild ok",
        "exit_code": 0,
        "command": "pnpm build",
    }));
    assert_eq!(grok_live_tool_output(&content, &raw), None);
}

#[test]
fn grok_live_tool_output_falls_back_to_output_for_prompt_when_content_empty() {
    // With no content, recover the readable text from the string
    // `output_for_prompt` (NOT the byte-array `output`, NOT the whole blob).
    let raw = Some(serde_json::json!({
        "output": [10, 62, 32],
        "output_for_prompt": "exit: 0\n\nok",
        "exit_code": 0,
        "command": "pnpm build",
    }));
    assert_eq!(
        grok_live_tool_output(&None, &raw).as_deref(),
        Some("exit: 0\n\nok")
    );
    // Whitespace-only content is treated as empty.
    let ws = Some("  \n".to_string());
    assert_eq!(
        grok_live_tool_output(&ws, &raw).as_deref(),
        Some("exit: 0\n\nok")
    );
}

/// A `get_command_or_subagent_output` poll has no `content[]` and no
/// `output_for_prompt` — its whole result sits under the `TaskOutput`
/// envelope, which used to be dropped, streaming an empty card. Live must
/// emit the SAME string the history parser stores so the background-task
/// card renders identically before and after a reload.
#[test]
fn grok_live_tool_output_emits_task_output_envelope() {
    let raw = serde_json::json!({
        "type": "TaskOutput",
        "Result": {
            "task_id": "term_b0d",
            "command": "/bin/bash -lc 'pnpm dev'",
            "status": "failed",
            "exit_code": 1,
            "output": "boom",
        },
    });
    let live = grok_live_tool_output(&None, &Some(raw.clone())).expect("envelope emitted");
    assert_eq!(
        live,
        crate::parsers::grok::grok_task_output_envelope(&raw).unwrap(),
        "live and history must hand the frontend the same string"
    );
    let parsed: serde_json::Value = serde_json::from_str(&live).unwrap();
    assert_eq!(parsed["Result"]["exit_code"], 1);
    // A poll that DOES carry clean content keeps content's precedence.
    assert_eq!(
        grok_live_tool_output(&Some("已完成".to_string()), &Some(raw)),
        None
    );
}

#[test]
fn grok_live_tool_output_none_without_usable_string() {
    // Object without `output_for_prompt` (only the byte-array `output`).
    let no_prompt = Some(serde_json::json!({
        "output": [10, 62],
        "exit_code": 0,
        "command": "x",
    }));
    assert_eq!(grok_live_tool_output(&None, &no_prompt), None);
    // Non-object rawOutput.
    assert_eq!(
        grok_live_tool_output(&None, &Some(serde_json::json!("a string"))),
        None
    );
    // Absent rawOutput.
    assert_eq!(grok_live_tool_output(&None, &None), None);
}

/// A finished Grok terminal `tool_call_update` carries the readable output in
/// BOTH the `content[]` channel and a structured `rawOutput` object (its
/// `output` field a byte array, text only under `output_for_prompt`).
/// Regression: the live path must NOT ship the stringified object as
/// `raw_output` (which shadows `content` and renders empty) — it emits `None`
/// so the frontend renders the clean `content`.
#[tokio::test]
async fn grok_terminal_update_emits_content_not_raw_output_blob() {
    let st = SessionState::new(
        "conn-grok".to_string(),
        AgentType::Grok,
        None,
        "win".to_string(),
        None,
    );
    let state = Arc::new(RwLock::new(st));
    let emitter = EventEmitter::Noop;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();

    let update: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call-1",
        "status": "completed",
        "content": [{"type": "content", "content": {"type": "text", "text": "\n> build\nbuild ok\n"}}],
        "rawOutput": {
            "output": [10, 62, 32],
            "output_for_prompt": "exit: 0\n\nbuild ok",
            "exit_code": 0,
            "command": "pnpm build",
        },
    }))
    .expect("valid tool_call_update wire shape");

    emit_conversation_update(
        &state,
        &emitter,
        AgentType::Grok,
        update,
        None,
        &mut cache,
        &mut cb,
    )
    .await;

    let guard = state.read().await;
    let events = guard.in_process_events_after(0).expect("events recorded");
    let (raw_output, content) = events
        .iter()
        .find_map(|e| match &e.payload {
            AcpEvent::ToolCallUpdate {
                raw_output,
                content,
                ..
            } => Some((raw_output.clone(), content.clone())),
            _ => None,
        })
        .expect("a tool_call_update event is emitted");

    assert!(
        raw_output.is_none(),
        "Grok must not ship the rawOutput object blob (it shadows content \
         and the terminal renderer drops it): {raw_output:?}"
    );
    assert!(
        content.as_deref().is_some_and(|c| c.contains("build ok")),
        "the clean content channel carries the executed command's output: {content:?}"
    );
}

/// Contrast guard: the Grok-only extraction must not change other agents.
/// A non-Grok agent that sends the same object-shaped `rawOutput` still gets
/// it stringified into `raw_output` (existing `json_value_to_text` behavior).
#[tokio::test]
async fn non_grok_object_raw_output_is_stringified_unchanged() {
    let st = SessionState::new(
        "conn-claude".to_string(),
        AgentType::ClaudeCode,
        None,
        "win".to_string(),
        None,
    );
    let state = Arc::new(RwLock::new(st));
    let emitter = EventEmitter::Noop;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();

    let update: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call-1",
        "status": "completed",
        "rawOutput": {"output_for_prompt": "exit: 0\n\nok", "command": "x"},
    }))
    .expect("valid tool_call_update wire shape");

    emit_conversation_update(
        &state,
        &emitter,
        AgentType::ClaudeCode,
        update,
        None,
        &mut cache,
        &mut cb,
    )
    .await;

    let guard = state.read().await;
    let events = guard.in_process_events_after(0).expect("events recorded");
    let raw_output = events
        .iter()
        .find_map(|e| match &e.payload {
            AcpEvent::ToolCallUpdate { raw_output, .. } => Some(raw_output.clone()),
            _ => None,
        })
        .expect("a tool_call_update event is emitted");
    assert!(
        raw_output.is_some(),
        "non-Grok agents keep the existing json_value_to_text behavior"
    );
}

#[test]
fn unwrap_grok_use_tool_peels_mcp_envelope() {
    // Grok's `use_tool` envelope nests the real MCP tool name + args.
    let raw = serde_json::json!({
        "tool_name": "codeg-mcp__delegate_to_agent",
        "tool_input": {"agent_type": "codex", "task": "build", "working_dir": "/w"},
    });
    let (name, input) = unwrap_grok_use_tool(Some(&raw)).expect("envelope peels");
    assert_eq!(name, "codeg-mcp__delegate_to_agent");
    assert_eq!(input.get("task").and_then(|v| v.as_str()), Some("build"));
    assert_eq!(
        input.get("agent_type").and_then(|v| v.as_str()),
        Some("codex")
    );
}

#[test]
fn unwrap_grok_use_tool_ignores_native_tools() {
    // Native Grok tools carry args directly (no tool_name/tool_input shape) —
    // they must pass through untouched.
    let terminal = serde_json::json!({"command": "pnpm build"});
    assert!(unwrap_grok_use_tool(Some(&terminal)).is_none());
    // Missing tool_input.
    assert!(unwrap_grok_use_tool(Some(&serde_json::json!({"tool_name": "x"}))).is_none());
    // Empty tool_name.
    assert!(
        unwrap_grok_use_tool(Some(&serde_json::json!({"tool_name": "", "tool_input": {}})))
            .is_none()
    );
    // Absent / non-object.
    assert!(unwrap_grok_use_tool(None).is_none());
    assert!(unwrap_grok_use_tool(Some(&serde_json::json!("s"))).is_none());
}

#[test]
fn grok_mcp_output_text_extracts_result() {
    // `{type:MCP, output:{OkayOutput:"…"}}` — text is the first string value.
    let ok = serde_json::json!({
        "type": "MCP",
        "tool_name": "delegate_to_agent",
        "output": {"OkayOutput": "Delegation successful. task_id=abc-123."},
    });
    assert_eq!(
        grok_mcp_output_text(&ok).as_deref(),
        Some("Delegation successful. task_id=abc-123.")
    );
    // `output` may be a bare string.
    let bare = serde_json::json!({"type": "MCP", "output": "done"});
    assert_eq!(grok_mcp_output_text(&bare).as_deref(), Some("done"));
    // An empty-string sibling (sorted before the real key) must not shadow
    // the populated result.
    let empty_first = serde_json::json!({
        "type": "MCP",
        "output": {"AErr": "", "OkayOutput": "real result"},
    });
    assert_eq!(
        grok_mcp_output_text(&empty_first).as_deref(),
        Some("real result")
    );
    // A pure error variant (any `*Output` key) is surfaced too.
    let err = serde_json::json!({"type": "MCP", "output": {"ErrOutput": "boom"}});
    assert_eq!(grok_mcp_output_text(&err).as_deref(), Some("boom"));
    // Non-MCP rawOutput → None (caller falls through to output_for_prompt).
    let bash = serde_json::json!({"type": "Bash", "output_for_prompt": "ok"});
    assert_eq!(grok_mcp_output_text(&bash), None);
}

#[test]
fn grok_live_tool_output_recovers_mcp_result() {
    // An MCP call (delegate ack) has empty content and no output_for_prompt;
    // the readable text lives under `output.OkayOutput`.
    let raw = Some(serde_json::json!({
        "type": "MCP",
        "tool_name": "delegate_to_agent",
        "server_name": "codeg-mcp",
        "output": {"OkayOutput": "Delegation successful. task_id=2dc85849-5426."},
    }));
    assert_eq!(
        grok_live_tool_output(&None, &raw).as_deref(),
        Some("Delegation successful. task_id=2dc85849-5426.")
    );
}

/// Grok wraps `delegate_to_agent` in a `use_tool` envelope. The live path must
/// peel it so the emitted event carries the MCP tool name as its title and the
/// real `{agent_type, task}` as raw_input — the exact shape the delegation
/// broker (`lifecycle.rs`) correlates on and the frontend classifies into the
/// delegation card — and must surface the MCP ack (carrying `task_id`) as
/// output instead of dropping it.
#[tokio::test]
async fn grok_use_tool_delegate_unwraps_to_direct_mcp_call() {
    let st = SessionState::new(
        "conn-grok".to_string(),
        AgentType::Grok,
        None,
        "win".to_string(),
        None,
    );
    let state = Arc::new(RwLock::new(st));
    let emitter = EventEmitter::Noop;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();

    // Initial tool_call carries the use_tool envelope (real Grok wire shape —
    // no kind/status on the update object; they default).
    let call: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "call-d",
        "title": "use_tool",
        "rawInput": {
            "tool_name": "codeg-mcp__delegate_to_agent",
            "tool_input": {"agent_type": "codex", "working_dir": "/w", "task": "run build"},
        },
    }))
    .expect("valid tool_call wire shape");
    emit_conversation_update(
        &state,
        &emitter,
        AgentType::Grok,
        call,
        None,
        &mut cache,
        &mut cb,
    )
    .await;

    // The ack arrives on the completed update as an MCP rawOutput. Real Grok
    // updates re-send the generic `use_tool` wrapper title and carry NO
    // raw_input — the recorded override must re-assert the peeled name so the
    // frontend reducer doesn't revert the delegation card to a generic tool.
    let update: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call-d",
        "title": "use_tool",
        "status": "completed",
        "rawOutput": {
            "type": "MCP",
            "tool_name": "delegate_to_agent",
            "server_name": "codeg-mcp",
            "output": {"OkayOutput": "Delegation successful. task_id=2dc85849-5426-44f7."},
        },
    }))
    .expect("valid tool_call_update wire shape");
    emit_conversation_update(
        &state,
        &emitter,
        AgentType::Grok,
        update,
        None,
        &mut cache,
        &mut cb,
    )
    .await;

    let guard = state.read().await;
    let events = guard.in_process_events_after(0).expect("events recorded");

    // Initial ToolCall: title unwrapped to the MCP tool name; raw_input the
    // real delegation args (the `use_tool` wrapper gone).
    let (title, raw_input) = events
        .iter()
        .find_map(|e| match &e.payload {
            AcpEvent::ToolCall {
                title, raw_input, ..
            } => Some((title.clone(), raw_input.clone())),
            _ => None,
        })
        .expect("a tool_call event is emitted");
    assert_eq!(title, "codeg-mcp__delegate_to_agent");
    let raw_input = raw_input.expect("raw_input present after unwrap");
    assert!(
        raw_input.contains("\"agent_type\":\"codex\""),
        "raw_input carries agent_type: {raw_input}"
    );
    assert!(
        raw_input.contains("\"task\":\"run build\""),
        "raw_input carries task: {raw_input}"
    );
    assert!(
        !raw_input.contains("tool_input"),
        "the use_tool wrapper is peeled: {raw_input}"
    );

    // Update: the MCP ack (with task_id) surfaces as output, AND the emitted
    // title re-asserts the peeled name — the sparse `use_tool` wrapper title
    // must not win.
    let (upd_title, raw_output) = events
        .iter()
        .find_map(|e| match &e.payload {
            AcpEvent::ToolCallUpdate {
                title, raw_output, ..
            } => raw_output.clone().map(|o| (title.clone(), o)),
            _ => None,
        })
        .expect("a tool_call_update with output is emitted");
    assert!(
        raw_output.contains("task_id=2dc85849"),
        "the delegate ack (with task_id) surfaces as output: {raw_output}"
    );
    assert_eq!(
        upd_title.as_deref(),
        Some("codeg-mcp__delegate_to_agent"),
        "the sparse-update wrapper title is overridden by the recorded name"
    );
    // No emitted event ever ships the generic `use_tool` wrapper title.
    assert!(
        events.iter().all(|e| !matches!(
            &e.payload,
            AcpEvent::ToolCall { title, .. } if title == "use_tool"
        ) && !matches!(
            &e.payload,
            AcpEvent::ToolCallUpdate { title: Some(t), .. } if t == "use_tool"
        )),
        "no event ships the generic use_tool wrapper title"
    );
}

/// The unwrap is symmetric on the ToolCallUpdate arm: an update that itself
/// carries the `use_tool` envelope (rawInput) is peeled the same way — title →
/// MCP name, raw_input → the inner args.
#[tokio::test]
async fn grok_use_tool_envelope_on_update_is_unwrapped() {
    let st = SessionState::new(
        "conn-grok".to_string(),
        AgentType::Grok,
        None,
        "win".to_string(),
        None,
    );
    let state = Arc::new(RwLock::new(st));
    let emitter = EventEmitter::Noop;
    let mut cache = ToolCallOutputCache::default();
    let mut cb = CodeBuddyLiveState::default();

    let update: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call-u",
        "title": "use_tool",
        "status": "in_progress",
        "rawInput": {
            "tool_name": "codeg-mcp__cancel_delegation",
            "tool_input": {"task_id": "abc-123"},
        },
    }))
    .expect("valid tool_call_update wire shape");
    emit_conversation_update(
        &state,
        &emitter,
        AgentType::Grok,
        update,
        None,
        &mut cache,
        &mut cb,
    )
    .await;

    let guard = state.read().await;
    let events = guard.in_process_events_after(0).expect("events recorded");
    let (title, raw_input) = events
        .iter()
        .find_map(|e| match &e.payload {
            AcpEvent::ToolCallUpdate {
                title, raw_input, ..
            } => Some((title.clone(), raw_input.clone())),
            _ => None,
        })
        .expect("a tool_call_update event is emitted");
    assert_eq!(title.as_deref(), Some("codeg-mcp__cancel_delegation"));
    let raw_input = raw_input.expect("raw_input present after unwrap");
    assert!(
        raw_input.contains("\"task_id\":\"abc-123\""),
        "inner args surface as raw_input: {raw_input}"
    );
    assert!(
        !raw_input.contains("tool_input"),
        "the use_tool wrapper is peeled: {raw_input}"
    );
}

const GROK_RUN_ID: &str = "wf_01a0e8a2c2ef74e3bf300ffd5204f1dd";
const GROK_FOLLOW_UP_ID: &str = "workflow-completed-wf_01a0e8a2c2ef74e3bf300ffd5204f1dd-9";
const GROK_LATE_MESSAGE_ID: &str = "interject-fallback-01a2bb02-b26c-7623-ba62-352faf182e4a";

/// A `workflow_updated` snapshot as grok 1.0.41 sends it (trimmed to the
/// fields codeg reads plus a few it ignores).
fn grok_workflow_update(
    revision: u64,
    status: &str,
    phase: Option<&str>,
    agent: Option<&str>,
) -> GrokFrame {
    let mut update = serde_json::json!({
        "sessionUpdate": "workflow_updated",
        "run_id": GROK_RUN_ID,
        "revision": revision,
        "name": "codeg-probe",
        "objective": "codeg wire probe: two phases, one tiny agent",
        "status": status,
        "foreground": false,
        "phases": [{"title": "Alpha", "state": "active"}, {"title": "Beta", "state": "pending"}],
        "agent_budget": 128,
        "agents_used": 1,
        "active_agents": u64::from(agent.is_some()),
        "last_event": "log",
    });
    if let Some(phase) = phase {
        update["current_phase"] = phase.into();
    }
    if let Some(agent) = agent {
        update["current_agent_label"] = agent.into();
    }
    grok_frame(
        "_x.ai/session_notification",
        update,
        serde_json::json!({"eventId": format!("s1-{revision}")}),
    )
}

fn grok_turn_completed_frame(prompt_id: &str, stop_reason: &str) -> GrokFrame {
    grok_frame(
        "_x.ai/session_notification",
        serde_json::json!({
            "sessionUpdate": "turn_completed",
            "prompt_id": prompt_id,
            "stop_reason": stop_reason,
            "elapsed_ms": 5798,
        }),
        serde_json::json!({"eventId": "s1-done"}),
    )
}

/// Grok's queue once it runs a message that came too late for the turn it was
/// sent into.
fn grok_late_message_runs() -> GrokFrame {
    (
        "_x.ai/queue/changed",
        serde_json::json!({
            "sessionId": "s1",
            "entries": [],
            "runningPromptId": GROK_LATE_MESSAGE_ID,
            "runningText": "look at b.rs too",
            "runningKind": "prompt",
        }),
    )
}

/// The captured `/workflow codeg-probe` run: the launch turn, the run
/// ticking between turns, and the follow-up turn Grok starts on its own
/// once the run stops.
fn grok_workflow_script() -> GrokScript {
    GrokScript {
        in_turn: vec![
            grok_workflow_update(1, "active", None, None),
            grok_workflow_update(2, "active", Some("Alpha"), None),
            grok_chunk(
                "agent_message_chunk",
                "Workflow 'codeg-probe' started in the background.",
                Some("p1"),
            ),
        ],
        prompt_id: "p1",
        // Grok sends its `turn_completed` just BEFORE the response. The
        // turn loop picks between a ready response and a queued update at
        // random, so this ordering is what the idle loop reads whenever
        // the response wins.
        after_response: vec![
            grok_chunk("agent_message_chunk", " Watch it in /workflow runs.", Some("p1")),
            grok_turn_completed_frame("p1", "end_turn"),
            grok_workflow_update(5, "active", Some("Alpha"), Some("probe-agent")),
            grok_barrier(),
        ],
        later: vec![
            grok_workflow_update(7, "active", Some("Beta"), None),
            grok_workflow_update(9, "complete", Some("Beta"), None),
            grok_chunk(
                "agent_thought_chunk",
                "Report the result.",
                Some(GROK_FOLLOW_UP_ID),
            ),
            grok_chunk(
                "agent_message_chunk",
                "**codeg-probe** finished",
                Some(GROK_FOLLOW_UP_ID),
            ),
            grok_chunk("agent_message_chunk", " successfully.", Some(GROK_FOLLOW_UP_ID)),
            grok_turn_completed_frame(GROK_FOLLOW_UP_ID, "end_turn"),
            grok_barrier(),
        ],
        on_cancel: Vec::new(),
        on_fork: Vec::new(),
        // Released once the test has seen the launch turn's own frames, so
        // they are read in-turn rather than racing the response.
        hold_response: true,
        forks: false,
        refuse_busy: 0,
        on_busy: Vec::new(),
    }
}

/// Send the `/workflow codeg-probe` launch and see its turn through: its
/// frames read in-turn, then the response, then the frames the idle loop
/// reads after it. Returns the launch turn's `TurnComplete` index.
async fn launch_grok_workflow(grok: &mut GrokLoop) -> usize {
    grok.prompt("/workflow codeg-probe").await;
    grok.until("the launch turn's reply", |e| {
        matches!(e, AcpEvent::ContentDelta { text, .. } if text.starts_with("Workflow 'codeg-probe'"))
    })
    .await;
    grok.release_response();
    let launch_end = grok.after_turn_end().await;
    grok.until_barrier().await;
    launch_end
}

/// A workflow the `/workflow` prompt launched is one row on the async-task
/// strip for its whole life — including the ticks that arrive after the
/// launch turn ended — with its phase and running agent, and no stop.
#[tokio::test]
async fn a_grok_workflow_run_lands_on_the_async_task_strip() {
    let mut grok = GrokLoop::start(grok_workflow_script()).await;

    let launch_end = launch_grok_workflow(&mut grok).await;
    assert!(
        grok.seen[..launch_end]
            .iter()
            .any(|e| matches!(e, AcpEvent::AsyncTask { delta } if delta.task_id == GROK_RUN_ID)),
        "the run is on the strip while its launch turn is still open"
    );
    let running = grok.state.read().await.async_tasks.get(GROK_RUN_ID).cloned();
    let running = running.expect("the launched workflow has a strip row");
    assert_eq!(running.state, "running");
    assert_eq!(running.name, "codeg-probe");
    assert_eq!(running.task_type, "workflow");
    assert_eq!(running.description, "codeg wire probe: two phases, one tiny agent");
    assert!(!running.can_stop, "Grok has no stop request");
    assert_eq!(running.phase.as_deref(), Some("Alpha"));
    assert_eq!(running.current_agent.as_deref(), Some("probe-agent"));

    grok.release_later();
    grok.until_barrier().await;
    let s = grok.state.read().await;
    assert_eq!(s.async_tasks.len(), 1, "one row per run");
    let done = &s.async_tasks[GROK_RUN_ID];
    assert_eq!(done.state, "completed");
    assert_eq!(done.phase.as_deref(), Some("Beta"));
    assert_eq!(
        done.current_agent.as_deref(),
        Some(""),
        "the finished agent is cleared, not left on the row"
    );
    drop(s);
    grok.shutdown().await;
}

/// The follow-up turn Grok starts once the workflow stops streams into a
/// turn of its own instead of being dropped between turns, and ends on its
/// `turn_completed` — while the launch prompt's own late `turn_completed`
/// ends nothing a second time.
#[tokio::test]
async fn a_grok_follow_up_turn_opens_before_its_first_chunk_and_closes_once() {
    let mut grok = GrokLoop::start(grok_workflow_script()).await;

    launch_grok_workflow(&mut grok).await;
    grok.release_later();
    let end = grok.until_barrier().await;
    let seen = grok.seen.clone();

    let completes = turn_completes(&seen);
    assert_eq!(
        completes.len(),
        2,
        "the prompt's own turn, then the follow-up — nothing twice: {completes:?}"
    );
    let (parent_end, follow_up_end) = (completes[0].0, completes[1].0);
    assert_eq!(completes[0].1, "end_turn", "the launch turn was not misread");
    assert_eq!(completes[1].1, "end_turn");
    assert_eq!(
        prompting_edges(&seen).len(),
        2,
        "the launch prompt's turn and the follow-up, nothing else: {seen:#?}"
    );
    let follow_up_start = seen
        .iter()
        .position(|e| matches!(e, AcpEvent::Thinking { text, .. } if text == "Report the result."))
        .expect("the follow-up's first chunk is emitted");
    let opened: Vec<usize> = prompting_edges(&seen)
        .into_iter()
        .filter(|&i| i > parent_end)
        .collect();
    assert_eq!(
        opened.len(),
        1,
        "only the follow-up opens a turn — not the launch turn's straggler: {seen:#?}"
    );
    assert!(
        parent_end < opened[0] && opened[0] < follow_up_start,
        "the follow-up turn opens BEFORE its first chunk: {seen:#?}"
    );
    assert!(follow_up_start < follow_up_end && follow_up_end < end);
    assert!(
        matches!(
            seen[follow_up_end + 1],
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Connected
            }
        ),
        "it ends the way a prompt's turn does"
    );

    let s = grok.state.read().await;
    assert_eq!(s.status, ConnectionStatus::Connected);
    assert!(s.live_message.is_none(), "the follow-up turn was closed");
    assert!(!s.turn_in_flight);
    assert_eq!(
        s.last_assistant_text.as_deref(),
        Some("**codeg-probe** finished successfully.")
    );
    drop(s);
    assert_eq!(
        grok.reclaimed_asks(),
        (1, 0),
        "only the launch prompt's turn end sweeps the questions; a turn Grok \
         ended itself is waiting on nothing"
    );
    grok.shutdown().await;
}

/// A follow-up that fails reports it the way a prompt's failed turn does:
/// the coded `Error` first, then `TurnComplete` with the same reason. Grok's
/// own `error` reason has no ACP counterpart, so it reads as `unknown`.
#[tokio::test]
async fn a_failed_grok_follow_up_turn_reports_the_error_before_ending() {
    for (grok_reason, reason, code) in [
        ("max_tokens", "max_tokens", "turn_failed_max_tokens"),
        ("error", "unknown", "turn_failed_unknown"),
    ] {
        let mut grok = GrokLoop::start(GrokScript {
            later: vec![
                grok_chunk("agent_message_chunk", "Partial report", Some(GROK_FOLLOW_UP_ID)),
                grok_turn_completed_frame(GROK_FOLLOW_UP_ID, grok_reason),
                grok_barrier(),
            ],
            ..GrokScript::default()
        })
        .await;
        grok.release_later();
        grok.until_barrier().await;

        let completes = turn_completes(&grok.seen);
        assert_eq!(completes.len(), 1, "{grok_reason}: {completes:?}");
        let (end, stop_reason) = &completes[0];
        assert_eq!(stop_reason, reason);
        assert!(
            matches!(
                &grok.seen[end - 1],
                AcpEvent::Error { code: Some(c), terminal: false, .. } if c == code
            ),
            "{grok_reason}: the failure Error lands right before TurnComplete: {:#?}",
            grok.seen
        );
        grok.shutdown().await;
    }
}

/// Stop on a turn Grok is running on its own ends it at once, like Stop on a
/// prompt's turn. What Grok sends after the cancel — its own `cancelled`
/// `turn_completed`, then a chunk it flushes with NO prompt id (captured
/// from 1.0.41) — must neither end a second turn nor open a new one that
/// nothing would ever end.
#[tokio::test]
async fn stopping_a_grok_follow_up_turn_ends_it_once_and_ignores_the_stragglers() {
    let mut grok = GrokLoop::start(GrokScript {
        later: vec![
            grok_chunk("agent_thought_chunk", "The user wants", Some(GROK_FOLLOW_UP_ID)),
            grok_barrier(),
        ],
        on_cancel: vec![
            grok_chunk("agent_thought_chunk", " me", Some(GROK_FOLLOW_UP_ID)),
            grok_turn_completed_frame(GROK_FOLLOW_UP_ID, "cancelled"),
            grok_chunk("agent_thought_chunk", " to", None),
            grok_barrier(),
        ],
        ..GrokScript::default()
    })
    .await;
    grok.release_later();
    grok.until_barrier().await;
    assert_eq!(prompting_edges(&grok.seen).len(), 1, "the follow-up opened");

    grok.send(ConnectionCommand::Cancel).await;
    grok.until_barrier().await;
    let completes = turn_completes(&grok.seen);
    assert_eq!(completes.len(), 1, "ended once: {completes:?}");
    assert_eq!(completes[0].1, "cancelled");
    let first_reaction = grok
        .seen
        .iter()
        .position(|e| matches!(e, AcpEvent::Thinking { text, .. } if text == " me"))
        .expect("Grok's post-cancel frames were read");
    assert!(
        completes[0].0 < first_reaction,
        "Stop ends the turn at once, not whenever Grok gets round to it"
    );
    assert_eq!(
        prompting_edges(&grok.seen).len(),
        1,
        "no straggler reopened a turn: {:#?}",
        grok.seen
    );
    assert_eq!(
        grok.reclaimed_asks(),
        (1, 1),
        "a question or plan approval the stopped turn was parked on is answered"
    );
    let s = grok.state.read().await;
    assert_eq!(s.status, ConnectionStatus::Connected);
    assert!(!s.turn_in_flight);
    drop(s);
    grok.shutdown().await;
}

/// A prompt the gate admits while Grok runs a turn of its own (a chat
/// channel doesn't queue behind it the way the composer does) first ends
/// that turn — so it stays a turn of its own — and KEEPS the gate it was
/// admitted with: the agent's turn never held it, so its end releases
/// nothing a prompt still owns.
#[tokio::test]
async fn a_prompt_admitted_during_a_grok_follow_up_turn_ends_it_first() {
    let mut grok = GrokLoop::start(GrokScript {
        in_turn: vec![grok_chunk("agent_message_chunk", "Hi.", Some("p2"))],
        hold_response: true,
        prompt_id: "p2",
        after_response: vec![grok_barrier()],
        later: vec![
            grok_chunk("agent_thought_chunk", "Report the result.", Some(GROK_FOLLOW_UP_ID)),
            grok_barrier(),
        ],
        ..GrokScript::default()
    })
    .await;
    grok.release_later();
    grok.until_barrier().await;

    grok.prompt("hello").await;
    let agent_turn_end = grok
        .until("the follow-up's end", |e| {
            matches!(e, AcpEvent::TurnComplete { .. })
        })
        .await;
    grok.until("the prompt's reply", |e| {
        matches!(e, AcpEvent::ContentDelta { text, .. } if text == "Hi.")
    })
    .await;
    // The prompt's turn is still open (its response is held), and the
    // follow-up's end did not release the gate out from under it.
    assert!(
        grok.state.read().await.turn_in_flight,
        "the admitted prompt still owns the gate"
    );
    assert_eq!(
        grok.reclaimed_asks(),
        (1, 1),
        "nothing the closed turn asked can keep Grok, and so this prompt, waiting"
    );
    grok.release_response();
    grok.after_turn_end().await;
    grok.until_barrier().await;

    let seen = grok.seen.clone();
    let completes = turn_completes(&seen);
    assert_eq!(
        completes,
        vec![
            (agent_turn_end, "cancelled".to_string()),
            (completes[1].0, "end_turn".to_string())
        ]
    );
    let prompt_opened = prompting_edges(&seen)
        .into_iter()
        .find(|&i| i > agent_turn_end)
        .expect("the prompt's own turn opens");
    let reply = seen
        .iter()
        .position(|e| matches!(e, AcpEvent::ContentDelta { text, .. } if text == "Hi."))
        .expect("the prompt's reply streams");
    assert!(agent_turn_end < prompt_opened && prompt_opened < reply);
    assert!(!grok.state.read().await.turn_in_flight);
    grok.shutdown().await;
}

/// A message sent into a turn that is all but over runs in a turn of Grok's
/// own: on screen from its announcement, or, when that was read while the turn
/// before was still open, from its first frame, whatever that is. The message
/// goes out once and no prompt follows it; it is told again in that turn.
#[tokio::test]
async fn a_message_too_late_for_its_turn_gets_a_turn_of_its_own() {
    let call = grok_frame(
        "session/update",
        serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "title": "read_file",
            "rawInput": {"target_file": "b.rs"},
        }),
        serde_json::json!({"promptId": GROK_LATE_MESSAGE_ID}),
    );
    for announced_during_the_turn in [false, true] {
        let mut in_turn = vec![grok_chunk("agent_message_chunk", "Reading a.rs.", Some("p1"))];
        let mut later = Vec::new();
        if announced_during_the_turn {
            in_turn.push(grok_late_message_runs());
            in_turn.push(grok_barrier());
        } else {
            later.push(grok_late_message_runs());
            later.push(grok_barrier());
        }
        later.extend([
            call.clone(),
            grok_chunk("agent_message_chunk", "Read it.", Some(GROK_LATE_MESSAGE_ID)),
            grok_turn_completed_frame(GROK_LATE_MESSAGE_ID, "end_turn"),
            grok_barrier(),
        ]);
        let mut grok = GrokLoop::start(GrokScript {
            in_turn,
            hold_response: true,
            prompt_id: "p1",
            later,
            ..GrokScript::default()
        })
        .await;
        grok.prompt("look at a.rs").await;
        grok.until("the reply", |e| {
            matches!(e, AcpEvent::ContentDelta { text, .. } if text == "Reading a.rs.")
        })
        .await;
        if announced_during_the_turn {
            grok.until_barrier().await;
        }
        let steered = grok.steer("look at b.rs too").await.expect("the steer is answered");
        assert_eq!(steered, SteerOutcome::Injected);
        note_steer(&grok.state, "look at b.rs too").await;
        grok.release_response();
        let prompt_end = grok.after_turn_end().await;
        grok.release_later();
        if !announced_during_the_turn {
            let announced = grok.until_barrier().await;
            let opened = *prompting_edges(&grok.seen).last().expect("a turn opens");
            assert!(
                prompt_end < opened && opened < announced,
                "the announcement opens the turn"
            );
        }
        grok.until_barrier().await;

        let seen = &grok.seen;
        let completes = turn_completes(seen);
        assert_eq!(completes.len(), 2, "{announced_during_the_turn}: {completes:?}");
        let opened = *prompting_edges(seen).last().expect("a turn opens");
        let called = seen
            .iter()
            .position(|e| matches!(e, AcpEvent::ToolCall { .. }))
            .expect("the call is on screen");
        assert!(prompt_end < opened && opened < called && called < completes[1].0);
        let told: Vec<usize> = (0..seen.len())
            .filter(|&at| matches!(seen[at], AcpEvent::FeedbackSubmitted { .. }))
            .collect();
        assert_eq!(told.len(), 2, "{announced_during_the_turn}: {told:?}");
        assert!(told[0] < prompt_end && opened < told[1] && told[1] < called);
        let sent = grok.interjections.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["text"], "look at b.rs too");
        assert_eq!(grok.prompts.load(std::sync::atomic::Ordering::SeqCst), 1);
        grok.shutdown().await;
    }
}

/// The note `ConnectionManager` keeps of a steer the agent took.
async fn note_steer(state: &Arc<RwLock<SessionState>>, text: &str) {
    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now();
    let item = crate::acp::feedback::FeedbackItem::new_native(id, text.into(), now, None, true);
    emit_with_state(state, &EventEmitter::Noop, AcpEvent::FeedbackSubmitted { item }).await;
}

/// A prompt of a recorded session: its words and those of the messages sent
/// after it, what Grok sent before it answered, what it answered, and what
/// came before the next prompt.
#[derive(Default)]
struct RecordedTurn {
    prompt: String,
    steers: Vec<String>,
    during: Vec<GrokFrame>,
    answer: serde_json::Value,
    after: Vec<GrokFrame>,
}

/// The session Grok 1.0.116 ran for the recording `case`
/// (`tests/recordings/grok`), but for its catalogs and titles.
fn recorded_turns(case: &std::path::Path) -> Vec<RecordedTurn> {
    let wire = std::fs::read_to_string(case.join("wire.ndjson")).expect("the recording");
    let mut turns: Vec<RecordedTurn> = Vec::new();
    let mut asked = serde_json::Value::Null;
    let mut session = serde_json::Value::Null;
    let text = |value: &serde_json::Value| value.as_str().expect("a text").to_string();
    for record in wire.lines() {
        let record: serde_json::Value = serde_json::from_str(record).expect("a record");
        let line = &record["line"];
        if line["method"] == "session/prompt" {
            asked = line["id"].clone();
            session = line["params"]["sessionId"].clone();
            turns.push(RecordedTurn {
                prompt: text(&line["params"]["prompt"][0]["text"]),
                ..RecordedTurn::default()
            });
            continue;
        }
        let Some(turn) = turns.last_mut() else {
            continue;
        };
        // One of them went to a session that isn't there.
        if line["method"] == "_x.ai/interject" && line["params"]["sessionId"] == session {
            turn.steers.push(text(&line["params"]["text"]));
        }
        if record["dir"] != "a2c" {
            continue;
        }
        if line["id"] == asked && line["method"].is_null() {
            turn.answer = line["result"].clone();
            asked = serde_json::Value::Null;
            continue;
        }
        let method = match line["method"].as_str() {
            Some("session/update") => "session/update",
            Some("_x.ai/session/update") => "_x.ai/session/update",
            Some("_x.ai/session_notification") => "_x.ai/session_notification",
            Some("_x.ai/queue/changed") => "_x.ai/queue/changed",
            _ => continue,
        };
        let mut params = line["params"].clone();
        if matches!(
            params["update"]["sessionUpdate"].as_str(),
            Some("available_commands_update" | "session_info_update")
        ) {
            continue;
        }
        params["sessionId"] = "s1".into();
        let frames = if asked.is_null() {
            &mut turn.after
        } else {
            &mut turn.during
        };
        frames.push((method, params));
    }
    turns
}

/// The session of [`recorded_turns`] once it went through the loop, as the
/// transcript has it. `in_a_rush`: a turn Grok runs of its own reaches the loop
/// before the answer to the prompt before it.
async fn replayed(case: &std::path::Path, in_a_rush: bool) -> ConnectionShell {
    use crate::acp::types::UserMessageBlock;
    let mut turns = recorded_turns(case);
    turns.retain(|turn| !turn.answer.is_null());
    for turn in &mut turns {
        turn.during.push(grok_barrier());
        turn.after.push(grok_barrier());
        let runs = |(method, params): &GrokFrame| {
            *method == "_x.ai/queue/changed" && params["runningPromptId"].is_string()
        };
        if in_a_rush && turn.after.iter().any(runs) {
            turn.during.append(&mut turn.after);
        }
    }
    let during = turns.iter().map(|turn| turn.during.clone()).collect();
    let answers = turns
        .iter()
        .map(|turn| serde_json::from_value(turn.answer.clone()).expect("a prompt's answer"))
        .collect();
    let mut grok = CustomLoop::start_with_responses(AgentType::Grok, during, answers).await;
    let (_commands, rx) = mpsc::channel::<ConnectionCommand>(1);
    let shell = ConnectionShell::new("conn", rx);
    let mut launch = crate::driver::shell::testing::launch();
    launch.instance = codeg_protocol::agent::AgentInstanceId::default_for(AgentType::Grok);
    let publisher = shell.publisher(&EventEmitter::Noop);
    {
        let mut state = grok.state.write().await;
        state.external_id = Some("s1".to_string());
        state.mirror = Some(crate::acp::mirror::Mirror::new(publisher, launch, "s0", None));
    }
    let started = AcpEvent::SessionStarted {
        session_id: "s1".to_string(),
    };
    emit_with_state(&grok.state, &EventEmitter::Noop, started).await;
    for turn in turns {
        grok.state.write().await.turn_in_flight = true;
        let mut asked = prompt_command(&turn.prompt);
        if let ConnectionCommand::Prompt { user_message, .. } = &mut asked {
            let text = turn.prompt.clone();
            *user_message = Some((text.clone(), vec![UserMessageBlock::Text { text }]));
        }
        grok.cmd_tx.send(asked).await.expect("the loop is running");
        grok.until_barrier().await;
        for steer in &turn.steers {
            note_steer(&grok.state, steer).await;
        }
        grok.close_turn().await;
        grok.agent_sends(turn.after);
        grok.until_barrier().await;
    }
    grok.shutdown().await;
    shell
}

/// The folder of the recording `case`, and the id of its session: a base
/// directory for `GrokParser`.
fn recorded_session(case: &str) -> (std::path::PathBuf, String) {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/recordings/grok/1.0.116")
        .join(case);
    let mut logs = std::fs::read_dir(folder.join("transcript")).expect("the logs");
    let session = logs.next().expect("a log").expect("its folder").file_name();
    (folder, session.to_string_lossy().into_owned())
}

/// What a turn has in it: the user's messages, the calls, and all the agent
/// said.
#[derive(Debug, Default, PartialEq)]
struct Said {
    user: Vec<(codeg_protocol::agent::UserMessageSource, String)>,
    calls: Vec<String>,
    words: String,
}

/// The turns the agent did something in.
fn said(transcript: &Transcript) -> Vec<Said> {
    use codeg_protocol::agent::{ItemBody, TurnId, UserBlock};
    let flat = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut turns: Vec<(Option<TurnId>, Said)> = Vec::new();
    for item in transcript.items() {
        if turns.last().is_none_or(|(turn, _)| *turn != item.turn_id) {
            turns.push((item.turn_id.clone(), Said::default()));
        }
        let Some((_, said)) = turns.last_mut() else {
            continue;
        };
        match &item.body {
            ItemBody::UserMessage {
                source, content, ..
            } => {
                for block in content {
                    if let UserBlock::Text { text } = block {
                        said.user.push((*source, flat(text)));
                    }
                }
            }
            ItemBody::ToolCall(_) => {
                let id = item.id.as_str();
                let call = id.rsplit_once(":tool:");
                let (_, call) = call.unwrap_or_else(|| panic!("{id} names no call"));
                said.calls.push(call.to_string());
            }
            ItemBody::AssistantText { text } => {
                said.words = flat(&format!("{} {text}", said.words));
            }
            _ => {}
        }
    }
    let turns = turns.into_iter().map(|(_, said)| said);
    turns
        .filter(|said| !said.calls.is_empty() || !said.words.is_empty())
        .collect()
}

/// The recorded sessions, through the loop and from the log Grok left of them:
/// the same turns, with the same messages, calls and words in them. The prompts
/// that fail say nothing in either.
#[tokio::test]
async fn a_grok_session_says_the_same_live_and_in_the_history() {
    use crate::parsers::grok::GrokParser;
    use crate::parsers::AgentParser as _;
    for case in [
        "interject-command",
        "interject-image",
        "provider-chat",
        "provider-messages",
        "provider-responses",
    ] {
        let (folder, session) = recorded_session(case);
        let shell = replayed(&folder, false).await;
        let live = shell.read_transcript(said);

        let events = GrokParser::with_base_dir(folder).read_events(&session, "s0");
        let mut logged = Transcript::new();
        for (seq, event) in (1..).zip(events.expect("the history")) {
            logged.apply_event(seq, &event, chrono::Utc::now());
        }
        let logged = said(&logged);
        assert!(!logged.is_empty(), "{case}");
        assert_eq!(live, logged, "{case}");
    }
}

/// A message that came too late for its turn is no part of it, live either: a
/// fork at that turn's reply leaves the message and its answer out. So too when
/// its answer was there before that turn had ended.
#[tokio::test]
async fn a_fork_before_a_message_that_came_too_late_leaves_it_out() {
    use crate::acp::rewind::reply_before;
    use crate::parsers::grok::GrokParser;
    use crate::parsers::AgentParser as _;
    let (folder, session) = recorded_session("interject-command");
    let detail = GrokParser::with_base_dir(folder.clone()).get_conversation(&session);
    let turns = detail.expect("the history").turns;
    for in_a_rush in [false, true] {
        let shell = replayed(&folder, in_a_rush).await;
        let ids: Vec<_> = shell.read_transcript(|transcript| {
            let turns = transcript.turns();
            turns.map(|turn| turn.turn_id.clone()).collect()
        });
        assert_eq!(ids.len(), 3, "{in_a_rush}");

        let next = shell.message_after(&ids[1]).expect("the turn is on screen");
        let next = next.expect("the late message");
        let place = shell.message_place(&next).expect("its place");
        assert_eq!(place.text, "SAY nobody there");
        let reply = reply_before(&turns, Some(&place)).expect("a reply before it");
        let point = dialect_for(AgentType::Grok).fork_point(&turns, reply);
        let point = point.expect("something follows it").expect("a fork point");
        assert_eq!(point.message_id, "1");
        assert_eq!(shell.message_after(&ids[2]), Some(None));
    }
}

/// A fork between turns is refused while Grok runs one of its own: the
/// manager's between-turns check cannot see such a turn, and forking would
/// leave it open on the session being left.
#[tokio::test]
async fn a_fork_is_refused_while_a_grok_follow_up_turn_runs() {
    let mut grok = GrokLoop::start(GrokScript {
        later: vec![
            grok_chunk("agent_thought_chunk", "Report the result.", Some(GROK_FOLLOW_UP_ID)),
            grok_barrier(),
        ],
        forks: true,
        ..GrokScript::default()
    })
    .await;
    grok.release_later();
    grok.until_barrier().await;

    let (reply, answer) = oneshot::channel();
    grok.send(ConnectionCommand::Fork {
        fork_point: None,
        extensions: Default::default(),
        reply,
    })
    .await;
    let refused = answer.await.expect("the loop answers");
    assert!(
        matches!(refused, Err(AcpError::TurnInProgress)),
        "refused as busy, not attempted"
    );
    grok.shutdown().await;
}

/// The issue's sequence end to end, over the real runtime: the composer
/// was built from the bundled handshake, then the real catalog arrives on
/// the session-less `_x.ai/models/update`, three times. The model list is
/// replaced once; the checkmark stays on the model the composer shows (the
/// broadcast's `currentModelId` is no session switch), and so does the
/// effort the user picked (the catalog default is not the session's).
#[tokio::test]
async fn a_grok_catalog_broadcast_refreshes_the_model_picker() {
    let update = grok_models_update_frame("grok-4.6", grok_remote_catalog());
    let mut grok = GrokLoop::start(GrokScript {
        later: vec![update.clone(), update.clone(), update, grok_barrier()],
        ..GrokScript::default()
    })
    .await;
    let (opts, specs) = grok_handshake_picker("medium");
    {
        let mut st = grok.state.write().await;
        st.config_options = Some(opts);
        st.grok_model_specs = Some(specs);
    }
    grok.release_later();
    grok.until_barrier().await;

    let pickers = config_option_events(&grok.seen);
    assert_eq!(
        pickers.len(),
        1,
        "three identical broadcasts refresh once: {pickers:#?}"
    );
    let picker = &pickers[0];
    assert_eq!(picker[0].id, GROK_MODEL_OPTION_ID);
    assert_eq!(
        select_values(&picker[0]),
        ["grok-4.7", "grok-4.7-build-fast", "grok-4.6", "grok-4.5"]
    );
    assert_eq!(expect_select(&picker[0].kind).current_value, "grok-4.6");
    assert_eq!(picker[1].id, GROK_EFFORT_OPTION_ID);
    assert_eq!(expect_select(&picker[1].kind).current_value, "medium");
    assert!(
        grok.set_models.lock().unwrap().is_empty(),
        "a catalog broadcast switches nothing on the agent"
    );
    // The refresh is the connection's state, not just an event.
    assert_eq!(
        grok.state.read().await.config_options.as_ref(),
        Some(picker)
    );
    grok.shutdown().await;
}

/// A fork is a new establishment: a broadcast from before it is already on
/// the session's picker, and must not be folded into the forked session's
/// handshake, which grok answers from the catalog that broadcast brought.
/// One landing while the fork is outstanding may be newer than that
/// handshake, so it must survive for the fork's picker.
#[tokio::test]
async fn a_fork_keeps_only_the_grok_catalog_broadcast_sent_during_it() {
    let mut grok = GrokLoop::start(GrokScript {
        later: vec![
            grok_models_update_frame("grok-4.6", grok_remote_catalog()),
            grok_barrier(),
        ],
        on_fork: vec![grok_models_update_frame(
            "grok-4.8",
            vec![grok_catalog_entry("grok-4.8", "Grok 4.8", Some("high"))],
        )],
        forks: true,
        ..GrokScript::default()
    })
    .await;
    grok.release_later();
    grok.until_barrier().await;
    assert!(grok.state.read().await.grok_catalog_broadcast.is_some());

    let (reply, answer) = oneshot::channel();
    grok.send(ConnectionCommand::Fork {
        fork_point: None,
        extensions: Default::default(),
        reply,
    })
    .await;
    // The scripted fork fails, after grok broadcast its catalog mid-request.
    let refused = answer.await.expect("the loop answers");
    assert!(refused.is_err(), "the scripted fork fails");
    let st = grok.state.read().await;
    let kept: Vec<&str> = st
        .grok_catalog_broadcast
        .as_ref()
        .expect("the broadcast sent during the fork survives")
        .models
        .iter()
        .map(|row| row.value.as_str())
        .collect();
    assert_eq!(kept, ["grok-4.8"], "the one from before the fork is gone");
    drop(st);
    grok.shutdown().await;
}

/// `currentModelId` on the broadcast is grok's process-wide pick, not a
/// switch of this session: one naming another model moves neither the
/// checkmark nor the effort, and sends the agent nothing.
#[tokio::test]
async fn a_grok_catalog_broadcast_naming_another_current_model_moves_nothing() {
    let mut grok = GrokLoop::start(GrokScript {
        later: vec![
            grok_models_update_frame("grok-4.7", grok_remote_catalog()),
            grok_barrier(),
        ],
        ..GrokScript::default()
    })
    .await;
    let (opts, specs) = grok_handshake_picker("medium");
    {
        let mut st = grok.state.write().await;
        st.config_options = Some(opts);
        st.grok_model_specs = Some(specs);
    }
    grok.release_later();
    grok.until_barrier().await;

    let pickers = config_option_events(&grok.seen);
    assert_eq!(pickers.len(), 1, "the list still refreshes: {pickers:#?}");
    let picker = &pickers[0];
    assert_eq!(
        select_values(&picker[0]),
        ["grok-4.7", "grok-4.7-build-fast", "grok-4.6", "grok-4.5"]
    );
    assert_eq!(expect_select(&picker[0].kind).current_value, "grok-4.6");
    assert_eq!(expect_select(&picker[1].kind).current_value, "medium");
    assert!(grok.set_models.lock().unwrap().is_empty());
    grok.shutdown().await;
}

#[test]
fn grok_workflow_update_maps_to_one_restating_async_task_delta() {
    let (method, params) = grok_workflow_update(5, "active", Some("Alpha"), Some("probe-agent"));
    let dispatch = Dispatch::Notification(UntypedMessage::new(method, params).unwrap());
    let delta = grok_workflow_task_delta(&dispatch, AgentType::Grok).expect("maps");
    assert_eq!(delta.task_id, GROK_RUN_ID);
    assert!(delta.spawned, "every frame restates the run");
    assert_eq!(delta.name.as_deref(), Some("codeg-probe"));
    assert_eq!(delta.task_type.as_deref(), Some("workflow"));
    assert_eq!(delta.can_stop, Some(false));
    assert_eq!(delta.state.as_deref(), Some("running"));
    assert_eq!(delta.phase.as_deref(), Some("Alpha"));
    assert_eq!(delta.current_agent.as_deref(), Some("probe-agent"));
    assert_eq!(delta.summary.as_deref(), Some(""));

    // Grok's own gated agent and other agents' frames are left alone.
    assert!(grok_workflow_task_delta(&dispatch, AgentType::Codex).is_none());
    // Grok persists these frames on the other private method, and a
    // `session/load` replay must be able to recognize them to drop them.
    let (_, params) = grok_workflow_update(9, "complete", Some("Beta"), None);
    let persisted = Dispatch::Notification(
        UntypedMessage::new("_x.ai/session/update", params.clone()).unwrap(),
    );
    assert!(grok_workflow_task_delta(&persisted, AgentType::Grok).is_some());
    // Never on the standard channel, and never without a run id.
    let standard = Dispatch::Notification(UntypedMessage::new("session/update", params).unwrap());
    assert!(grok_workflow_task_delta(&standard, AgentType::Grok).is_none());
    let mut anonymous = grok_workflow_update(1, "active", None, None).1;
    anonymous["update"].as_object_mut().unwrap().remove("run_id");
    let anonymous = Dispatch::Notification(
        UntypedMessage::new("_x.ai/session_notification", anonymous).unwrap(),
    );
    assert!(grok_workflow_task_delta(&anonymous, AgentType::Grok).is_none());
}

/// The pause and failure frames as grok 1.0.41 sends them: the reason
/// rides `pause_message` for both.
#[test]
fn grok_workflow_pause_and_failure_carry_their_reason() {
    let frame = |status: &str, extra: serde_json::Value| {
        let (method, mut params) = grok_workflow_update(4, status, Some("Wait"), None);
        for (k, v) in extra.as_object().unwrap() {
            params["update"][k] = v.clone();
        }
        grok_workflow_task_delta(
            &Dispatch::Notification(UntypedMessage::new(method, params).unwrap()),
            AgentType::Grok,
        )
        .unwrap()
    };
    let paused = frame(
        "user_paused",
        serde_json::json!({"pause_message": "codeg probe gate: resume me"}),
    );
    assert_eq!(paused.state.as_deref(), Some("paused"));
    assert_eq!(paused.summary.as_deref(), Some("codeg probe gate: resume me"));
    let failed = frame(
        "failed",
        serde_json::json!({"pause_message": "Runtime error: codeg probe failure (line 8, position 1)"}),
    );
    assert_eq!(failed.state.as_deref(), Some("failed"));
    assert_eq!(
        failed.summary.as_deref(),
        Some("Runtime error: codeg probe failure (line 8, position 1)")
    );
    let complete = frame(
        "complete",
        serde_json::json!({"result_summary": "{\"summary\":\"gate passed\"}"}),
    );
    assert_eq!(complete.state.as_deref(), Some("completed"));
    assert_eq!(complete.summary.as_deref(), Some("{\"summary\":\"gate passed\"}"));
}

#[test]
fn grok_workflow_statuses_map_onto_the_async_task_states() {
    for (status, state) in [
        ("active", "running"),
        ("user_paused", "paused"),
        ("back_off_paused", "paused"),
        ("no_progress_paused", "paused"),
        ("infra_paused", "paused"),
        ("blocked", "paused"),
        ("budget_limited", "paused"),
        ("complete", "completed"),
        ("failed", "failed"),
        ("interrupted", "failed"),
        ("cancelled", "stopped"),
        ("paused", "paused"),
        // Unknown: passed through, so it reads as still live.
        ("warming_up", "warming_up"),
        ("unpaused", "unpaused"),
    ] {
        assert_eq!(grok_workflow_state(status), state, "{status}");
    }
    for state in ["completed", "failed", "stopped"] {
        assert!(crate::acp::types::async_task_state_is_terminal(state));
    }
}

#[test]
fn grok_turn_completed_reads_the_prompt_and_maps_the_reason() {
    let read = |frame: GrokFrame, agent_type| {
        grok_turn_completed(
            &Dispatch::Notification(UntypedMessage::new(frame.0, frame.1).unwrap()),
            agent_type,
        )
    };
    assert_eq!(
        read(grok_turn_completed_frame(GROK_FOLLOW_UP_ID, "end_turn"), AgentType::Grok),
        Some(GrokTurnCompleted {
            prompt_id: Some(GROK_FOLLOW_UP_ID.to_string()),
            stop_reason: "end_turn",
        })
    );
    assert_eq!(
        read(grok_turn_completed_frame("p1", "error"), AgentType::Grok)
            .unwrap()
            .stop_reason,
        "unknown"
    );
    assert!(read(grok_turn_completed_frame("p1", "end_turn"), AgentType::Codex).is_none());
    assert!(read(grok_workflow_update(1, "active", None, None), AgentType::Grok).is_none());
}

#[test]
fn only_a_stamped_new_chunk_opens_a_grok_turn() {
    let opener = |frame: GrokFrame, cb: &mut CodeBuddyLiveState| {
        grok_agent_turn_opener(
            &Dispatch::Notification(UntypedMessage::new(frame.0, frame.1).unwrap()),
            AgentType::Grok,
            cb,
        )
    };
    let mut cb = CodeBuddyLiveState::default();
    grok_turns(&mut cb).note_ended("p1");
    assert_eq!(
        opener(grok_chunk("agent_thought_chunk", "x", Some(GROK_FOLLOW_UP_ID)), &mut cb).as_deref(),
        Some(GROK_FOLLOW_UP_ID)
    );
    assert!(opener(grok_chunk("agent_message_chunk", "x", Some("p2")), &mut cb).is_some());
    // A straggler of a turn that already ended, and one with no id at all.
    assert!(opener(grok_chunk("agent_message_chunk", "x", Some("p1")), &mut cb).is_none());
    assert!(opener(grok_chunk("agent_message_chunk", "x", None), &mut cb).is_none());
    // Not a chunk.
    assert!(opener(grok_barrier(), &mut cb).is_none());
    // One Grok announces, until it is over.
    assert_eq!(
        opener(grok_late_message_runs(), &mut cb).as_deref(),
        Some(GROK_LATE_MESSAGE_ID)
    );
    grok_turns(&mut cb).note_ended(GROK_LATE_MESSAGE_ID);
    assert!(opener(grok_late_message_runs(), &mut cb).is_none());
    // Already open.
    grok_turns(&mut cb).start(GROK_FOLLOW_UP_ID.to_string());
    assert!(opener(grok_chunk("agent_message_chunk", "x", Some("p2")), &mut cb).is_none());
    // Never another agent.
    assert!(grok_turns(&mut cb).finish());
    let frame = grok_chunk("agent_message_chunk", "x", Some("p2"));
    assert!(grok_agent_turn_opener(
        &Dispatch::Notification(UntypedMessage::new(frame.0, frame.1).unwrap()),
        AgentType::ClaudeCode,
        &mut cb,
    )
    .is_none());
}

/// One strip row per run: every frame of a run revises its row, and a
/// second run gets its own.
#[test]
fn each_grok_workflow_run_is_one_row() {
    let mut s = SessionState::new(
        "conn-grok".to_string(),
        AgentType::Grok,
        None,
        "win".to_string(),
        None,
    );
    let apply = |s: &mut SessionState, frame: GrokFrame| {
        let dispatch = Dispatch::Notification(UntypedMessage::new(frame.0, frame.1).unwrap());
        let delta = grok_workflow_task_delta(&dispatch, AgentType::Grok).expect("maps");
        s.apply_event(&AcpEvent::AsyncTask { delta });
    };
    apply(&mut s, grok_workflow_update(1, "active", None, None));
    apply(&mut s, grok_workflow_update(5, "active", Some("Alpha"), Some("probe-agent")));
    let (method, mut second) = grok_workflow_update(1, "active", None, None);
    second["update"]["run_id"] = "wf_second".into();
    apply(&mut s, (method, second));
    assert_eq!(s.async_tasks.len(), 2);
    assert_eq!(s.async_tasks[GROK_RUN_ID].phase.as_deref(), Some("Alpha"));
    assert_eq!(s.async_tasks["wf_second"].phase.as_deref(), Some(""));

    // A frame with no status says nothing about its run: no row from it.
    let (method, mut blank) = grok_workflow_update(1, "active", None, None);
    blank["update"]["run_id"] = "wf_blank".into();
    blank["update"].as_object_mut().unwrap().remove("status");
    let dispatch = Dispatch::Notification(UntypedMessage::new(method, blank).unwrap());
    assert!(grok_workflow_task_delta(&dispatch, AgentType::Grok).is_none());
}

#[test]
fn a_grok_turn_completed_ends_only_the_open_agent_turn() {
    let done = |id: Option<&str>| GrokTurnCompleted {
        prompt_id: id.map(str::to_string),
        stop_reason: "end_turn",
    };
    assert!(!grok_turn_completed_ends(None, &done(Some("p1"))));
    assert!(grok_turn_completed_ends(Some("f"), &done(Some("f"))));
    assert!(
        !grok_turn_completed_ends(Some("f"), &done(Some("p1"))),
        "a prompt's late turn_completed ends nothing"
    );
    assert!(grok_turn_completed_ends(Some("f"), &done(None)));
}
