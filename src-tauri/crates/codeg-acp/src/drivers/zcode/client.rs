//! zcode driver: `client`. The app-server behind [`ZCodeApi`]: one process, and
//! everybody who has a lease on it ([`transport`](super::transport)).
//!
//! - **One task writes**, so no line is torn when a call is given up, and a call
//!   knows whether its line went out: one that didn't was [`ApiError::NotSent`],
//!   whatever else happens to it is [`ApiError::Unclear`].
//! - **One task reads.** It answers what ZCode asks its client, but for what
//!   takes time, which has a task of its own. ZCode sends the first frame of a
//!   subscription right after the answer that names it, so the reader itself
//!   notes the subscription before it reads on.
//! - **The end.** Once stdout ends, every call that waits is
//!   [`ApiError::Unclear`] and every lease gets its [`Inbound::Exited`]. A lease
//!   that was let go hears nothing any more.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::mem;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

use super::account::{Account, Unreachable};
use super::pool::ExitReport;
use super::transport::{read_ack, ApiError, ApiResult, Inbound, ZCodeApi};
use super::types::{
    topic_of, AccountConfig, AccountState, Ack, Ask, AttachmentRef, Base, Command, CommandEnvelope,
    CommandRecord, Frame, FrameEnvelope, GenerateText, Lifecycle, McpServerConfig, Millis,
    Position, RewindPreview, RewindScope, RowId, RowTarget, RowsPage, RuntimePreferences,
    SessionInfo, Workspace,
};
use crate::acp::stderr_tail::{sanitize_diagnostic, summarize_parser_error};
use crate::driver::framing::{FrameError, JsonlReader, JsonlWriter};

/// The longest line that is read. `session/resume` answers with every message of
/// the conversation on one; past this it is only known to be done.
const MAX_LINE: usize = 64 * 1024 * 1024;

/// The longest frame ZCode sends in pieces.
const MAX_FRAME: usize = 16 * 1024 * 1024;

/// How long a call may take.
const CALL_LIMIT: Duration = Duration::from_secs(60);

/// How long one may that opens a conversation: its MCP servers start with it.
const OPEN_LIMIT: Duration = Duration::from_secs(180);

/// How long a subscription of a lease that goes has to end.
const UNFOLLOW_LIMIT: Duration = Duration::from_secs(2);

/// The most that can be handed over with a message, and in one piece of it.
const MAX_UPLOAD: usize = 20 * 1024 * 1024;
const UPLOAD_PIECE: usize = 512 * 1024;

/// JSON-RPC: there is no such method.
const NO_METHOD: i64 = -32601;

/// JSON-RPC: it went wrong on the way. Every other error came before anything
/// was done.
const INTERNAL: i64 = -32603;

/// ZCode's name for the one of those that says that there is no such session.
pub(super) const NO_SESSION: &str = "sessionNotFound";

/// What it says when one that is to be opened isn't there, or is another folder's.
const NOT_IN_FOLDER: &str = "project.session-lineage-invalid";

/// The error for a key that couldn't be fetched right now: ZCode tries again, as
/// it does when the model can't be reached.
const KEY_UNREACHABLE: i64 = -32033;

/// What ZCode says of a conversation comes as this.
const FRAME: &str = "v4/conversation/frame";

const GONE: &str = "its process is gone";

/// Someone's hold on the server, by its number.
pub(super) type LeaseId = u64;

/// A call's `result`; `None` when it is too long to read.
type Answer = ApiResult<Option<Box<RawValue>>>;

/// One app-server.
pub(super) struct Server {
    /// What its connections' names begin with.
    name: String,
    /// `None` once it is to end: its stdin closes after what was written so far.
    lines: Mutex<Option<mpsc::UnboundedSender<Line>>>,
    state: Mutex<State>,
    next_id: AtomicU64,
    /// Who has the keys ZCode asks for.
    account: Arc<Account>,
    /// Which plans it was last told the account has.
    told: tokio::sync::Mutex<Option<BTreeMap<String, AccountState>>>,
    /// How the process ended.
    ended: watch::Sender<Option<ExitReport>>,
}

/// It may hold a key or the user's words, so it has no `Debug`.
struct Line {
    text: String,
    /// Used once it is written, dropped when it isn't.
    written: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
struct State {
    is_gone: bool,
    pending: HashMap<u64, Pending>,
    /// By their ids.
    subscriptions: HashMap<String, Subscription>,
    leases: HashMap<LeaseId, mpsc::UnboundedSender<Inbound>>,
    /// Whose each conversation is that somebody has open.
    claims: HashMap<String, LeaseId>,
}

impl State {
    /// A frame of the subscription `id` is lost, or a piece of the frame `name`:
    /// whoever has it is told, once for all the pieces.
    fn missed(&mut self, id: &str, name: Option<String>) {
        let Some(its) = self.subscriptions.get_mut(id) else {
            return;
        };
        its.partial = None;
        if name.is_some() && its.missed == name {
            return;
        }
        its.missed = name;
        if let Some(inbound) = self.leases.get(&its.lease) {
            let session = its.session.clone();
            let _ = inbound.send(Inbound::Missed { session });
        }
    }

    /// A frame is lost, and nobody knows whose: it may be anybody's.
    fn missed_by_all(&mut self) {
        let all: Vec<String> = self.subscriptions.keys().cloned().collect();
        for id in all {
            self.missed(&id, None);
        }
    }
}

/// A call that waits for its answer.
struct Pending {
    answer: oneshot::Sender<Answer>,
    /// Whose subscription it is about, and to what.
    follows: Option<(LeaseId, String)>,
}

struct Subscription {
    lease: LeaseId,
    session: String,
    /// The frame whose pieces are coming in.
    partial: Option<Partial>,
    /// The last one that was lost, when it came in pieces.
    missed: Option<String>,
}

/// What there is to know of a frame that can't be read.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameName {
    subscription_id: String,
    /// When it comes in pieces.
    #[serde(default)]
    logical_frame_id: Option<String>,
}

struct Partial {
    frame_id: String,
    /// How many pieces it has, and how long it is.
    count: usize,
    len: usize,
    /// How many there are by now, and what they hold.
    pieces: usize,
    data: Vec<u8>,
}

/// One line of ZCode's.
#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    params: Option<Box<RawValue>>,
    #[serde(default)]
    result: Option<Box<RawValue>>,
    #[serde(default)]
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct RpcError {
    code: i64,
    #[serde(default)]
    message: String,
    #[serde(default)]
    data: Value,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What can be said of something ZCode wrote that can't be read, without its
/// content.
fn unreadable(error: &serde_json::Error) -> String {
    summarize_parser_error(&error.to_string())
}

/// `params` as what they should be.
fn read<T: DeserializeOwned>(params: Option<&RawValue>) -> Result<T, serde_json::Error> {
    serde_json::from_str(params.map_or("null", RawValue::get))
}

/// The id of the call an over-long line answers, from its beginning.
fn answered_id(prefix: &str) -> Option<u64> {
    let rest = prefix.strip_prefix("{\"id\":")?;
    let end = rest.find(|character: char| !character.is_ascii_digit())?;
    rest[..end].parse().ok()
}

impl Server {
    /// Speak to a process by its streams. `exit` tells how it ended, once its
    /// stdout has.
    pub(super) fn start(
        stdin: impl AsyncWrite + Unpin + Send + 'static,
        stdout: impl AsyncRead + Unpin + Send + 'static,
        account: Arc<Account>,
        exit: impl Future<Output = ExitReport> + Send + 'static,
    ) -> Arc<Self> {
        let (lines, mut to_write) = mpsc::unbounded_channel::<Line>();
        let server = Arc::new(Self {
            name: format!("codeg-{}", uuid::Uuid::new_v4().simple()),
            lines: Mutex::new(Some(lines)),
            state: Mutex::default(),
            next_id: AtomicU64::new(1),
            account,
            told: tokio::sync::Mutex::default(),
            ended: watch::Sender::new(None),
        });
        tokio::spawn(async move {
            let mut writer = JsonlWriter::new(stdin);
            while let Some(line) = to_write.recv().await {
                if writer.send_line(line.text).await.is_err() {
                    // Its input is closed: nothing gets to it any more.
                    break;
                }
                if let Some(written) = line.written {
                    let _ = written.send(());
                }
            }
        });
        let reading = Arc::clone(&server);
        tokio::spawn(async move {
            reading.read_all(stdout).await;
            let report = exit.await;
            reading.over(report);
        });
        server
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Have the process end: its input is closed, and nothing is asked of it any
    /// more.
    pub(super) fn close_input(&self) {
        lock(&self.lines).take();
    }

    pub(super) fn is_gone(&self) -> bool {
        self.state().is_gone
    }

    /// How the process ended, once it has.
    pub(super) async fn exited(&self) -> ExitReport {
        let mut ended = self.ended.subscribe();
        let report = ended.wait_for(Option::is_some).await;
        // Its sender lives as long as `self`.
        report.ok().and_then(|report| report.clone()).unwrap_or_default()
    }

    /// Tell ZCode which of its own plans the account has, if that is something
    /// else than last time. Before a session opens: it offers the plans' models
    /// only from then on.
    pub(super) async fn tell_account(&self) -> ApiResult<()> {
        let mut told = self.told.lock().await;
        let Some(config) = self.account.config().await else {
            return Ok(());
        };
        if told.as_ref() != Some(&config.states) {
            self.push_account(&config).await?;
            *told = Some(config.states);
        }
        Ok(())
    }

    async fn push_account(&self, config: &AccountConfig) -> ApiResult<()> {
        let params = json!(config);
        self.call::<IgnoredAny>("provider/updateAccountConfig", params, Some(CALL_LIMIT))
            .await?;
        Ok(())
    }

    /// What the connection of `lease` is called.
    fn connection(&self, lease: LeaseId) -> String {
        format!("{}-{lease}", self.name)
    }

    /// Whether it answers yet.
    pub(super) async fn greet(&self) -> ApiResult<()> {
        self.call::<IgnoredAny>("runtime/capabilities", json!({}), None)
            .await?;
        Ok(())
    }

    /// Whoever has the lease `lease` for a conversation in `folder`. `None` when
    /// the process is gone.
    pub(super) fn client(
        self: &Arc<Self>,
        lease: LeaseId,
        folder: &Path,
    ) -> Option<(Arc<dyn ZCodeApi>, mpsc::UnboundedReceiver<Inbound>)> {
        let (inbound, hears) = mpsc::unbounded_channel();
        let mut state = self.state();
        if state.is_gone {
            return None;
        }
        state.leases.insert(lease, inbound);
        let client = Client {
            server: Arc::clone(self),
            lease,
            name: self.connection(lease),
            workspace: Workspace::new(folder.to_string_lossy()),
        };
        Some((Arc::new(client), hears))
    }

    /// `lease` has the conversation `session` from here on, until it goes. `false`
    /// when another one has it.
    pub(super) fn claim(&self, lease: LeaseId, session: &str) -> bool {
        let mut state = self.state();
        *state.claims.entry(session.to_owned()).or_insert(lease) == lease
    }

    /// `lease` hears nothing from here on. What it still followed.
    pub(super) fn silence(&self, lease: LeaseId) -> Vec<String> {
        let mut state = self.state();
        state.leases.remove(&lease);
        state.claims.retain(|_, its| *its != lease);
        let its = state.subscriptions.iter();
        let its = its.filter(|(_, subscription)| subscription.lease == lease);
        its.map(|(id, _)| id.clone()).collect()
    }

    /// End `subscriptions`, those of a lease that is let go of.
    pub(super) async fn unsubscribe(&self, subscriptions: Vec<String>) {
        let ending = subscriptions.into_iter().map(|id| async move {
            let Some(subscription) = self.state().subscriptions.remove(&id) else {
                return;
            };
            let connection = self.connection(subscription.lease);
            let params = unsubscribe_params(&connection, &subscription.session, &id);
            let _ = self
                .call::<IgnoredAny>(UNSUBSCRIBE, params, Some(UNFOLLOW_LIMIT))
                .await;
        });
        futures::future::join_all(ending).await;
    }

    // -- Writing ------------------------------------------------------------

    /// Write `message`; `written` is used once that is done.
    fn write(&self, message: &Value, written: Option<oneshot::Sender<()>>) {
        let line = Line {
            text: message.to_string(),
            written,
        };
        if let Some(lines) = &*lock(&self.lines) {
            // Without a writer the line is dropped, which is how it is told.
            let _ = lines.send(line);
        }
    }

    /// Answer a request of ZCode's.
    fn answer(&self, id: &Value, answer: Result<Value, (i64, String)>) {
        let message = match answer {
            Ok(result) => json!({ "id": id, "result": result }),
            Err((code, message)) => {
                json!({ "id": id, "error": { "code": code, "message": message } })
            }
        };
        self.write(&message, None);
    }

    /// Ask for `method`, and wait for as long as it takes.
    async fn exchange(
        &self,
        method: &str,
        params: Value,
        follows: Option<(LeaseId, String)>,
    ) -> Answer {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        // The answer to a subscription matters also when nobody waits for it: its
        // frames come all the same.
        let _forget = follows.is_none().then_some(Forget { server: self, id });
        {
            let mut state = self.state();
            if state.is_gone {
                return Err(ApiError::NotSent(GONE.to_owned()));
            }
            state.pending.insert(id, Pending { answer, follows });
        }
        let (written, was_written) = oneshot::channel();
        let message = json!({ "id": id, "method": method, "params": params });
        self.write(&message, Some(written));
        if was_written.await.is_err() {
            self.state().pending.remove(&id);
            return Err(ApiError::NotSent(GONE.to_owned()));
        }
        let gone = |_| Err(ApiError::Unclear(GONE.to_owned()));
        answered.await.unwrap_or_else(gone)
    }

    /// [`Self::exchange`] within `limit`.
    async fn exchange_within(
        &self,
        method: &str,
        params: Value,
        follows: Option<(LeaseId, String)>,
        limit: Option<Duration>,
    ) -> Answer {
        let exchange = self.exchange(method, params, follows);
        let Some(limit) = limit else {
            return exchange.await;
        };
        timeout(limit, exchange).await.unwrap_or_else(|_| {
            let waited = format!("no answer to {method} within {} s", limit.as_secs());
            Err(ApiError::Unclear(waited))
        })
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
        limit: Option<Duration>,
    ) -> ApiResult<T> {
        let answer = self.exchange_within(method, params, None, limit).await?;
        read_answer(method, answer)
    }

    // -- Reading ------------------------------------------------------------

    async fn read_all(self: &Arc<Self>, stdout: impl AsyncRead + Unpin) {
        let mut lines = JsonlReader::with_max_line(stdout, MAX_LINE);
        while let Some(line) = lines.next::<Message>().await {
            match line {
                Ok(message) => self.take(message),
                Err(FrameError::LineTooLong { prefix, .. }) => {
                    if let Some(id) = answered_id(&prefix) {
                        self.answered(id, Ok(None));
                    }
                    self.unread(&prefix);
                }
                Err(FrameError::InvalidJson { source, text, .. }) => {
                    tracing::warn!(
                        target: "codeg_lib::drivers::zcode::client",
                        "[zcode] a line of the app-server can't be read: {}",
                        unreadable(&source)
                    );
                    self.unread(&text);
                }
                Err(error) => {
                    tracing::warn!(
                        target: "codeg_lib::drivers::zcode::client",
                        "[zcode] reading from the app-server failed: {error}"
                    );
                    return;
                }
            }
        }
    }

    /// A line that begins with `text` can't be read. When it was a frame nobody
    /// knows whose.
    fn unread(&self, text: &str) {
        if text.contains(FRAME) {
            self.state().missed_by_all();
        }
    }

    fn take(self: &Arc<Self>, message: Message) {
        let params = message.params.as_deref();
        match (message.id, message.method) {
            (Some(id), Some(method)) => self.asked(id, &method, params),
            (None, Some(method)) => self.told(&method, params),
            (Some(id), None) => {
                let Some(id) = id.as_u64() else { return };
                let answer = match message.error {
                    None => Ok(Some(message.result.unwrap_or_default())),
                    Some(RpcError {
                        code,
                        message,
                        data,
                    }) => {
                        let message = sanitize_diagnostic(&message);
                        let reason = match code {
                            INTERNAL if data["code"] == NO_SESSION => Some(NO_SESSION.to_owned()),
                            INTERNAL => None,
                            code => Some(code.to_string()),
                        };
                        Err(match reason {
                            Some(reason) => ApiError::Refused { reason, message },
                            None => ApiError::Unclear(message),
                        })
                    }
                };
                self.answered(id, answer);
            }
            (None, None) => {}
        }
    }

    fn answered(&self, id: u64, answer: Answer) {
        let Some(pending) = self.state().pending.remove(&id) else {
            return;
        };
        if let (Some((lease, session)), Ok(Some(ack))) = (pending.follows, &answer) {
            self.subscribed(lease, session, ack);
        }
        let _ = pending.answer.send(answer);
    }

    /// `ack` says what the frames of `session` for `lease` come under from now
    /// on.
    fn subscribed(&self, lease: LeaseId, session: String, ack: &RawValue) {
        let Ok(ack) = serde_json::from_str::<SubscribeAnswer>(ack.get()) else {
            // Its caller can't read it either.
            return;
        };
        let id = ack.ack.subscription_id;
        let mut state = self.state();
        if state.leases.contains_key(&lease) {
            let is_replaced = |other: &Subscription| {
                other.lease == lease && other.session == session
            };
            state.subscriptions.retain(|_, other| !is_replaced(other));
            let subscription = Subscription {
                lease,
                session,
                partial: None,
                missed: None,
            };
            state.subscriptions.insert(id, subscription);
        } else {
            drop(state);
            let end = json!({
                "id": self.next_id.fetch_add(1, Ordering::Relaxed),
                "method": UNSUBSCRIBE,
                "params": unsubscribe_params(&self.connection(lease), &session, &id),
            });
            self.write(&end, None);
        }
    }

    /// ZCode asks its client.
    fn asked(self: &Arc<Self>, id: Value, method: &str, params: Option<&RawValue>) {
        match Ask::read(method, read(params).unwrap_or_default()) {
            Ask::Preferences => self.answer(&id, Ok(json!(RuntimePreferences::default()))),
            Ask::ReplyLanguage => self.answer(&id, Ok(json!({ "language": null }))),
            Ask::RuntimeHeaders(ask) => {
                let server = Arc::clone(self);
                tokio::spawn(async move {
                    let answer = match server.account.headers(&ask).await {
                        Ok(headers) => Ok(json!(headers)),
                        Err(Unreachable(message)) => Err((KEY_UNREACHABLE, message)),
                    };
                    server.answer(&id, answer);
                });
            }
            Ask::CredentialCipher(params) => {
                let server = Arc::clone(self);
                // The system may ask the user before it opens its keyring.
                tokio::task::spawn_blocking(move || {
                    let answer = server.account.cipher(&params);
                    server.answer(&id, Ok(answer));
                });
            }
            // It waits in the conversation's state, too, and is answered there.
            Ask::Interaction => {}
            Ask::Unknown { method } => {
                let message = format!("Codeg has no answer to {method}");
                self.answer(&id, Err((NO_METHOD, message)));
            }
        }
    }

    /// ZCode says something by itself.
    fn told(&self, method: &str, params: Option<&RawValue>) {
        let unread = match method {
            FRAME => read(params).map(|envelope| self.framed(envelope)),
            "session/lifecycle/changed" => read(params).map(|change: Lifecycle| {
                let state = self.state();
                let followed = state.subscriptions.values();
                for its in followed.filter(|its| its.session == change.session_id) {
                    if let Some(inbound) = state.leases.get(&its.lease) {
                        let _ = inbound.send(Inbound::Lifecycle(change.clone()));
                    }
                }
            }),
            _ => return,
        };
        if let Err(error) = unread {
            tracing::warn!(
                target: "codeg_lib::drivers::zcode::client",
                "[zcode] {method} can't be read: {}",
                unreadable(&error)
            );
            if method == FRAME {
                match read::<FrameName>(params) {
                    Ok(its) => self.state().missed(&its.subscription_id, its.logical_frame_id),
                    Err(_) => self.state().missed_by_all(),
                }
            }
        }
    }

    /// Pass a frame on, once it is whole.
    fn framed(&self, envelope: FrameEnvelope) {
        let mut state = self.state();
        let (id, frame) = match envelope {
            FrameEnvelope::Complete {
                subscription_id,
                frame,
            } => (subscription_id, frame),
            FrameEnvelope::Fragment {
                subscription_id,
                logical_frame_id,
                fragment_index,
                fragment_count,
                logical_bytes,
                data_base64,
            } => {
                let Some(subscription) = state.subscriptions.get_mut(&subscription_id) else {
                    return;
                };
                if fragment_index == 0 && logical_bytes <= MAX_FRAME {
                    subscription.partial = Some(Partial {
                        frame_id: logical_frame_id.clone(),
                        count: fragment_count,
                        len: logical_bytes,
                        pieces: 0,
                        data: Vec::new(),
                    });
                }
                let partial = subscription.partial.take();
                let partial = partial.filter(|partial| {
                    partial.frame_id == logical_frame_id && partial.pieces == fragment_index
                });
                let frame = match partial.and_then(|partial| partial.with(&data_base64)) {
                    Some(partial) if partial.pieces < partial.count => {
                        subscription.partial = Some(partial);
                        return;
                    }
                    Some(partial) => partial.read(),
                    None => None,
                };
                let Some(frame) = frame else {
                    tracing::warn!(
                        target: "codeg_lib::drivers::zcode::client",
                        "[zcode] a frame in {fragment_count} pieces didn't come whole"
                    );
                    return state.missed(&subscription_id, Some(logical_frame_id));
                };
                (subscription_id, frame)
            }
        };
        let Some(subscription) = state.subscriptions.get(&id) else {
            return;
        };
        if let Some(inbound) = state.leases.get(&subscription.lease) {
            let _ = inbound.send(Inbound::Frame(frame));
        }
    }

    /// The process is gone.
    fn over(&self, report: ExitReport) {
        self.close_input();
        let (pending, leases) = {
            let mut state = self.state();
            state.is_gone = true;
            state.subscriptions.clear();
            (mem::take(&mut state.pending), mem::take(&mut state.leases))
        };
        for call in pending.into_values() {
            let _ = call.answer.send(Err(ApiError::Unclear(GONE.to_owned())));
        }
        for inbound in leases.into_values() {
            let _ = inbound.send(Inbound::Exited(report.clone()));
        }
        self.ended.send_replace(Some(report));
    }
}

impl Partial {
    /// With its next piece; `None` when that doesn't fit.
    fn with(mut self, piece: &str) -> Option<Self> {
        let piece = BASE64.decode(piece).ok()?;
        if self.data.len() + piece.len() > self.len {
            return None;
        }
        self.data.extend_from_slice(&piece);
        self.pieces += 1;
        Some(self)
    }

    fn read(self) -> Option<Frame> {
        let is_whole = self.data.len() == self.len;
        is_whole.then(|| serde_json::from_slice(&self.data).ok())?
    }
}

/// Forgets a call nobody waits for any more.
struct Forget<'a> {
    server: &'a Server,
    id: u64,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.server.state().pending.remove(&self.id);
    }
}

fn read_answer<T: DeserializeOwned>(
    method: &str,
    answer: Option<Box<RawValue>>,
) -> ApiResult<T> {
    let Some(answer) = answer else {
        let message = format!("its answer to {method} is too long to read");
        return Err(ApiError::Unclear(message));
    };
    serde_json::from_str(answer.get()).map_err(|error| {
        let why = unreadable(&error);
        ApiError::Unclear(format!("its answer to {method} can't be read: {why}"))
    })
}

const SUBSCRIBE: &str = "v4/conversation/subscribe";
const UNSUBSCRIBE: &str = "v4/conversation/unsubscribe";

fn unsubscribe_params(connection: &str, session: &str, subscription: &str) -> Value {
    json!({
        "topic": topic_of(session),
        "subscriptionId": subscription,
        "connectionId": connection,
    })
}

/// The answer to [`SUBSCRIBE`].
#[derive(Deserialize)]
struct SubscribeAnswer {
    ack: SubscribeAck,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscribeAck {
    subscription_id: String,
}

/// What one lease asks of the server.
struct Client {
    server: Arc<Server>,
    lease: LeaseId,
    /// Its connection, for ZCode, and the client its commands are from.
    name: String,
    workspace: Workspace,
}

impl Client {
    async fn call<T: DeserializeOwned>(&self, method: &str, params: Value) -> ApiResult<T> {
        self.server.call(method, params, Some(CALL_LIMIT)).await
    }

    /// The same, when all that matters is that it was done.
    async fn done(&self, method: &str, params: Value) -> ApiResult<()> {
        self.call::<IgnoredAny>(method, params).await?;
        Ok(())
    }

    /// The pieces of an upload that was begun, and its end: what a message names
    /// it by.
    async fn send_pieces(&self, upload: Value, bytes: &[u8]) -> ApiResult<String> {
        #[derive(Deserialize)]
        struct Committed {
            #[serde(rename = "ref")]
            reference: String,
        }
        for (index, piece) in bytes.chunks(UPLOAD_PIECE).enumerate() {
            let mut params = upload.clone();
            params["chunkIndex"] = json!(index);
            params["dataBase64"] = json!(BASE64.encode(piece));
            self.done("v4/attachment/chunk", params).await?;
        }
        let committed: Committed = self.call("v4/attachment/commit", upload).await?;
        Ok(committed.reference)
    }
}

#[async_trait]
impl ZCodeApi for Client {
    async fn command(
        &self,
        session: Option<&str>,
        id: &str,
        command: &Command,
        base: Option<&Base>,
    ) -> ApiResult<Ack> {
        let envelope = CommandEnvelope {
            workspace: &self.workspace,
            command_id: id,
            client_id: &self.name,
            session_id: session,
            command,
            issued_at: Millis::now(),
            base,
        };
        let limit = match command {
            Command::CreateSession(_) | Command::ForkAssistant { .. } => OPEN_LIMIT,
            _ => CALL_LIMIT,
        };
        let params = json!(envelope);
        let ack = self.server.call("v4/command", params, Some(limit)).await?;
        read_ack(ack)
    }

    async fn command_record(&self, session: &str, id: &str) -> ApiResult<CommandRecord> {
        #[derive(Deserialize)]
        struct Found {
            results: Vec<CommandRecord>,
        }
        let asked = json!({ "commands": [{ "sessionId": session, "commandId": id }] });
        let found: Found = self.call("v4/commands/query", asked).await?;
        Ok(found.results.into_iter().next().unwrap_or_default())
    }

    async fn follow(&self, session: &str, since: Option<&Position>) -> ApiResult<()> {
        let mut params = json!({
            "topic": topic_of(session),
            "connectionId": self.name,
            "clientMode": "desktop-continuous",
            "workspace": self.workspace,
        });
        if let Some(since) = since {
            params["base"] = json!(since);
        }
        let follows = Some((self.lease, session.to_owned()));
        let answer = self
            .server
            .exchange_within(SUBSCRIBE, params, follows, Some(OPEN_LIMIT))
            .await?;
        read_answer::<SubscribeAnswer>(SUBSCRIBE, answer)?;
        Ok(())
    }

    async fn unfollow(&self, session: &str) -> ApiResult<()> {
        let its: Vec<String> = {
            let mut state = self.server.state();
            let its = state.subscriptions.iter().filter(|(_, subscription)| {
                subscription.lease == self.lease && subscription.session == session
            });
            let its: Vec<String> = its.map(|(id, _)| id.clone()).collect();
            for id in &its {
                state.subscriptions.remove(id);
            }
            its
        };
        for id in its {
            let params = unsubscribe_params(&self.name, session, &id);
            self.done(UNSUBSCRIBE, params).await?;
        }
        Ok(())
    }

    async fn rows_page(&self, session: &str, before: RowId, limit: u32) -> ApiResult<RowsPage> {
        let params = json!({
            "workspace": self.workspace,
            "sessionId": session,
            "beforeRowId": before,
            "limit": limit,
        });
        self.call("v4/conversation/rowsRange", params).await
    }

    async fn resume_session(
        &self,
        session: &str,
        mcp_servers: &[McpServerConfig],
    ) -> ApiResult<SessionInfo> {
        const RESUME: &str = "session/resume";
        let params = json!({
            "sessionId": session,
            "workspace": self.workspace,
            "mcpServers": mcp_servers,
        });
        let answer = self
            .server
            .exchange_within(RESUME, params, None, Some(OPEN_LIMIT))
            .await
            .map_err(|error| match error {
                ApiError::Unclear(why) if why == NOT_IN_FOLDER => ApiError::Refused {
                    reason: NO_SESSION.to_owned(),
                    message: format!(
                        "ZCode has no conversation {session} in this folder: it was deleted, or \
                         it belongs to another folder"
                    ),
                },
                error => error,
            })?;
        if answer.is_none() {
            // It is open, and has more messages than fit on a line.
            return self.read_session(session).await;
        }
        read_answer(RESUME, answer)
    }

    async fn read_session(&self, session: &str) -> ApiResult<SessionInfo> {
        // It always comes with messages: as few as there can be.
        let params = json!({
            "sessionId": session,
            "messageLimit": 1,
            "contentProfile": "index",
        });
        self.call("session/read", params).await
    }

    async fn close_session(&self, session: &str) -> ApiResult<()> {
        let params = json!({ "sessionId": session });
        match self.done("session/lifecycle/stop", params).await {
            // There is nothing to close.
            Err(error) if error.reason() == Some(NO_SESSION) => {}
            closed => closed?,
        }
        let is_its = |its: &Subscription| its.lease == self.lease && its.session == session;
        let mut state = self.server.state();
        state.subscriptions.retain(|_, its| !is_its(its));
        Ok(())
    }

    async fn clear_goal(&self, session: &str) -> ApiResult<()> {
        let params = json!({ "sessionId": session, "action": "clear" });
        self.done("session/goal", params).await
    }

    async fn rewind_preview(
        &self,
        session: &str,
        target: &RowTarget,
        base: &Base,
    ) -> ApiResult<RewindPreview> {
        let mut params = json!(base);
        params["workspace"] = json!(self.workspace);
        params["sessionId"] = json!(session);
        params["target"] = json!(target);
        self.call("v4/conversation/fileRewindPreview", params).await
    }

    async fn rewind(&self, session: &str, message: &str, scope: RewindScope) -> ApiResult<()> {
        let content = format!("/rewind cascade {} {message}", scope.as_str());
        let params = json!({ "sessionId": session, "content": content });
        self.done("session/send", params).await
    }

    async fn upload(
        &self,
        session: &str,
        file_name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> ApiResult<AttachmentRef> {
        if bytes.len() > MAX_UPLOAD {
            return Err(ApiError::Refused {
                reason: "attachmentTooLarge".to_owned(),
                message: format!("{file_name} is larger than the 20 MB ZCode takes"),
            });
        }
        let id = format!("codeg-{}", uuid::Uuid::new_v4().simple());
        let upload = json!({
            "connectionId": self.name,
            "uploadId": id,
            "sessionId": session,
        });
        let begin = json!({
            "workspace": self.workspace,
            "connectionId": self.name,
            "uploadId": id,
            "sessionId": session,
            "fileName": file_name,
            "mime": mime,
            "totalBytes": bytes.len(),
            "totalChunks": bytes.len().div_ceil(UPLOAD_PIECE),
            "checksum": format!("sha256:{:x}", Sha256::digest(bytes)),
        });
        self.done("v4/attachment/begin", begin).await?;
        match self.send_pieces(upload.clone(), bytes).await {
            Ok(reference) => Ok(AttachmentRef {
                reference,
                file_name: file_name.to_owned(),
                mime: mime.to_owned(),
                bytes: bytes.len() as u64,
            }),
            Err(error) => {
                let _ = self.done("v4/attachment/abort", upload).await;
                Err(error)
            }
        }
    }

    async fn generate_text(&self, ask: &GenerateText) -> ApiResult<String> {
        #[derive(Deserialize)]
        struct Written {
            text: String,
        }
        let mut params = json!(ask);
        params["workspace"] = json!(self.workspace);
        let call = self.server.call("workspace/generateText", params, None);
        let written: Written = call.await?;
        Ok(written.text)
    }

    async fn cancel_generate_text(&self, operation_id: &str) -> ApiResult<()> {
        let params = json!({ "operationId": operation_id });
        self.done("workspace/cancelGenerateText", params).await
    }

    async fn update_account(&self, account: &AccountConfig) -> ApiResult<()> {
        self.server.push_account(account).await
    }
}

#[cfg(test)]
pub(super) mod tests {
    use tokio::io::{duplex, AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};

    use super::*;
    use crate::drivers::zcode::plans::tests::{table, Fixture};
    use crate::drivers::zcode::types::FramePayload;

    /// ZCode's side of a server, for a test to play.
    pub(in crate::drivers::zcode) struct Peer {
        hears: Lines<BufReader<DuplexStream>>,
        says: DuplexStream,
    }

    impl Peer {
        /// A server, and its other side. It ends as `report` says.
        pub(in crate::drivers::zcode) fn new(
            account: Account,
            report: ExitReport,
        ) -> (Arc<Server>, Self) {
            let (stdin, hears) = duplex(1024 * 1024);
            let (says, stdout) = duplex(1024 * 1024);
            let exit = std::future::ready(report);
            let server = Server::start(stdin, stdout, Arc::new(account), exit);
            let hears = BufReader::new(hears).lines();
            (server, Self { hears, says })
        }

        /// What it hears next; `None` once its input is closed.
        pub(in crate::drivers::zcode) async fn next(&mut self) -> Option<Value> {
            let line = self.hears.next_line().await.unwrap()?;
            Some(serde_json::from_str(&line).unwrap())
        }

        /// The next call, which is for `method`.
        async fn asked(&mut self, method: &str) -> Value {
            let call = self.next().await.expect("a call");
            assert_eq!(call["method"], method);
            call
        }

        async fn line(&mut self, line: &str) {
            self.says.write_all(format!("{line}\n").as_bytes()).await.unwrap();
        }

        async fn says(&mut self, message: Value) {
            self.line(&message.to_string()).await;
        }

        pub(in crate::drivers::zcode) async fn answers(&mut self, call: &Value, result: Value) {
            self.says(json!({ "id": call["id"], "result": result })).await;
        }

        async fn fails(&mut self, call: &Value, code: i64, message: &str) {
            let error = json!({ "code": code, "message": message });
            self.says(json!({ "id": call["id"], "error": error })).await;
        }

        /// The next call, which is to follow a conversation, answered with `id`.
        async fn followed_as(&mut self, id: &str) -> Value {
            let call = self.asked(SUBSCRIBE).await;
            self.answers(&call, json!({ "ack": { "subscriptionId": id, "mode": "full" } }))
                .await;
            call
        }
    }

    fn setup() -> (Arc<Server>, Peer) {
        Peer::new(Account::limited(None), ExitReport::default())
    }

    type Hears = mpsc::UnboundedReceiver<Inbound>;

    fn client(server: &Arc<Server>, lease: LeaseId) -> (Arc<dyn ZCodeApi>, Hears) {
        server.client(lease, Path::new("/work")).unwrap()
    }

    fn frame(session: &str, count: u64) -> Value {
        json!({
            "topic": topic_of(session),
            "fromSeq": count - 1,
            "toSeq": count,
            "payload": { "kind": "deltas", "deltas": [] },
        })
    }

    fn whole(subscription: &str, frame: &Value) -> Value {
        let params = json!({ "kind": "complete", "subscriptionId": subscription, "frame": frame });
        json!({ "method": "v4/conversation/frame", "params": params })
    }

    /// `frame` in pieces of `size` bytes.
    fn pieces(subscription: &str, name: &str, frame: &Value, size: usize) -> Vec<Value> {
        let text = frame.to_string();
        let count = text.len().div_ceil(size);
        let pieces = text.as_bytes().chunks(size).enumerate().map(|(index, piece)| {
            json!({
                "method": "v4/conversation/frame",
                "params": {
                    "kind": "fragment",
                    "subscriptionId": subscription,
                    "logicalFrameId": name,
                    "fragmentIndex": index,
                    "fragmentCount": count,
                    "logicalBytes": text.len(),
                    "dataBase64": BASE64.encode(piece),
                },
            })
        });
        pieces.collect()
    }

    fn missed(session: &str) -> Inbound {
        let session = session.to_owned();
        Inbound::Missed { session }
    }

    fn count_of(inbound: Option<Inbound>) -> u64 {
        match inbound {
            Some(Inbound::Frame(frame)) => {
                assert!(matches!(frame.payload, FramePayload::Deltas { .. }));
                frame.to
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn an_answer_says_done_refused_or_unclear() {
        let (server, mut zcode) = setup();
        let (api, _hears) = client(&server, 1);
        let playing = async {
            let call = zcode.asked("session/goal").await;
            assert_eq!(call["params"], json!({ "sessionId": "s1", "action": "clear" }));
            zcode.answers(&call, json!({ "goal": null })).await;
            let call = zcode.asked("session/goal").await;
            let said = "no turn for Authorization: Bearer sk-0123456789abcdef";
            zcode.fails(&call, -32004, said).await;
            let call = zcode.asked("session/goal").await;
            zcode.fails(&call, INTERNAL, "it fell over").await;
        };
        let asking = async {
            api.clear_goal("s1").await.unwrap();
            let refused = api.clear_goal("s1").await.unwrap_err();
            assert_eq!(refused.reason(), Some("-32004"));
            assert!(!format!("{refused:?}").contains("0123456789"), "{refused:?}");
            let unclear = api.clear_goal("s1").await.unwrap_err();
            assert_eq!(unclear, ApiError::Unclear("it fell over".to_owned()));
        };
        tokio::join!(playing, asking);
    }

    #[tokio::test(start_paused = true)]
    async fn what_nobody_answers_is_unclear_and_forgotten() {
        let (server, mut zcode) = setup();
        let (api, _hears) = client(&server, 1);
        let error = api.clear_goal("s1").await.unwrap_err();
        assert!(!error.did_nothing(), "{error}");
        assert!(server.state().pending.is_empty());

        // The answer comes after all, and is nobody's.
        let late = zcode.asked("session/goal").await;
        zcode.answers(&late, json!({})).await;
        let playing = async {
            let call = zcode.asked("session/goal").await;
            assert_ne!(call["id"], late["id"]);
            zcode.answers(&call, json!({})).await;
        };
        let (_, answer) = tokio::join!(playing, api.clear_goal("s1"));
        answer.unwrap();
    }

    #[tokio::test]
    async fn the_end_of_the_process_is_told_once_to_everybody() {
        let report = ExitReport {
            status: None,
            stderr: "out of memory".to_owned(),
        };
        let (server, mut zcode) = Peer::new(Account::limited(None), report.clone());
        let (api, mut first) = client(&server, 1);
        let (_, mut second) = client(&server, 2);
        let waiting = tokio::spawn({
            let api = Arc::clone(&api);
            async move { api.clear_goal("s1").await }
        });
        zcode.asked("session/goal").await;
        drop(zcode);

        assert_eq!(first.recv().await, Some(Inbound::Exited(report.clone())));
        assert_eq!(first.recv().await, None);
        assert_eq!(second.recv().await, Some(Inbound::Exited(report.clone())));
        let unclear = waiting.await.unwrap().unwrap_err();
        assert!(!unclear.did_nothing());
        let not_sent = api.clear_goal("s1").await.unwrap_err();
        assert!(matches!(not_sent, ApiError::NotSent(_)), "{not_sent}");
        assert_eq!(server.exited().await, report);
        assert!(server.client(3, Path::new("/work")).is_none());
    }

    #[tokio::test]
    async fn a_line_that_can_t_be_written_was_not_sent() {
        let (server, zcode) = setup();
        let (api, _hears) = client(&server, 1);
        let Peer { hears, says } = zcode;
        drop(hears);
        let error = api.clear_goal("s1").await.unwrap_err();
        assert!(matches!(error, ApiError::NotSent(_)), "{error}");
        assert!(!server.is_gone());
        drop(says);
        server.exited().await;
    }

    #[tokio::test]
    async fn everybody_hears_of_what_they_follow() {
        let (server, mut zcode) = setup();
        let (one, mut first) = client(&server, 1);
        let (two, mut second) = client(&server, 2);
        let playing = async {
            // Its first frame comes with the answer.
            let call = zcode.asked(SUBSCRIBE).await;
            assert_eq!(call["params"]["topic"], "conversation/s1");
            let ack = json!({ "ack": { "subscriptionId": "a", "mode": "full" } });
            let answer = json!({ "id": call["id"], "result": ack });
            let first = whole("a", &frame("s1", 1));
            zcode.line(&format!("{answer}\n{first}")).await;
            let other = zcode.followed_as("b").await;
            assert_ne!(other["params"]["connectionId"], call["params"]["connectionId"]);
        };
        let asking = async {
            one.follow("s1", None).await.unwrap();
            two.follow("s2", None).await.unwrap();
        };
        tokio::join!(playing, asking);

        zcode.says(whole("b", &frame("s2", 5))).await;
        for (session, state) in [("s1", "stopping"), ("s2", "ready"), ("s3", "ready")] {
            let params = json!({ "sessionId": session, "state": state });
            zcode
                .says(json!({ "method": "session/lifecycle/changed", "params": params }))
                .await;
        }
        zcode.says(whole("a", &frame("s1", 2))).await;
        assert_eq!(count_of(first.recv().await), 1);
        let change = first.recv().await;
        assert!(matches!(&change, Some(Inbound::Lifecycle(its)) if its.session_id == "s1"));
        assert_eq!(count_of(first.recv().await), 2);
        assert_eq!(count_of(second.recv().await), 5);
        let change = second.recv().await;
        assert!(matches!(&change, Some(Inbound::Lifecycle(its)) if its.session_id == "s2"));
        assert!(second.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_replaced_subscription_says_nothing_more() {
        let (server, mut zcode) = setup();
        let (api, mut hears) = client(&server, 1);
        let position = Position {
            log_epoch: "e1".to_owned(),
            seq: 7,
        };
        let playing = async {
            let first = zcode.followed_as("a").await;
            assert!(first["params"].get("base").is_none());
            let again = zcode.followed_as("b").await;
            assert_eq!(again["params"]["base"], json!({ "logEpoch": "e1", "seq": 7 }));
            assert_eq!(again["params"]["connectionId"], first["params"]["connectionId"]);
            zcode.says(whole("a", &frame("s1", 1))).await;
            zcode.says(whole("b", &frame("s1", 8))).await;

            let end = zcode.asked(UNSUBSCRIBE).await;
            assert_eq!(end["params"]["subscriptionId"], "b");
            assert_eq!(end["params"]["connectionId"], first["params"]["connectionId"]);
            zcode.says(whole("b", &frame("s1", 9))).await;
            zcode.answers(&end, json!({})).await;
        };
        let asking = async {
            api.follow("s1", None).await.unwrap();
            api.follow("s1", Some(&position)).await.unwrap();
            assert_eq!(count_of(hears.recv().await), 8);
            api.unfollow("s1").await.unwrap();
        };
        tokio::join!(playing, asking);
        assert!(hears.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_frame_in_pieces_comes_whole_or_not_at_all() {
        let (server, mut zcode) = setup();
        let (api, mut hears) = client(&server, 1);
        let (_, followed) = tokio::join!(zcode.followed_as("a"), api.follow("s1", None));
        followed.unwrap();

        for piece in pieces("a", "f1", &frame("s1", 1), 20) {
            zcode.says(piece).await;
        }
        let mut torn = pieces("a", "f2", &frame("s1", 2), 20);
        torn.remove(2);
        for piece in torn {
            zcode.says(piece).await;
        }
        let mut long = pieces("a", "f3", &frame("s1", 3), 40);
        for piece in &mut long {
            piece["params"]["logicalBytes"] = json!(50);
        }
        for piece in long {
            zcode.says(piece).await;
        }
        for piece in pieces("a", "f4", &frame("s1", 4), 1000) {
            zcode.says(piece).await;
        }
        assert_eq!(count_of(hears.recv().await), 1);
        // Once for each of the two, not for each piece.
        assert_eq!(hears.recv().await, Some(missed("s1")));
        assert_eq!(hears.recv().await, Some(missed("s1")));
        assert_eq!(count_of(hears.recv().await), 4);
    }

    #[tokio::test]
    async fn a_frame_that_can_t_be_read_is_told_to_whoever_it_may_be_for() {
        let (server, mut zcode) = setup();
        let (one, mut first) = client(&server, 1);
        let (two, mut second) = client(&server, 2);
        let playing = async {
            zcode.followed_as("a").await;
            zcode.followed_as("b").await;
        };
        let asking = async {
            one.follow("s1", None).await.unwrap();
            two.follow("s2", None).await.unwrap();
        };
        tokio::join!(playing, asking);

        zcode.says(whole("a", &json!({ "fromSeq": "none" }))).await;
        zcode.says(whole("a", &frame("s1", 2))).await;
        // Of these nobody knows whose they were.
        let torn = whole("a", &frame("s1", 3)).to_string();
        zcode.line(&torn[..torn.len() - 1]).await;
        zcode.says(json!({ "method": FRAME, "params": { "frame": frame("s1", 4) } })).await;
        assert_eq!(first.recv().await, Some(missed("s1")));
        assert_eq!(count_of(first.recv().await), 2);
        for _ in 0..2 {
            assert_eq!(first.recv().await, Some(missed("s1")));
            assert_eq!(second.recv().await, Some(missed("s2")));
        }
    }

    #[tokio::test]
    async fn a_conversation_is_one_leases_until_that_goes() {
        let (server, _zcode) = setup();
        assert!(server.claim(1, "s1"));
        assert!(server.claim(1, "s1"));
        assert!(!server.claim(2, "s1"));
        assert!(server.claim(2, "s2"));
        server.silence(1);
        assert!(server.claim(2, "s1"));
    }

    #[tokio::test]
    async fn closing_a_conversation_ends_only_the_lease_s_own_subscription() {
        let (server, mut zcode) = setup();
        let (one, mut first) = client(&server, 1);
        let (two, mut second) = client(&server, 2);
        let playing = async {
            zcode.followed_as("a").await;
            zcode.followed_as("b").await;
            let call = zcode.asked("session/lifecycle/stop").await;
            zcode.answers(&call, json!({})).await;
        };
        let asking = async {
            one.follow("s1", None).await.unwrap();
            two.follow("s1", None).await.unwrap();
            one.close_session("s1").await.unwrap();
        };
        tokio::join!(playing, asking);
        zcode.says(whole("a", &frame("s1", 1))).await;
        zcode.says(whole("b", &frame("s1", 2))).await;
        assert_eq!(count_of(second.recv().await), 2);
        assert!(first.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_conversation_that_isnt_there_is_closed_and_no_other_error_says_so() {
        let (server, mut zcode) = setup();
        let (api, _hears) = client(&server, 1);
        for (code, is_closed) in [("sessionNotFound", true), ("recoveryRequired", false)] {
            let error = json!({ "code": -32603, "message": "no", "data": { "code": code } });
            let playing = async {
                let call = zcode.asked("session/lifecycle/stop").await;
                zcode.says(json!({ "id": call["id"], "error": error })).await;
            };
            let ((), closed) = tokio::join!(playing, api.close_session("s1"));
            assert_eq!(closed.is_ok(), is_closed, "{code}");
        }
    }

    #[tokio::test]
    async fn a_conversation_that_is_to_be_opened_and_isnt_there_is_refused() {
        let (server, mut zcode) = setup();
        let (api, _hears) = client(&server, 1);
        for (message, is_missing) in [(NOT_IN_FOLDER, true), ("disk full", false)] {
            let error = json!({ "code": -32603, "message": message });
            let playing = async {
                let call = zcode.asked("session/resume").await;
                zcode.says(json!({ "id": call["id"], "error": error })).await;
            };
            let ((), opened) = tokio::join!(playing, api.resume_session("s1", &[]));
            let error = opened.unwrap_err();
            assert_eq!(error.reason() == Some(NO_SESSION), is_missing, "{message}");
            assert_eq!(error.to_string().contains("no conversation s1"), is_missing);
        }
    }

    #[tokio::test]
    async fn a_lease_that_goes_leaves_the_others_theirs() {
        let (server, mut zcode) = setup();
        let (one, mut first) = client(&server, 1);
        let (two, mut second) = client(&server, 2);
        let playing = async {
            zcode.followed_as("a").await;
            zcode.followed_as("b").await;
        };
        let asking = async {
            one.follow("s1", None).await.unwrap();
            two.follow("s1", None).await.unwrap();
        };
        tokio::join!(playing, asking);

        let followed = server.silence(1);
        assert_eq!(first.recv().await, None);
        let playing = async {
            let end = zcode.asked(UNSUBSCRIBE).await;
            assert_eq!(end["params"]["subscriptionId"], "a");
            zcode.answers(&end, json!({})).await;
        };
        tokio::join!(playing, server.unsubscribe(followed));
        zcode.says(whole("a", &frame("s1", 1))).await;
        zcode.says(whole("b", &frame("s1", 2))).await;
        assert_eq!(count_of(second.recv().await), 2);
    }

    /// The lease went while its answer was on the way.
    #[tokio::test]
    async fn a_subscription_nobody_wants_any_more_is_ended() {
        let (server, mut zcode) = setup();
        let (api, _hears) = client(&server, 1);
        let asking = tokio::spawn(async move { api.follow("s1", None).await });
        let call = zcode.asked(SUBSCRIBE).await;
        asking.abort();
        assert!(asking.await.unwrap_err().is_cancelled());
        assert!(server.silence(1).is_empty());
        zcode.answers(&call, json!({ "ack": { "subscriptionId": "a", "mode": "full" } })).await;
        let end = zcode.asked(UNSUBSCRIBE).await;
        assert_eq!(end["params"]["subscriptionId"], "a");
        assert_eq!(end["params"]["connectionId"], call["params"]["connectionId"]);
    }

    #[tokio::test]
    async fn what_zcode_asks_its_client_is_answered() {
        let (_server, mut zcode) = setup();
        let ask = |id: &str, method: &str| json!({ "id": id, "method": method, "params": {} });
        zcode.says(ask("server-1", "session/requestRuntimePreferences")).await;
        let answer = zcode.next().await.unwrap();
        assert_eq!(answer["id"], "server-1");
        assert_eq!(answer["result"], json!(RuntimePreferences::default()));

        zcode.says(ask("server-2", "session/readReplyLanguage")).await;
        assert_eq!(zcode.next().await.unwrap()["result"], json!({ "language": null }));

        // Both are left open; the next is refused.
        zcode.says(ask("server-3", "interaction/requestPermission")).await;
        zcode.says(ask("server-4", "automation/create")).await;
        let answer = zcode.next().await.unwrap();
        assert_eq!(answer["id"], "server-4");
        assert_eq!(answer["error"]["code"], NO_METHOD);

        let mut key = ask("server-5", "interaction/requestProviderRuntimeHeaders");
        key["params"] = json!({ "sessionId": "s1", "providerId": "account:zai-start-plan" });
        zcode.says(key).await;
        let answer = zcode.next().await.unwrap();
        assert_eq!(answer["result"]["headersApplied"], false);

        zcode.says(ask("server-6", "interaction/requestCredentialCipher")).await;
        assert_eq!(zcode.next().await.unwrap()["result"]["result"]["ok"], false);
    }

    #[tokio::test]
    async fn a_line_that_can_t_be_read_is_passed_over() {
        let (server, mut zcode) = setup();
        let (api, _hears) = client(&server, 1);
        zcode.line("(node:1) a warning").await;
        zcode.line("{\"method\":\"v4/conversation/frame\",\"params\":{}}").await;
        zcode.line("{\"method\":\"state.updated\",\"params\":{\"type\":1}}").await;
        let playing = async {
            let call = zcode.asked("v4/commands/query").await;
            zcode.answers(&call, json!({ "results": "none" })).await;
        };
        let (_, answer) = tokio::join!(playing, api.command_record("s1", "c1"));
        assert!(matches!(answer, Err(ApiError::Unclear(_))), "{answer:?}");
    }

    #[test]
    fn an_answer_that_is_too_long_still_says_whose_it_is() {
        assert_eq!(answered_id("{\"id\":17,\"result\":{\"messages\":["), Some(17));
        assert_eq!(answered_id("{\"method\":\"x\",\"params\":"), None);
        assert_eq!(answered_id("{\"id\":\"server-1\",\"result\":"), None);
    }

    #[tokio::test]
    async fn the_plans_are_told_again_only_when_they_changed() {
        const TELL: &str = "provider/updateAccountConfig";
        const PLAN: &str = "account:zai-individual-coding-plan";
        let fixture = Fixture::new();
        let (server, mut zcode) =
            Peer::new(Account::own(Some(table()), fixture.home()), ExitReport::default());
        let playing = async {
            let call = zcode.asked(TELL).await;
            assert_eq!(call["params"]["states"][PLAN]["entitled"], false);
            zcode.fails(&call, INTERNAL, "busy").await;
            // It wasn't taken, so it is told once more.
            let call = zcode.asked(TELL).await;
            zcode.answers(&call, json!({ "status": "applied" })).await;
        };
        let telling = async {
            server.tell_account().await.unwrap_err();
            server.tell_account().await.unwrap();
            server.tell_account().await.unwrap();
        };
        tokio::join!(playing, telling);

        let selected = json!({
            "providerFamilyConnectionSelections": { "zai": { "kind": "individual-coding-plan" } },
        });
        let _signed_in = fixture
            .has("setting.json", selected)
            .has("credentials.json", json!({ "oauth:zai:access_token": "a-login" }));
        let playing = async {
            let call = zcode.asked(TELL).await;
            assert_eq!(call["params"]["states"][PLAN]["entitled"], true);
            assert!(!call.to_string().contains("a-login"));
            zcode.answers(&call, json!({ "status": "applied" })).await;
        };
        let (_, told) = tokio::join!(playing, server.tell_account());
        told.unwrap();
    }
}
