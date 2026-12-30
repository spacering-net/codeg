//! What the search over conversations answers (`conversation_search*`,
//! `conversation_find`). Mirrored in `src/lib/api/conversation-search.ts`.

use chrono::{DateTime, Utc};
use codeg_protocol::agent::ItemId;
use serde::{Deserialize, Serialize};

use crate::models::{AgentType, DbConversationSummary};

/// The match in an excerpt stands between these.
pub const MARK_OPEN: char = '\u{2}';
pub const MARK_CLOSE: char = '\u{3}';

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConversationSearchQuery {
    pub query: String,
    /// All folders when absent or empty.
    #[serde(default)]
    pub folder_ids: Option<Vec<i32>>,
    /// All agents when absent or empty.
    #[serde(default)]
    pub agent_types: Option<Vec<AgentType>>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Whose words a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchRole {
    /// The user's.
    Owner,
    Agent,
    /// What Codeg sent for a task, an automation or an assistant.
    Prompt,
}

/// The best place in a conversation where the words are.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationSearchMatch {
    /// Names the message to `conversation_search_locate`.
    pub match_id: i64,
    pub role: SearchRole,
    pub excerpt: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationSearchHit {
    pub conversation: DbConversationSummary,
    pub title_matched: bool,
    /// None when only the title has the words.
    pub best: Option<ConversationSearchMatch>,
    /// The messages that have them.
    pub matches: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSearchStatus {
    pub enabled: bool,
    /// Many conversations are still to be read: results may be missing.
    pub building: bool,
    pub done: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ConversationSearchResults {
    pub hits: Vec<ConversationSearchHit>,
    /// More conversations match than are listed.
    pub more: bool,
    pub status: ConversationSearchStatus,
}

/// Where a message stands in the transcript that is shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationPlace {
    /// Counts turns from the start, as `OlderCursor.before` does.
    pub turn_index: u32,
    pub item_id: ItemId,
}

/// A message of the shown transcript that has the words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationFindMatch {
    pub place: ConversationPlace,
    /// Never `prompt`: the transcript doesn't tell.
    pub role: SearchRole,
    /// How often.
    pub count: u32,
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    /// The samples `src/lib/api/conversation-search.test.ts` reads too.
    macro_rules! sample {
        ($name:literal) => {
            serde_json::from_str::<Value>(include_str!(concat!(
                "../../../codeg-protocol/tests/fixtures/conversation-search/",
                $name
            )))
            .expect($name)
        };
    }

    #[test]
    fn what_goes_over_the_wire_is_as_the_samples_have_it() {
        let place = sample!("place.json");
        let read: ConversationPlace = serde_json::from_value(place.clone()).expect("place");
        assert_eq!(serde_json::to_value(&read).expect("json"), place);

        let found = sample!("find.json");
        let read: Vec<ConversationFindMatch> =
            serde_json::from_value(found.clone()).expect("matches");
        assert_eq!(serde_json::to_value(&read).expect("json"), found);

        let results = sample!("results.json");
        let best: ConversationSearchMatch =
            serde_json::from_value(results["hits"][0]["best"].clone()).expect("best");
        assert_eq!(best.excerpt.matches(MARK_OPEN).count(), 1);
        assert_eq!(best.excerpt.matches(MARK_CLOSE).count(), 1);
        let status: ConversationSearchStatus =
            serde_json::from_value(results["status"].clone()).expect("status");
        let written = ConversationSearchResults {
            hits: Vec::new(),
            more: true,
            status,
        };
        let mut expected = results;
        expected["hits"] = Value::Array(Vec::new());
        assert_eq!(serde_json::to_value(&written).expect("json"), expected);
    }
}
