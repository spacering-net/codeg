//! The conversations a turn ended in.

use std::collections::HashMap;
use std::time::Duration;

use tokio::time::Instant;

use crate::acp::manager::ConnectionManager;
use crate::acp::types::{AcpEvent, ConnectionStatus, EventEnvelope};

/// The conversations whose last turn ended, each until it was quiet for a
/// while: an agent writes its transcript a little after it says that it is
/// done, and the next turn may begin at once.
pub(super) struct TurnEnds {
    quiet: Duration,
    /// The conversation of each connection. Whoever ends a turn may drop its
    /// connection on hearing so (the to-do tasks do), before this has heard.
    linked: HashMap<String, i32>,
    /// When each will have been quiet for long enough.
    quiet_at: HashMap<i32, Instant>,
}

impl TurnEnds {
    pub(super) fn new(quiet: Duration) -> Self {
        Self {
            quiet,
            linked: HashMap::new(),
            quiet_at: HashMap::new(),
        }
    }

    pub(super) async fn hear(&mut self, manager: &ConnectionManager, event: &EventEnvelope) {
        let connection_id = &event.connection_id;
        match &event.payload {
            AcpEvent::ConversationLinked {
                conversation_id, ..
            } => {
                self.linked.insert(connection_id.clone(), *conversation_id);
            }
            AcpEvent::TurnComplete { .. } => {
                let live = match manager.get_state(connection_id).await {
                    Some(state) => state.read().await.conversation_id,
                    None => None,
                };
                let conversation_id = live.or_else(|| self.linked.get(connection_id).copied());
                if let Some(conversation_id) = conversation_id {
                    self.quiet_at
                        .insert(conversation_id, Instant::now() + self.quiet);
                }
            }
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected,
            } => {
                self.linked.remove(connection_id);
            }
            _ => {}
        }
    }

    /// When [`Self::take_quiet`] has something next.
    pub(super) fn next(&self) -> Option<Instant> {
        self.quiet_at.values().min().copied()
    }

    /// Those that are quiet now, the first to be ahead.
    pub(super) fn take_quiet(&mut self) -> Vec<i32> {
        let now = Instant::now();
        let mut quiet: Vec<(Instant, i32)> = self
            .quiet_at
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(id, at)| (*at, *id))
            .collect();
        quiet.sort_unstable();
        quiet
            .into_iter()
            .map(|(_, id)| {
                self.quiet_at.remove(&id);
                id
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::agent::AgentType;
    use crate::web::event_bridge::EventEmitter;

    const QUIET: Duration = Duration::from_secs(5);

    fn event(connection_id: &str, payload: AcpEvent) -> EventEnvelope {
        EventEnvelope {
            seq: 1,
            connection_id: connection_id.to_owned(),
            payload,
        }
    }

    fn linked(connection_id: &str, conversation_id: i32) -> EventEnvelope {
        event(
            connection_id,
            AcpEvent::ConversationLinked {
                conversation_id,
                folder_id: 1,
                parent_conversation_id: None,
                parent_tool_use_id: None,
            },
        )
    }

    fn turn_ended(connection_id: &str) -> EventEnvelope {
        event(
            connection_id,
            AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "session".to_owned(),
                stop_reason: "end_turn".to_owned(),
                agent_type: "claude_code".to_owned(),
            },
        )
    }

    fn disconnected(connection_id: &str) -> EventEnvelope {
        event(
            connection_id,
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected,
            },
        )
    }

    async fn connect(manager: &ConnectionManager, id: &str, conversation_id: Option<i32>) {
        manager
            .insert_test_connection(id, AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        let state = manager.get_state(id).await.expect("the connection");
        state.write().await.conversation_id = conversation_id;
    }

    #[tokio::test(start_paused = true)]
    async fn a_conversation_is_taken_once_it_was_quiet() {
        let manager = ConnectionManager::new();
        connect(&manager, "a", Some(1)).await;
        connect(&manager, "b", Some(2)).await;
        connect(&manager, "unlinked", None).await;
        let mut ends = TurnEnds::new(QUIET);
        for id in ["a", "b", "unlinked", "nobody"] {
            ends.hear(&manager, &turn_ended(id)).await;
        }
        tokio::time::advance(Duration::from_secs(4)).await;
        assert!(ends.take_quiet().is_empty());
        // Another turn ended in the first: that quiet begins again.
        ends.hear(&manager, &turn_ended("a")).await;
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(ends.next(), Some(Instant::now()));
        assert_eq!(ends.take_quiet(), [2]);
        tokio::time::advance(Duration::from_secs(4)).await;
        assert_eq!(ends.take_quiet(), [1]);
        assert_eq!(ends.next(), None);
    }

    /// The to-do task engine drops a connection the moment its turn ends.
    #[tokio::test(start_paused = true)]
    async fn a_turn_whose_connection_is_gone_is_heard() {
        let manager = ConnectionManager::new();
        connect(&manager, "a", Some(1)).await;
        let mut ends = TurnEnds::new(QUIET);
        ends.hear(&manager, &linked("a", 1)).await;
        manager.connections.lock().await.remove("a");
        ends.hear(&manager, &turn_ended("a")).await;
        ends.hear(&manager, &disconnected("a")).await;
        tokio::time::advance(QUIET).await;
        assert_eq!(ends.take_quiet(), [1]);
        // Nothing is kept of a connection that ended.
        assert!(ends.linked.is_empty());
    }
}
