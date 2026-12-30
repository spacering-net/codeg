//! The connects a client asks for over a network.
//!
//! Such a client can lose the answer: the way breaks off while the agent
//! starts, and with it the request's handler. So the connect runs as a task of
//! its own under the id the client gave it. Asked again with that id, the
//! client finds the one that runs, or its outcome, instead of starting a
//! second agent. One it no longer wants it abandons, by the same id.
//!
//! An option it picks it asks for the same way, under an id of its own: asked
//! again, the pick isn't set over a newer one another client made meanwhile, and
//! what became of it is told again.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use codeg_protocol::agent::AgentInstanceId;
use serde::Serialize;
use tokio::sync::watch;

use crate::acp::error::AcpError;
use crate::acp::manager::ConnectionManager;
use crate::acp::session_state::StartFailure;
use crate::acp::stderr_tail::sanitize_diagnostic;
use crate::app_error::AppCommandError;
use crate::models::agent::AgentType;

/// How long one ask waits for the agent before it is told that the agent is
/// still starting. An agent can take a minute, which a client on a bad network
/// can't tell from an answer that got lost.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// How long an outcome waits for a client that has not got it.
const KEPT: Duration = Duration::from_secs(10 * 60);

/// How many of the picks set last are known by their id.
const PICKS_KEPT: usize = 256;

/// What becomes of an option pick: `false` once it is known that nobody took
/// it, which it can be asked for again after. Closed without a word where
/// nobody says.
pub(crate) type PickAnswer = watch::Receiver<Option<bool>>;

/// Whether the pick was taken, once that is known.
pub(crate) async fn pick_taken(mut answer: PickAnswer) -> bool {
    let told = answer.wait_for(Option::is_some).await;
    told.map_or(true, |taken| taken.unwrap_or(true))
}

/// What a connect came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Connected {
    pub connection_id: String,
    /// This connect started it: it was not open already.
    pub started: bool,
    /// What it runs on. A client that follows the conversation may have asked
    /// for another agent.
    pub agent_type: AgentType,
    pub agent_instance: AgentInstanceId,
}

impl Connected {
    pub fn new(connection_id: String, started: bool, instance: AgentInstanceId) -> Self {
        Self {
            connection_id,
            started,
            agent_type: instance.kind(),
            agent_instance: instance,
        }
    }
}

/// What `acp_connect` answers: the connection's id, and all of [`Connected`]
/// to a client that follows the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ConnectReply {
    Id(String),
    Followed(Connected),
}

impl ConnectReply {
    pub fn new(connected: Connected, follow: bool) -> Self {
        if follow {
            Self::Followed(connected)
        } else {
            Self::Id(connected.connection_id)
        }
    }
}

type Outcome = Result<Connected, AppCommandError>;

/// The answer to one ask.
#[derive(Debug)]
pub enum ConnectAnswer {
    Done(Outcome),
    /// The agent is still starting: ask again.
    Starting,
}

/// Why a connect failed, for a client that sees none of the connection's
/// events: the step's own words, and the code it knows the reason by (that of
/// an `error` or `session_load_failed` event) as `i18n_key`
/// `acpConnect.<code>`.
pub fn connect_error(error: AcpError) -> AppCommandError {
    let error = match error {
        AcpError::NoSource(refused) => return *refused,
        error => error,
    };
    let told = AppCommandError::task_execution_failed(error.to_string());
    match error.told_code() {
        Some(code) => told.with_i18n(format!("acpConnect.{code}"), Default::default()),
        None => told,
    }
}

struct Asked {
    /// `None` while the connect runs.
    outcome: watch::Receiver<Option<Outcome>>,
    /// The client no longer wants it.
    abandoned: bool,
    /// A client follows the connection it led to.
    followed: bool,
    /// When it was last asked for, ended or was abandoned.
    at: Instant,
}

impl Asked {
    fn new(outcome: watch::Receiver<Option<Outcome>>) -> Self {
        Self {
            outcome,
            abandoned: false,
            followed: false,
            at: Instant::now(),
        }
    }

    fn outcome(&self) -> Option<Outcome> {
        self.outcome.borrow().clone()
    }

    fn runs(&self) -> bool {
        // Closed: the task is gone without an outcome.
        self.outcome.has_changed().is_ok() && self.outcome.borrow().is_none()
    }

    fn led_to(&self, connection_id: &str) -> bool {
        match &*self.outcome.borrow() {
            Some(Ok(connected)) => connected.connection_id == connection_id,
            _ => false,
        }
    }
}

/// See the module.
#[derive(Default)]
pub struct ConnectRequests {
    asked: Mutex<HashMap<String, Asked>>,
    /// The connections a client came to follow while a connect runs. It may be
    /// the one that started them, which names them only once it has ended.
    /// Locked under `asked`.
    arrived: Mutex<HashSet<String>>,
    /// Where the connections whose start nobody waited for say why they ended
    /// before their session opened, by connection id.
    starts: Mutex<HashMap<String, (Instant, StartFailure)>>,
    /// The option picks set last by their ids, the oldest first.
    picks: Mutex<VecDeque<(String, PickAnswer)>>,
}

impl ConnectRequests {
    fn asked(&self) -> MutexGuard<'_, HashMap<String, Asked>> {
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        asked.retain(|_, one| one.at.elapsed() < KEPT || (one.runs() && !one.abandoned));
        asked
    }

    fn arrived(&self) -> MutexGuard<'_, HashSet<String>> {
        self.arrived.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn outcome_of(&self, request_id: &str) -> Option<Outcome> {
        self.asked().get(request_id)?.outcome()
    }

    /// Marks a request abandoned, one that has yet to arrive too. Its outcome,
    /// if this is the first to know it is unwanted and nobody follows it.
    fn mark_abandoned(&self, request_id: &str) -> Option<Outcome> {
        let mut asked = self.asked();
        let one = asked
            .entry(request_id.to_string())
            .or_insert_with(|| Asked::new(watch::channel(None).1));
        if std::mem::replace(&mut one.abandoned, true) {
            return None;
        }
        one.at = Instant::now();
        if one.followed {
            return None;
        }
        one.outcome()
    }

    /// Keep where `connection_id`, started without waiting for its session,
    /// says why it ended before that opened.
    pub(crate) fn note_start(&self, connection_id: &str, failure: StartFailure) {
        let mut starts = self.starts.lock().unwrap_or_else(PoisonError::into_inner);
        starts.retain(|_, (at, _)| at.elapsed() < KEPT);
        starts.insert(connection_id.to_string(), (Instant::now(), failure));
    }

    /// Notes that the pick `request_id` is being set, and that `answer` tells
    /// what becomes of it. The answer to the first ask, if it was before.
    pub(crate) fn note_pick(&self, request_id: String, answer: &PickAnswer) -> Option<PickAnswer> {
        let mut picks = self.picks.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, first)) = picks.iter().find(|(id, _)| *id == request_id) {
            return Some(first.clone());
        }
        picks.push_back((request_id, answer.clone()));
        if picks.len() > PICKS_KEPT {
            picks.pop_front();
        }
        None
    }

    fn start_failure_of(&self, connection_id: &str) -> Option<AppCommandError> {
        let failure = {
            let starts = self.starts.lock().unwrap_or_else(PoisonError::into_inner);
            starts.get(connection_id)?.1.clone()
        };
        let told = failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        Some(connect_error(AcpError::SessionNotOpened {
            message: sanitize_diagnostic(&told.message),
            code: told.code,
        }))
    }
}

impl ConnectionManager {
    /// Ask for the connect `request_id`: starts it with `connect`, or joins the
    /// one that runs, or gives the outcome it had.
    ///
    /// A connection that ended before the client had it is not handed out: the
    /// answer is why it ended, or, when nothing says so (it was idle for too
    /// long while the client was away), a connect of its own. Unless a client
    /// had it already: then this is an ask that was under way for long, which
    /// nobody waits for, and must not start an agent again that was closed.
    pub async fn connect_once<F>(
        &self,
        request_id: &str,
        connect: impl FnOnce() -> F,
    ) -> ConnectAnswer
    where
        F: Future<Output = Outcome> + Send + 'static,
    {
        let mut ended = None;
        if let Some(Ok(connected)) = self.connect_requests.outcome_of(request_id) {
            // Not idle while somebody still asks for it.
            if !self.touch(&connected.connection_id).await {
                let id = connected.connection_id;
                if let Some(error) = self.connect_requests.start_failure_of(&id) {
                    return ConnectAnswer::Done(Err(error));
                }
                ended = Some(id);
            }
        }
        let mut outcome = {
            let mut asked = self.connect_requests.asked();
            match asked.get_mut(request_id) {
                Some(one) if one.abandoned => {
                    return ConnectAnswer::Done(Err(AppCommandError::task_execution_failed(
                        "The connect was abandoned",
                    )));
                }
                Some(one) if one.followed && ended.as_deref().is_some_and(|id| one.led_to(id)) => {
                    return ConnectAnswer::Done(Err(AppCommandError::task_execution_failed(
                        "The connection has ended",
                    )));
                }
                Some(one) if !ended.as_deref().is_some_and(|id| one.led_to(id)) => {
                    one.at = Instant::now();
                    one.outcome.clone()
                }
                _ => {
                    let (tell, outcome) = watch::channel(None);
                    asked.insert(request_id.to_string(), Asked::new(outcome.clone()));
                    tokio::spawn(self.clone_ref().run_connect(
                        request_id.to_string(),
                        connect(),
                        tell,
                    ));
                    outcome
                }
            }
        };
        let answer = tokio::time::timeout(ANSWER_WITHIN, async {
            let told = outcome.wait_for(Option::is_some).await;
            told.ok().and_then(|outcome| outcome.clone())
        })
        .await;
        match answer {
            Ok(Some(outcome)) => ConnectAnswer::Done(outcome),
            Ok(None) => ConnectAnswer::Done(Err(AppCommandError::task_execution_failed(
                "The agent could not be started",
            ))),
            Err(_) => ConnectAnswer::Starting,
        }
    }

    async fn run_connect(
        self,
        request_id: String,
        connect: impl Future<Output = Outcome> + Send,
        tell: watch::Sender<Option<Outcome>>,
    ) {
        let outcome = connect.await;
        let unwanted = {
            // Told under the lock: an abandon finds the outcome, or has left
            // its mark for this.
            let mut asked = self.connect_requests.asked();
            tell.send_replace(Some(outcome.clone()));
            let mut arrived = self.connect_requests.arrived();
            let connected = outcome.as_ref();
            let followed = connected.is_ok_and(|to| arrived.contains(&to.connection_id));
            if !asked.values().any(Asked::runs) {
                arrived.clear();
            }
            match asked.get_mut(&request_id) {
                Some(one) => {
                    one.at = Instant::now();
                    one.followed |= followed;
                    one.abandoned && !one.followed
                }
                None => !followed,
            }
        };
        if unwanted {
            self.let_go_of(outcome).await;
        }
    }

    /// The client no longer wants what `request_id` asked for: ends the
    /// connection it started, now or once it has. A request that arrives only
    /// after this is refused.
    #[codeg_macros::boxed_async]
    pub async fn abandon_connect(&self, request_id: &str) {
        if let Some(outcome) = self.connect_requests.mark_abandoned(request_id) {
            self.let_go_of(outcome).await;
        }
    }

    /// A client follows this connection, so it is no longer only the outcome
    /// of the request that started it, which may still run: abandoning that one
    /// must not end it. The request stays known, for an ask that comes in later
    /// still.
    pub fn connect_arrived(&self, connection_id: &str) {
        let mut asked = self.connect_requests.asked();
        for one in asked.values_mut() {
            one.followed |= one.led_to(connection_id);
        }
        if asked.values().any(Asked::runs) {
            let mut arrived = self.connect_requests.arrived();
            arrived.insert(connection_id.to_string());
        }
    }

    async fn let_go_of(&self, outcome: Outcome) {
        let Ok(connected) = outcome else {
            return;
        };
        if !connected.started {
            return;
        }
        let released = self
            .release_idle(&connected.connection_id, chrono::Utc::now())
            .await;
        if let Err(error) = released {
            // Ended by itself meanwhile.
            tracing::debug!(
                target: "codeg_lib::acp::connect_requests",
                "[ACP] abandoned connection {}: {error}",
                connected.connection_id
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use tokio::sync::oneshot;

    use super::*;
    use crate::acp::connection::ConnectionCommand;
    use crate::acp::session_state::SessionLastError;
    use crate::web::event_bridge::EventEmitter;

    fn connected(id: &str, started: bool) -> Outcome {
        let instance = AgentInstanceId::default_for(AgentType::ClaudeCode);
        Ok(Connected::new(id.to_string(), started, instance))
    }

    fn started(id: &str) -> Outcome {
        connected(id, true)
    }

    /// The connect of an ask that must do without one.
    async fn never() -> Outcome {
        panic!("connected again")
    }

    /// A manager on which the connection `id` runs.
    async fn running(id: &str) -> ConnectionManager {
        let manager = ConnectionManager::new();
        open(&manager, id).await;
        manager
    }

    async fn open(manager: &ConnectionManager, id: &str) {
        manager
            .insert_test_connection(id, AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
    }

    fn id_of(answer: ConnectAnswer) -> String {
        match answer {
            ConnectAnswer::Done(Ok(connected)) => connected.connection_id,
            other => panic!("not connected: {other:?}"),
        }
    }

    async fn runs(manager: &ConnectionManager, id: &str) -> bool {
        manager.get_state(id).await.is_some()
    }

    /// Lets the tasks spawned so far get as far as they can.
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn asking_again_finds_the_same_connection() {
        let manager = running("c-1").await;
        let connects = Arc::new(AtomicUsize::new(0));
        for _ in 0..3 {
            let connects = Arc::clone(&connects);
            let answer = manager
                .connect_once("r-1", || async move {
                    connects.fetch_add(1, Ordering::SeqCst);
                    started("c-1")
                })
                .await;
            assert_eq!(id_of(answer), "c-1");
        }
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    /// The request that started it is cut off: the connect goes on, and the
    /// next ask joins it.
    #[tokio::test]
    async fn a_connect_outlives_the_ask_that_started_it() {
        let manager = running("c-1").await;
        let (go, wait) = oneshot::channel::<()>();
        {
            let ask = manager.connect_once("r-1", || async move {
                let _ = wait.await;
                started("c-1")
            });
            let cut_off = tokio::time::timeout(Duration::from_millis(20), ask).await;
            assert!(cut_off.is_err());
        }
        go.send(()).expect("the connect still runs");
        let answer = manager.connect_once("r-1", never).await;
        assert_eq!(id_of(answer), "c-1");
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_that_takes_long_is_told_as_starting() {
        let manager = running("c-1").await;
        let connect = || async {
            tokio::time::sleep(ANSWER_WITHIN * 3 / 2).await;
            started("c-1")
        };
        let answer = manager.connect_once("r-1", connect).await;
        assert!(matches!(answer, ConnectAnswer::Starting), "{answer:?}");
        assert_eq!(id_of(manager.connect_once("r-1", connect).await), "c-1");
    }

    #[tokio::test]
    async fn abandoning_ends_what_the_connect_started() {
        let manager = running("c-1").await;
        manager.connect_once("r-1", || async { started("c-1") }).await;
        manager.abandon_connect("r-1").await;
        assert!(!runs(&manager, "c-1").await);
    }

    #[tokio::test]
    async fn abandoning_a_connect_under_way_ends_it_once_it_is_there() {
        let manager = running("c-1").await;
        let (go, wait) = oneshot::channel::<()>();
        {
            let ask = manager.connect_once("r-1", || async move {
                let _ = wait.await;
                started("c-1")
            });
            let _ = tokio::time::timeout(Duration::from_millis(20), ask).await;
        }
        manager.abandon_connect("r-1").await;
        assert!(runs(&manager, "c-1").await);
        go.send(()).expect("the connect still runs");
        settle().await;
        assert!(!runs(&manager, "c-1").await);
    }

    #[tokio::test]
    async fn abandoning_leaves_alone_what_was_open_already_or_is_followed() {
        let manager = running("open").await;
        manager
            .connect_once("r-1", || async { connected("open", false) })
            .await;
        manager.abandon_connect("r-1").await;
        assert!(runs(&manager, "open").await);

        manager.connect_once("r-2", || async { started("open") }).await;
        manager.connect_arrived("open");
        manager.abandon_connect("r-2").await;
        assert!(runs(&manager, "open").await);
    }

    /// The connection is found before the connect that starts it is through,
    /// and another client is on it by then.
    #[tokio::test]
    async fn abandoning_a_connect_under_way_leaves_it_to_who_is_on_it() {
        let manager = running("c-1").await;
        for abandoned_first in [true, false] {
            let request = format!("r-{abandoned_first}");
            let (go, wait) = oneshot::channel::<()>();
            {
                let ask = manager.connect_once(&request, || async move {
                    let _ = wait.await;
                    started("c-1")
                });
                let _ = tokio::time::timeout(Duration::from_millis(20), ask).await;
            }
            if abandoned_first {
                manager.abandon_connect(&request).await;
            }
            manager.connect_arrived("c-1");
            go.send(()).expect("the connect still runs");
            settle().await;
            manager.abandon_connect(&request).await;
            assert!(runs(&manager, "c-1").await);
        }
        assert!(manager.connect_requests.arrived().is_empty());
    }

    /// An ask that was under way for long comes in after its repetition was
    /// answered.
    #[tokio::test]
    async fn an_ask_that_comes_in_late_finds_the_connection_that_is_followed() {
        let manager = running("c-1").await;
        manager.connect_once("r-1", || async { started("c-1") }).await;
        manager.connect_arrived("c-1");
        assert_eq!(id_of(manager.connect_once("r-1", never).await), "c-1");
    }

    #[tokio::test]
    async fn nor_does_it_start_one_again_that_was_closed_since() {
        let manager = running("c-1").await;
        manager.connect_once("r-1", || async { started("c-1") }).await;
        manager.connect_arrived("c-1");
        manager.disconnect("c-1").await.expect("it ran");
        let answer = manager.connect_once("r-1", never).await;
        assert!(matches!(answer, ConnectAnswer::Done(Err(_))), "{answer:?}");
    }

    /// The network can deliver the two in either order.
    #[tokio::test]
    async fn a_request_that_arrives_after_it_was_abandoned_starts_nothing() {
        let manager = ConnectionManager::new();
        manager.abandon_connect("r-1").await;
        let answer = manager.connect_once("r-1", never).await;
        assert!(matches!(answer, ConnectAnswer::Done(Err(_))), "{answer:?}");
    }

    #[tokio::test]
    async fn a_pick_asked_for_again_is_not_set_over_a_newer_one() {
        let manager = ConnectionManager::new();
        let mut commands = manager
            .insert_test_connection_live("c-1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        for (request, value) in [("p-1", "plan"), ("p-2", "auto"), ("p-1", "plan")] {
            manager
                .set_config_option_once(
                    Some(request.to_string()),
                    "c-1",
                    "mode".to_string(),
                    value.to_string(),
                )
                .await
                .expect("it runs");
        }
        let mut set = Vec::new();
        while let Ok(ConnectionCommand::SetConfigOption { value_id, .. }) = commands.try_recv() {
            set.push(value_id);
        }
        assert_eq!(set, ["plan", "auto"]);
    }

    #[tokio::test]
    async fn a_connection_that_ended_meanwhile_is_not_handed_out() {
        let manager = running("c-1").await;
        manager.connect_once("r-1", || async { started("c-1") }).await;
        manager.disconnect("c-1").await.expect("it ran");
        open(&manager, "c-2").await;
        let answer = manager.connect_once("r-1", || async { started("c-2") }).await;
        assert_eq!(id_of(answer), "c-2");
    }

    #[tokio::test]
    async fn one_that_failed_to_start_says_why() {
        let manager = running("c-1").await;
        let failure = StartFailure::default();
        manager
            .connect_requests
            .note_start("c-1", Arc::clone(&failure));
        manager.connect_once("r-1", || async { started("c-1") }).await;
        *failure.lock().unwrap() = Some(SessionLastError {
            message: "not signed in".to_string(),
            code: Some("agent_auth_required".to_string()),
            details: None,
        });
        manager.disconnect("c-1").await.expect("it ran");
        let error = match manager.connect_once("r-1", never).await {
            ConnectAnswer::Done(Err(error)) => error,
            other => panic!("no reason: {other:?}"),
        };
        assert_eq!(error.message, "not signed in");
        assert_eq!(
            error.i18n_key.as_deref(),
            Some("acpConnect.agent_auth_required")
        );
    }
}
