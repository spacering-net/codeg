//! A conversation as a menu of other agents asks about it.

use async_trait::async_trait;
use codeg_protocol::agent::{
    AgentInstanceId, DispatchOutcome, Item, ItemId, MoveError, SwitchStart,
};
use tokio::sync::OnceCell;

use super::AccountMoves;
use crate::moves::{
    GoOnTurn, InstanceView, LiveState, MoveRuntime, NotOpened, OnModel, Released, ResumePlan,
    Resumed,
};

/// [`AccountMoves`] for a number of plans of one conversation
/// ([`crate::moves::move_plan`]): what they read of it is read once, however
/// many agents are asked about.
pub(crate) struct OneLook<'a> {
    moves: &'a AccountMoves,
    state: OnceCell<LiveState>,
    items: OnceCell<Vec<Item>>,
}

impl<'a> OneLook<'a> {
    pub(crate) fn new(moves: &'a AccountMoves) -> Self {
        Self {
            moves,
            state: OnceCell::new(),
            items: OnceCell::new(),
        }
    }
}

#[async_trait]
impl MoveRuntime for OneLook<'_> {
    async fn instance_view(&self, instance: &AgentInstanceId) -> Result<InstanceView, MoveError> {
        self.moves.instance_view(instance).await
    }

    async fn conversation_state(&self, conversation_id: i32) -> LiveState {
        let state = self
            .state
            .get_or_init(|| self.moves.conversation_state(conversation_id));
        state.await.clone()
    }

    async fn stop_background(&self, conversation_id: i32) -> Vec<String> {
        self.moves.stop_background(conversation_id).await
    }

    async fn release(&self, conversation_id: i32, goes_on: bool) -> Result<Released, MoveError> {
        self.moves.release(conversation_id, goes_on).await
    }

    async fn saved_end(&self, conversation_id: i32) -> Option<ItemId> {
        self.moves.saved_end(conversation_id).await
    }

    async fn resume_under(
        &self,
        conversation_id: i32,
        target: &AgentInstanceId,
        plan: ResumePlan,
        model: &OnModel,
        start: &SwitchStart,
    ) -> Result<Resumed, NotOpened> {
        let moves = self.moves;
        moves
            .resume_under(conversation_id, target, plan, model, start)
            .await
    }

    async fn send_handoff(
        &self,
        conversation_id: i32,
        handoff: &str,
        first_message: &str,
        turn: Option<GoOnTurn<'_>>,
    ) -> DispatchOutcome {
        self.moves
            .send_handoff(conversation_id, handoff, first_message, turn)
            .await
    }

    async fn restore_queue(&self, conversation_id: i32) {
        self.moves.restore_queue(conversation_id).await;
    }

    async fn transcript_items(&self, conversation_id: i32) -> Vec<Item> {
        let items = self
            .items
            .get_or_init(|| self.moves.transcript_items(conversation_id));
        items.await.clone()
    }

    async fn context_window(
        &self,
        conversation_id: i32,
        target: &AgentInstanceId,
        model: &OnModel,
    ) -> Option<u64> {
        self.moves
            .context_window(conversation_id, target, model)
            .await
    }

    async fn looks_up(&self, target: &AgentInstanceId) -> bool {
        self.moves.looks_up(target).await
    }
}
