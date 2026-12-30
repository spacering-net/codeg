use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Instant;

use chrono::{DateTime, Utc};

use crate::acp::types::PermissionOptionInfo;
use crate::chat_channel::types::{ChannelMessageTarget, SentMessageId};
use crate::models::agent::AgentType;

pub struct PendingPermission {
    pub request_id: String,
    pub tool_description: String,
    pub options: Vec<PermissionOptionInfo>,
    pub sent_message_id: Option<SentMessageId>,
}

pub struct ActiveSession {
    pub channel_id: i32,
    pub sender_id: String,
    pub target: ChannelMessageTarget,
    pub conversation_id: i32,
    pub connection_id: String,
    pub agent_type: AgentType,
    pub content_buffer: String,
    pub tool_calls: Vec<String>,
    /// Stores raw_input by tool_call_id for detail extraction on completion.
    pub tool_call_inputs: HashMap<String, String>,
    /// `tool_call_id`s of delegations whose terminal result line was already
    /// rendered to the channel. The dedup marker for async delegation: the
    /// result can surface via the terminal `ToolCallUpdate` OR the
    /// `DelegationCompleted` event (whichever fires for a given task), and this
    /// set guarantees exactly one result line. Kept separate from
    /// `tool_call_inputs` because that map is re-populated by every `raw_input`
    /// update and so can't serve as a one-shot token. Cleared with the session.
    pub delegation_rendered: HashSet<String>,
    pub last_flushed: Instant,
    pub pending_prompt: Option<String>,
    /// What the chat was told of the conversation's stop, while that waits or
    /// asks: the attempt that stopped, and until when it waits.
    pub told_stop: Option<(String, Option<DateTime<Utc>>)>,
    pub permission_pending: Option<PendingPermission>,
}

impl ActiveSession {
    /// A chat's session on `connection_id`, with nothing under way.
    pub fn new(
        channel_id: i32,
        sender_id: String,
        target: ChannelMessageTarget,
        conversation_id: i32,
        connection_id: String,
        agent_type: AgentType,
    ) -> Self {
        Self {
            channel_id,
            sender_id,
            target,
            conversation_id,
            connection_id,
            agent_type,
            content_buffer: String::new(),
            tool_calls: Vec::new(),
            tool_call_inputs: HashMap::new(),
            delegation_rendered: HashSet::new(),
            last_flushed: Instant::now(),
            pending_prompt: None,
            told_stop: None,
            permission_pending: None,
        }
    }

    /// Whether this is the session of `sender_id`'s chat at `target` in
    /// `conversation_id`. A topic is one chat for everybody in it; elsewhere
    /// each sender has their own.
    fn is_of(&self, conversation_id: i32, target: &ChannelMessageTarget, sender_id: &str) -> bool {
        self.conversation_id == conversation_id
            && self.target.matches_thread(target)
            && (target.is_telegram_forum_topic() || self.sender_id == sender_id)
    }
}

/// How many removed sessions [`SessionBridge`] keeps the conversation of.
/// Entries normally go when the global event subscriber reaches the
/// connection's `Disconnected`; the cap only bounds the ones it never sees
/// (a `Lagged` gap, or a removal that lands after that event).
const ENDED_SESSIONS_CAP: usize = 256;

/// The connections an IM channel session drives right now (plan deltas
/// D11): such a session is under the channel's own permission policy
/// (`auto_approve`, `/approve`, `/deny`), so the extensions' permission hook
/// does not run for it.
///
/// Kept apart from the [`SessionBridge`] (which sits behind an async mutex
/// held across IM sends) so the permission seam can ask synchronously: its
/// own lock is a leaf, held only for one set operation.
#[derive(Clone, Default)]
pub struct ImConnections(Arc<RwLock<HashSet<String>>>);

impl ImConnections {
    /// Whether an IM channel session drives `connection_id`.
    pub fn contains(&self, connection_id: &str) -> bool {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(connection_id)
    }

    fn insert(&self, connection_id: &str) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(connection_id.to_owned());
    }

    fn remove(&self, connection_id: &str) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(connection_id);
    }
}

impl crate::acp::ext_bridge::ExplicitPermissionPolicy for ImConnections {
    fn governs(&self, connection_id: &str) -> bool {
        self.contains(connection_id)
    }
}

#[derive(Default)]
pub struct SessionBridge {
    sessions: HashMap<String, ActiveSession>,
    /// The live sessions' connection ids, readable without the bridge's lock.
    connections: ImConnections,
    /// Conversation of each session removed while its connection may still
    /// have events queued for a slower bus subscriber. The session relay
    /// removes a session on a terminal error; the global event subscriber can
    /// be seconds behind it (it awaits IM sends inline) and still needs to
    /// know which conversation that error belongs to.
    ended: HashMap<String, i32>,
    ended_order: VecDeque<String>,
}

impl SessionBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// A bridge that keeps `connections` in step with its live sessions.
    pub fn with_connections(connections: ImConnections) -> Self {
        Self {
            connections,
            ..Self::default()
        }
    }

    /// A conversation is one chat's: `session` takes it from the one that has it
    /// on another connection. That one doesn't follow it any more.
    pub fn register(&mut self, connection_id: String, session: ActiveSession) {
        let taken = self
            .sessions
            .iter()
            .find(|(on, s)| s.conversation_id == session.conversation_id && **on != connection_id)
            .map(|(on, _)| on.clone());
        if let Some(on) = taken {
            self.remove(&on);
        }
        self.forget_ended(&connection_id);
        self.connections.insert(&connection_id);
        self.sessions.insert(connection_id, session);
    }

    pub fn remove(&mut self, connection_id: &str) -> Option<ActiveSession> {
        let removed = self.sessions.remove(connection_id);
        if let Some(session) = &removed {
            self.connections.remove(connection_id);
            if self
                .ended
                .insert(connection_id.to_string(), session.conversation_id)
                .is_none()
            {
                self.ended_order.push_back(connection_id.to_string());
            }
            while self.ended_order.len() > ENDED_SESSIONS_CAP {
                if let Some(oldest) = self.ended_order.pop_front() {
                    self.ended.remove(&oldest);
                }
            }
        }
        removed
    }

    /// The conversation of `from`'s session goes on at `to`, a connection of
    /// `agent_type`, and the session with it. What `from` had under way, a
    /// turn's text or a question to the user, ended there.
    pub fn follow(
        &mut self,
        from: &str,
        to: &str,
        agent_type: AgentType,
    ) -> Option<&ActiveSession> {
        let left = self.remove(from)?;
        let session = ActiveSession {
            pending_prompt: left.pending_prompt,
            ..ActiveSession::new(
                left.channel_id,
                left.sender_id,
                left.target,
                left.conversation_id,
                to.to_owned(),
                agent_type,
            )
        };
        self.register(to.to_owned(), session);
        self.get(to)
    }

    /// The connection `sender_id`'s chat at `target` is in `conversation_id`
    /// on.
    pub fn connection_in(
        &self,
        conversation_id: i32,
        target: &ChannelMessageTarget,
        sender_id: &str,
    ) -> Option<String> {
        self.sessions
            .values()
            .find(|s| s.is_of(conversation_id, target, sender_id))
            .map(|s| s.connection_id.clone())
    }

    /// Whether `connection_id`, on which `conversation_id` is open, is driven by
    /// another chat than `sender_id`'s at `target`: its answers go there, and its
    /// requests are answered by that one's settings. That chat may not have been
    /// told yet that its conversation went there.
    pub fn is_anothers(
        &self,
        connection_id: &str,
        conversation_id: i32,
        target: &ChannelMessageTarget,
        sender_id: &str,
    ) -> bool {
        let mut sessions = self.sessions.values();
        self.get(connection_id)
            .or_else(|| sessions.find(|s| s.conversation_id == conversation_id))
            .is_some_and(|s| !s.is_of(conversation_id, target, sender_id))
    }

    /// The conversation a connection's chat session belongs to — the live
    /// session's, or that of one removed since (see `ended`).
    pub fn conversation_id_of(&self, connection_id: &str) -> Option<i32> {
        self.sessions
            .get(connection_id)
            .map(|session| session.conversation_id)
            .or_else(|| self.ended.get(connection_id).copied())
    }

    /// Drop what is kept of a removed session; called once its connection's
    /// last event has been handled.
    pub fn forget_ended(&mut self, connection_id: &str) {
        if self.ended.remove(connection_id).is_some() {
            self.ended_order.retain(|id| id != connection_id);
        }
    }

    pub fn get(&self, connection_id: &str) -> Option<&ActiveSession> {
        self.sessions.get(connection_id)
    }

    pub fn get_mut(&mut self, connection_id: &str) -> Option<&mut ActiveSession> {
        self.sessions.get_mut(connection_id)
    }

    pub fn in_conversation_mut(&mut self, conversation_id: i32) -> Option<&mut ActiveSession> {
        self.sessions
            .values_mut()
            .find(|s| s.conversation_id == conversation_id)
    }

    pub fn find_by_target(&self, target: &ChannelMessageTarget) -> Option<&ActiveSession> {
        self.sessions
            .values()
            .find(|s| s.target.matches_thread(target))
    }

    pub fn find_by_sender_mut(
        &mut self,
        channel_id: i32,
        sender_id: &str,
    ) -> Option<&mut ActiveSession> {
        self.sessions
            .values_mut()
            .find(|s| s.channel_id == channel_id && s.sender_id == sender_id)
    }

    pub fn find_by_target_mut(
        &mut self,
        target: &ChannelMessageTarget,
    ) -> Option<&mut ActiveSession> {
        self.sessions
            .values_mut()
            .find(|s| s.target.matches_thread(target))
    }

    pub fn all_sessions(&self) -> impl Iterator<Item = &ActiveSession> {
        self.sessions.values()
    }

    pub fn all_sessions_mut(&mut self) -> impl Iterator<Item = &mut ActiveSession> {
        self.sessions.values_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(conversation_id: i32) -> ActiveSession {
        ActiveSession::new(
            1,
            "u".into(),
            ChannelMessageTarget::channel(1),
            conversation_id,
            String::new(),
            AgentType::ClaudeCode,
        )
    }

    #[test]
    fn a_removed_session_keeps_its_conversation_until_forgotten() {
        let mut bridge = SessionBridge::new();
        bridge.register("c1".into(), session(7));
        assert_eq!(bridge.conversation_id_of("c1"), Some(7));

        assert!(bridge.remove("c1").is_some());
        assert!(bridge.get("c1").is_none(), "the session itself is gone");
        assert_eq!(bridge.conversation_id_of("c1"), Some(7));

        bridge.forget_ended("c1");
        assert_eq!(bridge.conversation_id_of("c1"), None);
        assert!(bridge.ended_order.is_empty());
    }

    #[test]
    fn registering_again_clears_the_kept_conversation() {
        let mut bridge = SessionBridge::new();
        bridge.register("c1".into(), session(7));
        bridge.remove("c1");
        bridge.register("c1".into(), session(8));
        assert_eq!(bridge.conversation_id_of("c1"), Some(8));
        bridge.remove("c1");
        assert_eq!(bridge.conversation_id_of("c1"), Some(8));
        assert_eq!(bridge.ended_order.len(), 1);
    }

    #[test]
    fn kept_conversations_are_capped_oldest_first() {
        let mut bridge = SessionBridge::new();
        for i in 0..(ENDED_SESSIONS_CAP + 3) {
            let id = format!("c{i}");
            bridge.register(id.clone(), session(i as i32));
            bridge.remove(&id);
        }
        assert_eq!(bridge.ended.len(), ENDED_SESSIONS_CAP);
        assert_eq!(bridge.conversation_id_of("c0"), None);
        assert_eq!(bridge.conversation_id_of("c2"), None);
        assert_eq!(bridge.conversation_id_of("c3"), Some(3));
    }

    #[test]
    fn im_connections_follow_the_live_sessions() {
        use crate::acp::ext_bridge::ExplicitPermissionPolicy;

        let connections = ImConnections::default();
        let mut bridge = SessionBridge::with_connections(connections.clone());
        assert!(!connections.governs("c1"));
        bridge.register("c1".into(), session(7));
        assert!(connections.governs("c1"));
        assert!(!connections.governs("c2"));
        bridge.remove("c1");
        assert!(
            !connections.governs("c1"),
            "an ended session no longer governs"
        );
        bridge.remove("c1");
        assert!(!connections.governs("c1"));
    }

    /// The chat stays in its conversation when that goes on elsewhere; what
    /// the connection it left had under way doesn't come along.
    #[test]
    fn a_session_follows_its_conversation_to_another_connection() {
        let connections = ImConnections::default();
        let mut bridge = SessionBridge::with_connections(connections.clone());
        bridge.register(
            "a".into(),
            ActiveSession {
                connection_id: "a".into(),
                content_buffer: "half a sen".into(),
                pending_prompt: Some("the task".into()),
                permission_pending: Some(PendingPermission {
                    request_id: "r".into(),
                    tool_description: "Bash".into(),
                    options: Vec::new(),
                    sent_message_id: None,
                }),
                ..session(7)
            },
        );
        let target = ChannelMessageTarget::channel(1);
        let on = |bridge: &SessionBridge| bridge.connection_in(7, &target, "u");
        assert_eq!(on(&bridge).as_deref(), Some("a"));

        let session = bridge.follow("a", "b", AgentType::Codex).expect("on a");
        assert_eq!(session.conversation_id, 7);
        assert_eq!(session.agent_type, AgentType::Codex);
        assert_eq!(session.pending_prompt.as_deref(), Some("the task"));
        assert!(session.content_buffer.is_empty() && session.permission_pending.is_none());

        assert_eq!(on(&bridge).as_deref(), Some("b"));
        assert!(bridge.get("a").is_none() && !connections.contains("a"));
        assert!(connections.contains("b"));
        // What "a" said last still belongs to the conversation.
        assert_eq!(bridge.conversation_id_of("a"), Some(7));
        assert!(bridge.follow("a", "c", AgentType::Codex).is_none());
    }

    /// The conversation, the place and the sender make a chat; a topic is one
    /// for everybody in it.
    #[test]
    fn a_connection_is_driven_by_one_chat() {
        let topic = |key: &str| ChannelMessageTarget::telegram_forum_topic(1, "-100", key);
        let mut bridge = SessionBridge::new();
        let channel = ChannelMessageTarget::channel(1);
        let in_topic = ActiveSession {
            target: topic("2"),
            ..session(8)
        };
        for (on, session) in [("c", session(7)), ("t", in_topic)] {
            let connection_id = on.to_string();
            bridge.register(
                on.into(),
                ActiveSession {
                    connection_id,
                    ..session
                },
            );
        }
        for (on, conversation, target, sender, own) in [
            ("c", 7, &channel, "u", true),
            ("c", 7, &channel, "v", false),
            ("c", 8, &channel, "u", false),
            ("c", 7, &topic("2"), "u", false),
            ("t", 8, &topic("2"), "v", true),
            ("t", 8, &topic("3"), "u", false),
            // The conversation went there, and its chat wasn't told yet.
            ("next", 7, &channel, "u", true),
            ("next", 7, &channel, "v", false),
        ] {
            let anothers = bridge.is_anothers(on, conversation, target, sender);
            assert_eq!(anothers, !own, "{on} {conversation} {target:?} {sender}");
        }
        // One no chat drives is nobody's.
        assert!(!bridge.is_anothers("other", 9, &channel, "u"));
        assert_eq!(bridge.connection_in(7, &channel, "v"), None);
        assert_eq!(bridge.connection_in(8, &topic("2"), "v").as_deref(), Some("t"));
    }

    /// Another chat resumed the conversation where it went, before the first
    /// one was told: that one doesn't take it back when it is.
    #[test]
    fn a_conversation_another_chat_took_over_is_not_followed() {
        let connections = ImConnections::default();
        let mut bridge = SessionBridge::with_connections(connections.clone());
        bridge.register("a".into(), session(7));
        bridge.register("elsewhere".into(), session(8));
        let theirs = ActiveSession {
            sender_id: "v".into(),
            ..session(7)
        };
        bridge.register("b".into(), theirs);
        assert!(!connections.contains("a"));

        assert!(bridge.follow("a", "b", AgentType::Codex).is_none());
        assert_eq!(bridge.get("b").expect("still there").sender_id, "v");
        assert!(bridge.get("elsewhere").is_some());
    }

    #[test]
    fn removing_an_unknown_connection_keeps_nothing() {
        let mut bridge = SessionBridge::new();
        assert!(bridge.remove("nope").is_none());
        assert!(bridge.ended.is_empty());
    }
}
