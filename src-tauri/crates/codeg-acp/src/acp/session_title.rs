//! Live ACP session titles.
//!
//! Agents publish a session name through `session_info_update.title`. Codeg
//! used to ignore that field and only adopt a title the next time the
//! conversation was loaded from disk. These helpers extract a usable title
//! from the live notification so the lifecycle worker can write it immediately.
//!
//! This is the ACP path's half. An agent with a native driver sends its titles
//! as session patches.

pub use codeg_history::acp::session_title::*;

use std::sync::Arc;

use codeg_history::acp::agent_messages::begins_like_one;
use tokio::sync::RwLock;

use crate::acp::emit::emit_with_state_built;
use crate::acp::session_state::SessionState;
use crate::acp::types::AcpEvent;
use crate::web::event_bridge::EventEmitter;

/// Emit `title` as this connection's live session title, unless it is a repeat
/// of the last one emitted here.
///
/// Tested, set and applied under ONE write lock, so "only a CHANGED title gets
/// through" is true by construction, not by callers that happen not to
/// overlap.
///
/// The other writer of `last_native_title` is the `ConversationLinked` arm,
/// which is emitted ONLY while the row is still unbound and therefore can never
/// race a title this admits.
///
/// A title published before the first prompt binds the row has nowhere to land
/// and is dropped WITHOUT being remembered, so the same string is still
/// accepted once the row exists.
///
/// The emitted `NativeSessionTitle` reaches `acp::lifecycle`, whose
/// `refresh_auto_title` write is itself a no-op on a user-renamed
/// (`title_locked`) row, on an unchanged value, and once the conversation has
/// gone on in another session — so repeats that do get past the skip-cache
/// still cost nothing and can never overwrite a name the user chose.
///
/// Many agents name a session after its first message. One that an agent wrote
/// to another names nothing.
pub async fn publish_native_title(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    title: String,
) {
    if begins_like_one(&title) {
        return;
    }
    emit_with_state_built(state, emitter, |s| {
        let admit =
            s.conversation_id.is_some() && s.last_native_title.as_deref() != Some(title.as_str());
        admit.then(|| {
            s.last_native_title = Some(title.clone());
            AcpEvent::NativeSessionTitle { title }
        })
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::{native_title_from_session_info, publish_native_title, wire_title};
    use crate::acp::session_state::SessionState;
    use crate::acp::types::AcpEvent;
    use crate::models::agent::AgentType;
    use crate::web::event_bridge::EventEmitter;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    fn title_state(conversation_id: Option<i32>) -> Arc<RwLock<SessionState>> {
        let mut st = SessionState::new(
            "conn-title".to_string(),
            AgentType::CodeBuddy,
            None,
            "win".to_string(),
            None,
        );
        st.conversation_id = conversation_id;
        Arc::new(RwLock::new(st))
    }

    /// Titles emitted on this connection so far, oldest first.
    async fn emitted(state: &Arc<RwLock<SessionState>>) -> Vec<String> {
        state
            .read()
            .await
            .in_process_events_after(0)
            .unwrap_or_default()
            .iter()
            .filter_map(|e| match &e.payload {
                AcpEvent::NativeSessionTitle { title } => Some(title.clone()),
                _ => None,
            })
            .collect()
    }

    /// Kimi's title carries the attachments codeg sent. Cut before it is
    /// shortened, the live title is the one Kimi's history parser reads off
    /// `state.json`; shortened first, it kept the start of the attachment.
    #[test]
    fn kimi_wire_title_is_cut_before_it_is_shortened() {
        let typed = "p".repeat(90);
        let published =
            format!("{typed} <resource uri=\"https://a.test/\">Captured from a web page");
        assert_eq!(
            wire_title(AgentType::KimiCode, Some(&published)).as_deref(),
            Some(typed.as_str())
        );
        assert_eq!(
            wire_title(AgentType::KimiCode, Some(&published)),
            crate::parsers::kimi_code::displayed_session_title(&published)
        );
        // Every other agent's title is read as before.
        assert_eq!(
            wire_title(AgentType::CodeBuddy, Some(&published)),
            native_title_from_session_info(Some(&published))
        );
        assert_eq!(wire_title(AgentType::KimiCode, None), None);
    }

    /// The skip-cache is what keeps repeats cheap: Claude Code
    /// re-emits its `ai-title` record throughout a session (228 identical
    /// copies in one observed transcript) and CodeBuddy re-pushes its fallback
    /// after every prompt. Only a CHANGED name may reach the lifecycle worker.
    #[tokio::test]
    async fn only_a_changed_title_is_emitted() {
        let state = title_state(Some(7));

        publish_native_title(&state, &EventEmitter::Noop, "Fix the login flow".into()).await;
        publish_native_title(&state, &EventEmitter::Noop, "Fix the login flow".into()).await;
        publish_native_title(&state, &EventEmitter::Noop, "Fix the signup flow".into()).await;

        assert_eq!(
            emitted(&state).await,
            vec![
                "Fix the login flow".to_string(),
                "Fix the signup flow".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn a_message_between_agents_names_nothing() {
        let state = title_state(Some(7));
        for title in [
            "You are session 10207. Session 10198 (Login) gave you the task...",
            "<codeg-report session_id=\"10207\" title=\"UI\" status=\"completed\"> Done",
        ] {
            publish_native_title(&state, &EventEmitter::Noop, title.into()).await;
        }
        publish_native_title(&state, &EventEmitter::Noop, "Build the page".into()).await;
        assert_eq!(emitted(&state).await, vec!["Build the page".to_string()]);
    }

    /// A title published before the first prompt binds the row has nowhere to
    /// land, so it is dropped — and deliberately NOT remembered, or the retry
    /// that follows `ConversationLinked` would be swallowed and the row would
    /// keep its fallback name for the rest of the connection.
    #[tokio::test]
    async fn a_title_dropped_while_unbound_does_not_poison_the_cache() {
        let state = title_state(None);

        publish_native_title(&state, &EventEmitter::Noop, "Fix the login flow".into()).await;
        assert!(emitted(&state).await.is_empty(), "no row to write to yet");
        assert!(
            state.read().await.last_native_title.is_none(),
            "a dropped title must not poison the skip-cache"
        );

        state
            .write()
            .await
            .apply_event(&AcpEvent::ConversationLinked {
                conversation_id: 7,
                folder_id: 1,
                parent_conversation_id: None,
            });

        publish_native_title(&state, &EventEmitter::Noop, "Fix the login flow".into()).await;
        assert_eq!(
            emitted(&state).await,
            vec!["Fix the login flow".to_string()],
            "the same title must be accepted once the row exists"
        );
    }

    #[test]
    fn rejects_missing_and_blank() {
        assert_eq!(native_title_from_session_info(None), None);
        assert_eq!(native_title_from_session_info(Some("")), None);
        assert_eq!(native_title_from_session_info(Some("   ")), None);
        assert_eq!(native_title_from_session_info(Some("\n\t")), None);
    }

    #[test]
    fn trims_and_keeps_a_real_title() {
        assert_eq!(
            native_title_from_session_info(Some("  Fix login flow  ")).as_deref(),
            Some("Fix login flow")
        );
    }

    /// JetBrains AIR archives a Claude session by prefixing its stored title
    /// with `[archived] `; claude-agent-acp 0.89.0 drops one such marker from
    /// the title it publishes to codeg, and an older adapter does not. Either
    /// way codeg shows the title without any, by AIR's own rule.
    #[test]
    fn drops_the_air_archive_markers() {
        for (raw, shown) in [
            ("[archived] Fix login flow", "Fix login flow"),
            ("  [archived]\t\n Fix login flow ", "Fix login flow"),
            ("[archived] [archived] Fix login flow", "Fix login flow"),
            ("[archived] [archived]", "[archived]"),
            // Not a marker: nothing after it, or no white space before the title.
            ("[archived]", "[archived]"),
            ("[archived]   ", "[archived]"),
            ("[archived]Fix login flow", "[archived]Fix login flow"),
            ("Fix [archived] login flow", "Fix [archived] login flow"),
        ] {
            assert_eq!(
                native_title_from_session_info(Some(raw)).as_deref(),
                Some(shown),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn caps_at_parser_title_length() {
        let long = "a".repeat(150);
        let got = native_title_from_session_info(Some(&long)).unwrap();
        assert_eq!(got, crate::parsers::truncate_str(&long, 100));
        assert!(got.ends_with("..."));
    }

    /// The wire's normalization is the transcript reader's, so a title reads
    /// the same whichever producer delivers it.
    ///
    /// Asserting against the transcript helper rather than a literal is the
    /// point — a future change to either cap has to change both.
    #[test]
    fn agrees_with_the_transcript_producer_on_normalization() {
        for raw in [
            "  Fix login flow  ",
            "a",
            &"b".repeat(100),
            &"c".repeat(101),
            &format!("  {}  ", "d".repeat(150)),
            "[archived] Fix login flow",
            "[archived] [archived] Fix login flow",
            "[archived]\u{3000}Fix login flow",
            "[archived] \u{3000}Fix login flow",
            &format!("[archived] {}", "e".repeat(150)),
        ] {
            for (record_type, field) in [("ai-title", "aiTitle"), ("custom-title", "customTitle")] {
                let record = serde_json::json!({ "type": record_type, field: raw });
                let (mut custom, mut ai) = (None, None);
                crate::parsers::claude::capture_title_record(
                    &record,
                    record_type,
                    &mut custom,
                    &mut ai,
                );
                assert_eq!(
                    native_title_from_session_info(Some(raw)),
                    custom.or(ai),
                    "wire and transcript producers disagree on {raw:?} ({record_type})"
                );
            }
        }
    }

    /// claude-agent-acp 0.89.0 removes one archive marker before it publishes,
    /// so the wire hands codeg the transcript's title minus that marker. It
    /// reads like the transcript's only if normalizing a normalized title
    /// changes nothing: the record keeps
    /// `[archived] [archived] X`, the wire carries `[archived] X`, and both
    /// must read `X`.
    #[test]
    fn a_title_the_adapter_already_unmarked_reads_the_same() {
        let record = serde_json::json!({
            "type": "custom-title",
            "customTitle": "[archived] [archived] Fix login flow",
        });
        let (mut custom, mut ai) = (None, None);
        crate::parsers::claude::capture_title_record(&record, "custom-title", &mut custom, &mut ai);
        let published_by_0_89 = "[archived] Fix login flow";
        assert_eq!(
            native_title_from_session_info(Some(published_by_0_89)),
            custom
        );
        assert_eq!(custom.as_deref(), Some("Fix login flow"));

        for raw in [
            "[archived] Fix login flow",
            "[archived] [archived] Fix login flow",
            "[archived]",
            "[archived] [archived]",
            "  [archived]\t\u{3000}Fix  ",
            &format!("[archived] {}", "f".repeat(150)),
        ] {
            let once = native_title_from_session_info(Some(raw)).expect("a title");
            assert_eq!(
                native_title_from_session_info(Some(&once)).as_deref(),
                Some(once.as_str()),
                "{raw:?}"
            );
        }
    }
}
