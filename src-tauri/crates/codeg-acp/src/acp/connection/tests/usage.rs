//! Tests of the `usage` area.

use super::*;

/// claude-agent-acp 0.117.0's `quota/status_update` params: the empty
/// snapshot a gateway login has (measured), and a subscription's, whose
/// windows reach the usage mapping whole. Any shape must parse — a typed
/// handler that fails drops the frame with `Handler errored`.
#[test]
fn quota_status_update_keeps_the_snapshot_for_the_usage_page() {
    let notif: QuotaStatusUpdateNotification =
        serde_json::from_value(serde_json::json!({"pools": []})).unwrap();
    let empty = serde_json::Value::Object(notif.status);
    assert!(crate::usage_limits::sources::claude::quota_windows(&empty).is_empty());
    let notif: QuotaStatusUpdateNotification = serde_json::from_value(serde_json::json!({
        "pools": [{"poolId": "plan", "label": "Plan usage", "state": "available",
                   "meters": [{"meterId": "five_hour", "usedPercent": 12.5}]}],
        "_meta": {"future": true}
    }))
    .unwrap();
    let windows = crate::usage_limits::sources::claude::quota_windows(
        &serde_json::Value::Object(notif.status),
    );
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].id, "five_hour");
    assert_eq!(windows[0].used_percent, 12.5);
    let odd: QuotaStatusUpdateNotification =
        serde_json::from_value(serde_json::json!({"pools": "later"})).unwrap();
    assert!(odd.status.contains_key("pools"));
}

#[tokio::test]
async fn custom_prompt_response_usage_reaches_history_without_counting_context_occupancy() {
    use crate::parsers::AgentParser as _;
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        let agent_type = AgentType::custom("usage-fixture").unwrap();
        let usage = serde_json::from_value(serde_json::json!({
            "inputTokens":11,"outputTokens":7,"cachedReadTokens":101,
            "cachedWriteTokens":17,"thoughtTokens":5,"totalTokens":136
        })).unwrap();
        let mut lp = CustomLoop::start_with_usages(agent_type, vec![
            vec![custom_update(serde_json::json!({"sessionUpdate":"usage_update","used":9000,"size":131072})), custom_text("first")],
            vec![custom_text("without counters")],
        ], vec![Some(usage), None]).await;
        lp.run_turn("one", "first").await;
        let parser = || crate::parsers::acp_native::AcpNativeParser::new_in(
            agent_type, crate::paths::codeg_acp_transcripts_root(),
        );
        let first = parser().get_conversation("s1").unwrap();
        let usage = first.turns[1].usage.as_ref().unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens, usage.cache_read_input_tokens, usage.cache_creation_input_tokens), (11, 7, 101, 17));
        assert_eq!(first.session_stats.as_ref().unwrap().total_tokens, Some(136));
        assert_eq!(first.session_stats.as_ref().unwrap().context_window_used_tokens, Some(9000));
        lp.run_turn("two", "without counters").await;
        let second = parser().get_conversation("s1").unwrap();
        assert!(second.turns[3].usage.is_none());
        assert_eq!(second.session_stats.unwrap().total_tokens, Some(136));
        lp.shutdown().await;
    }).await;
}

#[tokio::test]
async fn unsupported_prompt_response_usage_is_not_recorded_as_per_turn_spend() {
    let home = tempfile::tempdir().unwrap();
    let home_str = home.path().to_string_lossy().into_owned();
    temp_env::async_with_vars([("CODEG_HOME", Some(home_str.as_str()))], async {
        for agent_type in [AgentType::CommandCode, AgentType::Trae] {
            let usage = |tokens| serde_json::from_value(serde_json::json!({
                "inputTokens":tokens,"outputTokens":0,"cachedReadTokens":100,"totalTokens":tokens,
            })).unwrap();
            let mut lp = CustomLoop::start_with_usages(agent_type, vec![
                vec![custom_text("first")], vec![custom_text("second")], vec![custom_text("third")],
            ], vec![Some(usage(1000)), Some(usage(2000)), Some(usage(3000))]).await;
            lp.run_turn("one", "first").await;
            lp.run_turn("two", "second").await;
            lp.run_turn("three", "third").await;
            let raw = crate::acp_transcript::read_transcript(registry::registry_id_for(agent_type), "s1");
            let ends: Vec<_> = raw.entries.iter().filter(|e| e.k == crate::acp_transcript::EntryKind::TurnEnd).collect();
            assert_eq!(ends.len(), 3, "{agent_type}");
            assert!(ends.iter().all(|e| e.p.get("usage").is_none()), "{agent_type}");
            lp.shutdown().await;
        }
    }).await;
}
