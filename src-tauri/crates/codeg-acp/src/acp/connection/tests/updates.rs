//! Tests of the `updates` area.

use super::*;

/// A command nothing marks goes to the frontend exactly as before the
/// marks existed (no `skill` / `skill_path` keys), so every other agent's
/// list and every snapshot is unchanged; a marked one adds the two keys.
#[test]
fn skill_marks_stay_off_the_wire_for_unmarked_commands() {
    let read = available_command_infos(AgentType::ClaudeCode, &claude_0991_commands(false));
    assert_eq!(
        serde_json::to_value(&read[4]).unwrap(),
        serde_json::json!({
            "name": "compact",
            "description": "Free up context by summarizing the conversation so far",
            "input_hint": "<optional custom summarization instructions>",
        })
    );
    assert_eq!(
        serde_json::to_value(&read[2]).unwrap(),
        serde_json::json!({
            "name": "plug:pskill",
            "description": "(plug) Plugin skill probe",
            "input_hint": null,
            "skill": true,
            "skill_path": "/home/u/plugins/plug/skills/pskill/SKILL.md",
        })
    );
    assert_eq!(
        serde_json::to_value(&read[3]).unwrap()["skill"],
        serde_json::json!(true)
    );
    assert!(serde_json::to_value(&read[3])
        .unwrap()
        .get("skill_path")
        .is_none());
    // A stored list from before the marks reads back unmarked.
    let old: AvailableCommandInfo = serde_json::from_value(serde_json::json!({
        "name": "compact", "description": "", "input_hint": null,
    }))
    .unwrap();
    assert!(!old.skill);
    assert_eq!(old.skill_path, None);
}

#[test]
fn air_command_skill_reads_only_a_versioned_skill_kind() {
    let air =
        |value: serde_json::Value| meta_map(serde_json::json!({"jetbrains": {"air": value}}));
    assert_eq!(
        air_command_skill(Some(&air(serde_json::json!({
            "version": 1, "kind": "skill", "skillPath": " /p/SKILL.md ",
        })))),
        Some(Some("/p/SKILL.md".to_string()))
    );
    // A blank path is no path.
    assert_eq!(
        air_command_skill(Some(&air(serde_json::json!({
            "version": 1, "kind": "skill", "skillPath": "  ",
        })))),
        Some(None)
    );
    // No kind: codex-acp's `$skill` commands carry the path alone.
    assert_eq!(
        air_command_skill(Some(&air(serde_json::json!({
            "version": 1, "skillPath": "/workspace/.agents/skills/build/SKILL.md",
        })))),
        None
    );
    // Another kind, an envelope without a version or below 1, the key
    // outside the AIR namespace, and no `_meta` at all.
    assert_eq!(
        air_command_skill(Some(&air(
            serde_json::json!({"version": 1, "kind": "prompt"})
        ))),
        None
    );
    assert_eq!(
        air_command_skill(Some(&air(serde_json::json!({"kind": "skill"})))),
        None
    );
    assert_eq!(
        air_command_skill(Some(&air(
            serde_json::json!({"version": 0, "kind": "skill"})
        ))),
        None
    );
    assert_eq!(
        air_command_skill(Some(&meta_map(serde_json::json!({"kind": "skill"})))),
        None
    );
    assert_eq!(air_command_skill(None), None);
}

/// The first of two commands sharing a name is the one kept, mark and all,
/// as it was before the marks.
#[test]
fn a_duplicate_command_name_keeps_the_first_entry_and_its_mark() {
    let commands: Vec<agent_client_protocol::schema::v1::AvailableCommand> =
        serde_json::from_value(serde_json::json!([
            {"name": "deploy", "description": "project", "input": null,
                "_meta": {"jetbrains": {"air": {"version": 1, "kind": "skill", "skillPath": "/w/.claude/skills/deploy/SKILL.md"}}}},
            {"name": "deploy", "description": "user", "input": null},
        ]))
        .unwrap();
    assert_eq!(
        skill_marks(&available_command_infos(AgentType::ClaudeCode, &commands)),
        vec![("deploy", true, Some("/w/.claude/skills/deploy/SKILL.md"))]
    );
}

/// Goal-only / metadata-only `session_info_update`s (the common case for
/// codex `/goal` transitions) carry no title and must not queue the
/// lifecycle worker.
#[tokio::test]
async fn session_info_without_a_title_emits_no_native_title() {
    let state = title_test_state(Some(7));
    for wire in [
        serde_json::json!({"sessionUpdate": "session_info_update"}),
        serde_json::json!({"sessionUpdate": "session_info_update", "title": null}),
        serde_json::json!({"sessionUpdate": "session_info_update", "title": "   "}),
    ] {
        let update: SessionUpdate =
            serde_json::from_value(wire).expect("valid session_info_update wire shape");
        let mut cache = ToolCallOutputCache::default();
        let mut cb = CodeBuddyLiveState::default();
        emit_conversation_update(
            &state,
            &EventEmitter::Noop,
            AgentType::Codex,
            update,
            None,
            &mut cache,
            &mut cb,
        )
        .await;
    }
    assert!(emitted_native_titles(&state).await.is_empty());
}

/// The read loop drops at most one update per notification, so an agent
/// speaking a protocol codeg can't decode used to put a WARN on the
/// per-streaming-chunk path — under the DEFAULT level, which is how a field
/// report ended up writing 34GB in 8.8h (issue #427). The throttle collapses
/// the burst; this pins the part that must survive it, the tally.
#[test]
fn dropped_update_log_line_reports_what_the_throttle_swallowed() {
    // Leading edge: the plain line, no tally to report yet.
    let first = dropped_update_log_line("idle", &drop_err("unknown variant"), 1);
    assert_eq!(
        first,
        "[ACP] Ignoring unreadable session update (idle): unknown variant"
    );
    // A coalesced line names how many were suppressed and over what window,
    // so the reader can tell "happened once" from "happening constantly".
    let coalesced = dropped_update_log_line("turn", &drop_err("missing field"), 4213);
    assert!(
        coalesced.starts_with("[ACP] Ignoring unreadable session update (turn): missing field"),
        "{coalesced}"
    );
    assert!(coalesced.contains("+4212 more"), "{coalesced}");
    assert!(
        coalesced.contains(&format!("{}s", DROPPED_UPDATE_LOG_WINDOW.as_secs())),
        "{coalesced}"
    );
}

#[test]
fn dropped_update_logging_emits_once_per_window() {
    let mut throttle = LeadingEdgeThrottle::new(DROPPED_UPDATE_LOG_WINDOW);
    let now = std::time::Instant::now();
    // First hit surfaces instantly...
    assert!(throttle.record_at(now, 1).is_some());
    // ...and a chunk-rate burst inside the window emits nothing at all.
    for i in 1..10_000u64 {
        assert!(
            throttle
                .record_at(now + std::time::Duration::from_micros(i * 100), 1)
                .is_none(),
            "burst hit {i} must be suppressed"
        );
    }
    // Past the window, one line carries the whole suppressed tally.
    let summary = throttle
        .record_at(now + DROPPED_UPDATE_LOG_WINDOW, 1)
        .expect("post-window hit emits");
    assert_eq!(summary.occurrences, 10_000);
}

/// gemini-cli's `[MODE_UPDATE] <mode>` prose chunk (`dialect::gemini`) goes
/// out as the mode event and not as reply text, for a mode the session
/// advertised; another agent's identical chunk is its prose.
#[tokio::test]
async fn a_gemini_mode_update_chunk_is_the_mode_event_not_reply_text() {
    for (agent_type, is_mode_switch) in [(AgentType::Gemini, true), (AgentType::ClaudeCode, false)] {
        let state = Arc::new(RwLock::new(SessionState::new(
            "conn-gemini-mode".to_string(),
            agent_type,
            None,
            "main".to_string(),
            None,
        )));
        state.write().await.modes = Some(SessionModeStateInfo {
            current_mode_id: "default".to_string(),
            available_modes: ["default", "autoEdit", "yolo"]
                .into_iter()
                .map(|id| SessionModeInfo {
                    id: id.to_string(),
                    name: id.to_string(),
                    description: None,
                })
                .collect(),
        });
        let update: SessionUpdate = serde_json::from_value(serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "[MODE_UPDATE] yolo"},
        }))
        .unwrap();
        let mut cache = ToolCallOutputCache::default();
        let mut cb = CodeBuddyLiveState::default();
        emit_conversation_update(
            &state,
            &EventEmitter::Noop,
            agent_type,
            update,
            None,
            &mut cache,
            &mut cb,
        )
        .await;
        let events = state.read().await.in_process_events_after(0).unwrap_or_default();
        let switched = events.iter().any(|e| {
            matches!(&e.payload, AcpEvent::ModeChanged { mode_id } if mode_id == "yolo")
        });
        let prose = events
            .iter()
            .any(|e| matches!(e.payload, AcpEvent::ContentDelta { .. }));
        assert_eq!(switched, is_mode_switch, "{agent_type:?}: {events:?}");
        assert_eq!(prose, !is_mode_switch, "{agent_type:?}: {events:?}");
    }
}
