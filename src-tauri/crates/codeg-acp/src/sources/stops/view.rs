//! A stop as its card shows it: with everything the conversation can go on
//! with.

use codeg_protocol::agent::{AgentInstanceId, ConversationStop, StopOffer, StopRef};
use sea_orm::DatabaseConnection;

use super::engine::Stops;
use super::row::Stop;
use crate::app_error::AppCommandError;
use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::conversation_stop_service::{self as rows, StopState};

/// Every stop as lists show it.
pub(super) async fn list(conn: &DatabaseConnection) -> Result<Vec<ConversationStop>, DbError> {
    let rows = rows::list(conn).await?;
    let shown = rows.iter().filter_map(|row| Some(Stop::of(row)?.shown(row.state)));
    Ok(shown.collect())
}

impl Stops {
    pub(super) async fn view(
        &self,
        id: i32,
    ) -> Result<Option<ConversationStop>, AppCommandError> {
        let Some(row) = rows::get(self.conn(), id).await? else {
            return Ok(None);
        };
        let (Some(stop), Some(conversation)) = (Stop::of(&row), self.conversation(id).await?)
        else {
            return Ok(None);
        };
        let mut shown = stop.shown(row.state);
        // One that was answered takes another answer only while it waits for
        // background work.
        let answers = row.state != StopState::Taken
            || self.current_work(id).is_some_and(|work| work.waits());
        if answers {
            shown.running_tasks = self.runtime.background_tasks(id).await;
            shown.offers = self.offers(&stop, &conversation).await?;
        }
        if row.state == StopState::Asking && !shown.offers.is_empty() {
            self.add_others(&stop, &mut shown.offers).await?;
        }
        Ok(Some(shown))
    }

    /// What the user can go on with, best first; the ones this turn was tried
    /// on already last.
    async fn offers(
        &self,
        stop: &Stop,
        conversation: &conversation::Model,
    ) -> Result<Vec<StopOffer>, AppCommandError> {
        let mut found = self.go_on_from(stop, conversation.folder_id, &[]).await?.offers;
        found.sort_by_key(|offer| stop.memo.tried.contains(&offer.instance));
        let targets: Vec<AgentInstanceId> =
            found.iter().map(|offer| offer.instance.clone()).collect();
        let options = self.runtime.options(stop.conversation_id, &targets).await;
        let offers = found.into_iter().filter_map(|offer| {
            let option = options.iter().find(|option| option.instance == offer.instance)?;
            Some(StopOffer {
                instance: offer.instance,
                carried: option.carried?,
                why: option.why,
                can_keep_all: option.can_keep_all,
                model: (!offer.model.same).then_some(offer.model.value),
                others: Vec::new(),
            })
        });
        Ok(offers.collect())
    }

    /// With each of `offers`, the other conversations that stopped on the same
    /// source and could go on with it too.
    async fn add_others(
        &self,
        stop: &Stop,
        offers: &mut [StopOffer],
    ) -> Result<(), AppCommandError> {
        for row in rows::list(self.conn()).await? {
            if row.conversation_id == stop.conversation_id || row.state != StopState::Asking {
                continue;
            }
            let same =
                |other: &Stop| other.instance == stop.instance && other.reason == stop.reason;
            let Some(other) = Stop::of(&row).filter(same) else {
                continue;
            };
            let to = self.goes_along(&other).await?;
            for offer in offers.iter_mut().filter(|offer| to.contains(&offer.instance)) {
                offer.others.push(StopRef {
                    conversation_id: other.conversation_id,
                    attempt_id: other.attempt_id.clone(),
                });
            }
        }
        Ok(())
    }

    /// What `stop` can go on with by the answer to another one: by the rules for
    /// its own conversation, and nothing while it is one to be decided alone.
    pub(super) async fn goes_along(
        &self,
        stop: &Stop,
    ) -> Result<Vec<AgentInstanceId>, AppCommandError> {
        if stop.unattended || !stop.is_certain() {
            return Ok(Vec::new());
        }
        let conversation = self.conversation(stop.conversation_id).await?;
        let Some(conversation) = conversation.filter(|row| !row.instance_pinned) else {
            return Ok(Vec::new());
        };
        let found = self.go_on_from(stop, conversation.folder_id, &[]).await?;
        Ok(found.offers.into_iter().map(|offer| offer.instance).collect())
    }
}
