//! A conversation as a menu of other agents asks about it.

use async_trait::async_trait;
use codeg_protocol::agent::{
    AgentInstanceId, DispatchOutcome, Item, ItemId, MoveError, SwitchStart,
};
use tokio::sync::OnceCell;

use super::AccountMoves;
use crate::models::agent::AgentType;
use crate::moves::{
    GoOnTurn, InstanceView, LiveState, MoveRuntime, NativeStore, NotOpened, OnModel, Released,
    ResumePlan, Resumed, SessionFiles,
};

/// [`AccountMoves`] for a number of plans of one conversation
/// ([`crate::moves::move_plan`]): what they read of it is read once, however
/// many agents are asked about.
pub(crate) struct OneLook<'a> {
    moves: &'a AccountMoves,
    state: OnceCell<LiveState>,
    items: OnceCell<Vec<Item>>,
    /// Its session's files, by the session's id, and whether anything can be told
    /// of what was said.
    files: OnceCell<(String, Option<SessionFiles>)>,
    nothing: OnceCell<bool>,
}

impl<'a> OneLook<'a> {
    pub(crate) fn new(moves: &'a AccountMoves) -> Self {
        Self {
            moves,
            state: OnceCell::new(),
            items: OnceCell::new(),
            files: OnceCell::new(),
            nothing: OnceCell::new(),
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

    async fn session_files(
        &self,
        kind: AgentType,
        store: NativeStore,
        session_id: String,
    ) -> Option<SessionFiles> {
        let id = session_id.clone();
        let of_its_own = store.clone();
        let read = || async move {
            let files = self.moves.session_files(kind, of_its_own, id.clone()).await;
            (id, files)
        };
        let (of, files) = self.files.get_or_init(read).await;
        if *of == session_id {
            return files.clone();
        }
        // It went on in another one meanwhile.
        self.moves.session_files(kind, store, session_id).await
    }

    async fn nothing_to_tell(&self, conversation_id: i32) -> bool {
        let nothing = self
            .nothing
            .get_or_init(|| self.moves.nothing_to_tell(conversation_id));
        *nothing.await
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
