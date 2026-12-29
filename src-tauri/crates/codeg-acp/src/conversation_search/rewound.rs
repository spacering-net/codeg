//! A rewind in Codeg takes what it cut out of the search at once.

use chrono::{DateTime, Utc};
use codeg_protocol::agent::ItemId;

use crate::acp::session_state::Transcript;
use crate::db::service::conversation_search_service;
use crate::db::AppDatabase;
use crate::driver::shell::ConnectionShell;

/// The items a transcript showed before a rewind, with their times.
pub(crate) struct Shown(Vec<(ItemId, DateTime<Utc>)>);

impl Shown {
    pub(crate) fn of(shell: &ConnectionShell) -> Self {
        shell.read_transcript(Self::read)
    }

    fn read(transcript: &Transcript) -> Self {
        Self(
            transcript
                .items()
                .filter_map(|item| Some((item.id.clone(), item.at?)))
                .collect(),
        )
    }

    /// How many of these `now` still has. A rewind cuts the end off, and an
    /// agent may cut more than from the message that was edited: Codex reverts
    /// whole turns. What it left can have another id: Pi goes on in a new
    /// session, and names the items after it.
    fn left(&self, now: &Self) -> usize {
        let same = |((id, at), (id_now, at_now)): &(&(ItemId, _), &(ItemId, _))| {
            id == id_now || at == at_now
        };
        self.0.iter().zip(&now.0).take_while(same).count()
    }

    /// The conversation was rewound to what `shell` shows now. The rewind is
    /// done either way: an error is only logged.
    pub(crate) async fn forget_what_went(
        self,
        shell: &ConnectionShell,
        db: &AppDatabase,
        conversation_id: i32,
    ) {
        let now = Self::of(shell);
        let (left, cut) = self.0.split_at(self.left(&now));
        let Some(at) = cut.iter().map(|(_, at)| *at).min() else {
            return;
        };
        let cut: Vec<&str> = cut.iter().map(|(id, _)| id.as_str()).collect();
        let renamed: Vec<(&str, &str)> = left
            .iter()
            .zip(&now.0)
            .filter(|((id, _), (id_now, _))| id != id_now)
            .map(|((id, _), (id_now, _))| (id.as_str(), id_now.as_str()))
            .collect();
        let forgotten = conversation_search_service::forget_from(
            &db.conn,
            conversation_id,
            at,
            &cut,
            &renamed,
        );
        if let Err(error) = forgotten.await {
            tracing::warn!(target: "codeg_lib::conversation_search",
                conversation_id,
                "what was rewound stays in the search: {error}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(items: &[(&str, i64)]) -> Shown {
        Shown(
            items
                .iter()
                .map(|(id, at)| {
                    let at = DateTime::from_timestamp(*at, 0).expect("time");
                    (ItemId::new(*id), at)
                })
                .collect(),
        )
    }

    #[test]
    fn a_rewind_cuts_the_end_off_whatever_the_rest_is_called_now() {
        let before = shown(&[("a", 1), ("steered", 5), ("reply", 6), ("b", 9)]);
        let left = |now: &[(&str, i64)]| before.left(&shown(now));
        assert_eq!(left(&[("a", 1)]), 1);
        assert_eq!(left(&[]), 0);
        assert_eq!(before.left(&before), 4);
        // The same items in another session.
        assert_eq!(left(&[("a2", 1), ("steered2", 5)]), 2);
        // Something that was said since isn't one of them.
        assert_eq!(left(&[("a", 1), ("new", 12)]), 1);
    }
}
