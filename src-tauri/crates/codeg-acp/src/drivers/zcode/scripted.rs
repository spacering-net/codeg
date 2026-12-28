//! zcode driver: `scripted`. A ZCode server that a test plays, and the
//! recordings of the real one.
//!
//! [`ScriptedServer`] writes down every call and answers it from a script, in
//! ZCode's own JSON, so what a test scripts is read as the real thing is:
//!
//! ```ignore
//! let pool = Arc::new(ScriptedPool::new());
//! let server = pool.server();
//! server.fail("sendText", ApiError::Unclear("timed out".to_owned()));
//! let release = server.hold("stop");
//! // … what is tested, with a driver that has `pool` …
//! assert_eq!(server.names(), ["createSession", "follow", "sendText", "stop"]);
//! ```
//!
//! A command is a call by its `type`, any other call by its method's name. One
//! the script says nothing of is answered by the recording that is being
//! [played](ScriptedServer::play), for as long as that goes on: another command
//! than the one that comes next in there fails the test. Without a recording it
//! is answered as a server would that has done it and has nothing in it.
//!
//! [`ScriptedPool`] leases such a server to drivers. Each lease follows sessions
//! of its own and hears of those alone, and has its own end.

use std::collections::{HashMap, VecDeque};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use codeg_protocol::agent::ResolvedLaunch;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Notify};

use super::pool::{Hold, Lease, ServerPool, StartError};
use super::transport::{read_ack, ApiError, ApiResult, Inbound, ZCodeApi};
use super::types::{
    AccountConfig, Ack, AttachmentRef, Base, Command, CommandRecord, CommandResult, Frame,
    FrameEnvelope, GenerateText, Lifecycle, McpServerConfig, Position, RewindPreview, RewindScope,
    RowId, RowTarget, RowsPage, SessionInfo,
};
use crate::acp::stderr_tail::StderrTail;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

const FRAME: &str = "v4/conversation/frame";
const LIFECYCLE: &str = "session/lifecycle/changed";

// ---------------------------------------------------------------------------
// Recordings
// ---------------------------------------------------------------------------

/// What went over the wire between a client and the real app-server
/// (`tests/recordings/zcode`; each case has a `case.md`).
#[derive(Debug, Clone)]
pub struct Recording {
    /// `<case>/<file>`.
    pub name: String,
    lines: Vec<Line>,
}

#[derive(Debug, Clone, Deserialize)]
struct Line {
    /// `c2a` for what the client sent, `a2c` for what ZCode did.
    dir: String,
    #[serde(rename = "line")]
    message: Value,
}

impl Recording {
    /// The folder of the cases.
    pub fn folder() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recordings/zcode/4.2.1")
    }

    /// The recording `name`, such as `guide/wire.ndjson`.
    ///
    /// # Panics
    ///
    /// When there is none.
    pub fn load(name: &str) -> Self {
        let path = Self::folder().join(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let read = |line: &str| -> Line {
            serde_json::from_str(line).expect("a recording has JSON lines")
        };
        Self {
            name: name.to_owned(),
            lines: text.lines().map(read).collect(),
        }
    }

    /// Every one of them, but for that of the `zcode-acp` bridge's own protocol.
    pub fn all() -> Vec<Self> {
        let list = |folder: PathBuf| -> Vec<String> {
            let entries = std::fs::read_dir(folder).expect("the recordings are there");
            let name = |entry: std::io::Result<std::fs::DirEntry>| {
                entry.unwrap().file_name().into_string().unwrap()
            };
            let mut names: Vec<String> = entries.map(name).collect();
            names.sort();
            names
        };
        let mut all = Vec::new();
        for case in list(Self::folder()) {
            for file in list(Self::folder().join(&case)) {
                if file.ends_with(".ndjson") && file != "wire.bridge.ndjson" {
                    all.push(Self::load(&format!("{case}/{file}")));
                }
            }
        }
        all
    }

    /// What the client asked, as method and params, with the answer: the
    /// `result`, or the `error`.
    pub fn asked(&self) -> Vec<(&str, &Value, &Value)> {
        let answers = self.answers();
        let asked = self.lines.iter().filter(|line| line.dir == "c2a");
        asked
            .filter_map(|line| {
                let method = line.message["method"].as_str()?;
                let answer = answers.get(&line.message["id"].to_string())?;
                Some((method, &line.message["params"], *answer))
            })
            .collect()
    }

    /// ZCode's answers, by the id of what they answer.
    fn answers(&self) -> HashMap<String, &Value> {
        let mut answers = HashMap::new();
        for line in &self.lines {
            if line.dir == "a2c" && line.message.get("method").is_none() {
                let result = line.message.get("result");
                let answer = result.unwrap_or_else(|| &line.message["error"]);
                answers.insert(line.message["id"].to_string(), answer);
            }
        }
        answers
    }

    /// What ZCode said or asked by itself, as method and params.
    pub fn told(&self) -> impl Iterator<Item = (&str, &Value)> {
        let told = self.lines.iter().filter(|line| line.dir == "a2c");
        told.filter_map(|line| Some((line.message["method"].as_str()?, &line.message["params"])))
    }

    /// Its frames, of whatever conversation.
    ///
    /// # Panics
    ///
    /// When one can't be read.
    pub fn frames(&self) -> Vec<Frame> {
        self.told()
            .filter(|(method, _)| *method == FRAME)
            .map(|(_, params)| read_frame(params.clone()))
            .collect()
    }
}

fn read_frame(params: Value) -> Frame {
    match serde_json::from_value(params) {
        Ok(FrameEnvelope::Complete { frame, .. }) => frame,
        other => panic!("no whole frame: {other:?}"),
    }
}

/// What the client had ZCode do, and what followed until the next time.
#[derive(Debug, Default)]
struct Act {
    /// The call it is ([module docs](self)); nothing before the first one.
    name: String,
    /// The command's id.
    id: String,
    answer: Value,
    /// The frames and lifecycle changes, as method and params.
    told: Vec<(String, Value)>,
}

/// A recording that is being played.
#[derive(Debug)]
struct Playing {
    name: String,
    /// What comes next.
    acts: VecDeque<Act>,
    /// What was told by now and nobody heard, as it is in the recording: that
    /// session isn't followed yet.
    unheard: Vec<(String, Value)>,
    /// The driver's ids of the recorded commands.
    ids: HashMap<String, String>,
    /// What `session/resume` answered.
    session: Option<Value>,
}

impl Playing {
    fn new(recording: &Recording) -> Self {
        let answers = recording.answers();
        let answer_to = |message: &Value| -> Value {
            let answer = answers.get(&message["id"].to_string());
            answer.map_or(Value::Null, |answer| (*answer).clone())
        };
        let mut session = None;
        let mut acts = VecDeque::from([Act::default()]);
        for line in &recording.lines {
            let params = &line.message["params"];
            match (line.dir.as_str(), line.message["method"].as_str()) {
                ("c2a", Some("session/resume")) => session = Some(answer_to(&line.message)),
                ("c2a", Some("v4/command" | "session/send")) => acts.push_back(Act {
                    name: params["type"].as_str().unwrap_or("rewind").to_owned(),
                    id: params["commandId"].as_str().unwrap_or_default().to_owned(),
                    answer: answer_to(&line.message),
                    told: Vec::new(),
                }),
                ("a2c", Some(method @ (FRAME | LIFECYCLE))) => {
                    if let Some(act) = acts.back_mut() {
                        act.told.push((method.to_owned(), params.clone()));
                    }
                }
                _ => {}
            }
        }
        let before = acts.pop_front().unwrap_or_default();
        Self {
            name: recording.name.clone(),
            acts,
            unheard: before.told,
            ids: HashMap::new(),
            session,
        }
    }

    /// Do the next act, whose command the driver has sent under `id`: its answer.
    fn act(&mut self, id: &str) -> Option<Value> {
        let act = self.acts.pop_front()?;
        self.ids.insert(act.id, id.to_owned());
        self.unheard.extend(act.told);
        Some(act.answer)
    }

    /// Tell `clients` what they haven't heard.
    fn tell(&mut self, clients: &[Client]) {
        for (method, params) in mem::take(&mut self.unheard) {
            let mut said = params.clone();
            rename(&mut said, &self.ids);
            let inbound = if method == FRAME {
                Inbound::Frame(read_frame(said))
            } else {
                Inbound::Lifecycle(read(said).expect("a lifecycle is read"))
            };
            if !send(clients, &inbound) {
                self.unheard.push((method, params));
            }
        }
    }
}

/// Put `ids` in the place of the recorded ones, also in a queue item's.
fn rename(value: &mut Value, ids: &HashMap<String, String>) {
    match value {
        Value::String(text) => {
            let (prefix, id) = match text.strip_prefix("queue_") {
                Some(id) => ("queue_", id),
                None => ("", text.as_str()),
            };
            if let Some(own) = ids.get(id) {
                *text = format!("{prefix}{own}");
            }
        }
        Value::Array(entries) => {
            for entry in entries {
                rename(entry, ids);
            }
        }
        Value::Object(fields) => {
            for field in fields.values_mut() {
                rename(field, ids);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

// ---------------------------------------------------------------------------
// The server
// ---------------------------------------------------------------------------

/// A call as it was made: its name, and its arguments by theirs.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub name: &'static str,
    pub args: Value,
}

/// What is scripted for one call.
#[derive(Default)]
struct Step {
    /// It waits until the test lets it go on.
    held: Option<oneshot::Receiver<()>>,
    /// `None` is the recording's, or the default one.
    answer: Option<ApiResult<Value>>,
}

/// A server a test plays (module docs).
#[derive(Default)]
pub struct ScriptedServer {
    calls: Mutex<Vec<Call>>,
    script: Mutex<HashMap<String, VecDeque<Step>>>,
    /// Notified with every call.
    called: Notify,
    /// Notified when the process goes away.
    gone: Notify,
    state: Mutex<ServerState>,
}

#[derive(Default)]
struct ServerState {
    /// Those that have a lease.
    clients: Vec<Client>,
    /// How many leases there were.
    leased: usize,
    playing: Option<Playing>,
    is_reserved: bool,
    is_gone: bool,
    /// The driver did something else than the recording has.
    strayed: Option<String>,
}

/// What the server has for one lease.
struct Client {
    lease: usize,
    inbound: mpsc::UnboundedSender<Inbound>,
    /// The sessions it opened.
    opened: Vec<String>,
    /// Those nobody else is to open.
    claimed: Vec<String>,
    followed: Vec<String>,
}

impl ServerState {
    fn tell(&mut self) {
        if let Some(playing) = &mut self.playing {
            playing.tell(&self.clients);
        }
    }

    fn client(&mut self, lease: usize) -> Option<&mut Client> {
        self.clients.iter_mut().find(|client| client.lease == lease)
    }
}

/// Tell those of `clients` whom it is for; `false` when there are none.
fn send(clients: &[Client], inbound: &Inbound) -> bool {
    let is_for = |client: &&Client| match inbound {
        Inbound::Frame(frame) => client.followed.contains(&frame.session),
        Inbound::Missed { session } => client.followed.contains(session),
        Inbound::Lifecycle(Lifecycle { session_id, .. }) => {
            client.opened.contains(session_id) || client.followed.contains(session_id)
        }
        Inbound::Exited(_) => true,
    };
    let mut is_heard = false;
    for client in clients.iter().filter(is_for) {
        is_heard |= client.inbound.send(inbound.clone()).is_ok();
    }
    is_heard
}

impl ScriptedServer {
    pub fn new() -> Self {
        Self::default()
    }

    /// One more lease on it.
    pub fn lease(self: &Arc<Self>) -> Lease {
        let (inbound, hears) = mpsc::unbounded_channel();
        let mut state = lock(&self.state);
        state.leased += 1;
        let lease = state.leased;
        state.clients.push(Client {
            lease,
            inbound,
            opened: Vec::new(),
            claimed: Vec::new(),
            followed: Vec::new(),
        });
        Lease {
            api: Arc::new(ScriptedApi {
                server: Arc::clone(self),
                lease,
            }),
            inbound: hears,
            hold: Arc::new(ScriptedHold {
                server: Arc::clone(self),
                lease,
            }),
            version: Some("0.18.4".to_owned()),
            home: None,
            config: None,
            stderr: Arc::new(StderrTail::default()),
        }
    }

    /// Answer the next call of `name` that nothing is scripted for yet. For a
    /// command that is its whole [`Ack`].
    pub fn answer(&self, name: &str, answer: Value) {
        self.push(name, Ok(answer));
    }

    /// The same, with an error.
    pub fn fail(&self, name: &str, error: ApiError) {
        self.push(name, Err(error));
    }

    /// Hold the next call of `name` that nothing is scripted for yet until the
    /// sender is used or dropped. The answer that is scripted next, before the
    /// call is made, is its own, whatever other calls come in meanwhile.
    #[must_use = "the call goes on once this is dropped"]
    pub fn hold(&self, name: &str) -> oneshot::Sender<()> {
        let (release, held) = oneshot::channel();
        let step = Step {
            held: Some(held),
            answer: None,
        };
        let mut script = lock(&self.script);
        script.entry(name.to_owned()).or_default().push_back(step);
        release
    }

    fn push(&self, name: &str, answer: ApiResult<Value>) {
        let mut script = lock(&self.script);
        let steps = script.entry(name.to_owned()).or_default();
        let answer = Some(answer);
        match steps.back_mut() {
            Some(step) if step.answer.is_none() => step.answer = answer,
            _ => steps.push_back(Step { held: None, answer }),
        }
    }

    /// Go through `recording` as the driver does what its client did: a command
    /// is answered as the next one there was, whose type it has to be of, and what
    /// came of it is told, under the driver's id. A session's frames come once it
    /// is followed. What the driver does beyond the recording is to be
    /// [scripted](Self::answer).
    pub fn play(&self, recording: &Recording) {
        let mut state = lock(&self.state);
        state.playing = Some(Playing::new(recording));
        state.tell();
    }

    /// What of the recording is still to be done, by the names of the calls.
    pub fn to_play(&self) -> Vec<String> {
        self.check();
        let state = lock(&self.state);
        let acts = state.playing.iter().flat_map(|playing| &playing.acts);
        acts.map(|act| act.name.clone()).collect()
    }

    /// Tell every lease whom it is for: a frame those that follow its session, an
    /// exit all of them, and it is their end. `false` when there is none.
    pub fn say(&self, inbound: Inbound) -> bool {
        let mut state = lock(&self.state);
        let is_heard = send(&state.clients, &inbound);
        if matches!(inbound, Inbound::Exited(_)) {
            state.is_gone = true;
            state.clients.clear();
            self.gone.notify_waiters();
        }
        is_heard
    }

    /// The sessions followed now, by whatever lease.
    pub fn followed(&self) -> Vec<String> {
        let state = lock(&self.state);
        let followed = state.clients.iter().flat_map(|client| &client.followed);
        followed.cloned().collect()
    }

    /// How many leases there are on it now.
    pub fn leases(&self) -> usize {
        lock(&self.state).clients.len()
    }

    /// Whether a driver took it out of the pool.
    pub fn is_reserved(&self) -> bool {
        lock(&self.state).is_reserved
    }

    /// Whether nobody gets onto it any more: it is out of the pool, or it ended,
    /// as it does with its last lease.
    fn is_over(&self) -> bool {
        let state = lock(&self.state);
        let was_left = state.leased > 0 && state.clients.is_empty();
        state.is_reserved || state.is_gone || was_left
    }

    fn let_go(&self, lease: usize) {
        let mut state = lock(&self.state);
        state.clients.retain(|client| client.lease != lease);
    }

    /// # Panics
    ///
    /// When the driver did something else than the recording has.
    fn check(&self) {
        let strayed = lock(&self.state).strayed.clone();
        if let Some(strayed) = strayed {
            panic!("{strayed}");
        }
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.check();
        lock(&self.calls).clone()
    }

    /// The names of the calls so far, in order.
    pub fn names(&self) -> Vec<&'static str> {
        self.calls().iter().map(|call| call.name).collect()
    }

    /// The arguments of every call of `name` so far.
    pub fn calls_of(&self, name: &str) -> Vec<Value> {
        let calls = self.calls().into_iter();
        let its = calls.filter(|call| call.name == name);
        its.map(|call| call.args).collect()
    }

    /// The arguments of the `nth` call of `name`, counted from 1, once it was
    /// made.
    pub async fn called(&self, name: &str, nth: usize) -> Value {
        loop {
            let news = self.called.notified();
            tokio::pin!(news);
            // Before looking: a call made in between isn't missed.
            news.as_mut().enable();
            if let Some(args) = self.calls_of(name).into_iter().nth(nth.saturating_sub(1)) {
                return args;
            }
            news.await;
        }
    }

    /// Write down a call that came with `lease`, wait if it is held, and say what
    /// is scripted for it.
    async fn scripted(
        &self,
        lease: usize,
        name: &'static str,
        args: Value,
    ) -> ApiResult<Option<Value>> {
        if lock(&self.state).client(lease).is_none() {
            return Err(ApiError::NotSent("the lease is over".to_owned()));
        }
        let step = {
            let mut script = lock(&self.script);
            script.get_mut(name).and_then(VecDeque::pop_front)
        };
        lock(&self.calls).push(Call { name, args });
        self.called.notify_waiters();
        let step = step.unwrap_or_default();
        if let Some(held) = step.held {
            let gone = self.gone.notified();
            tokio::pin!(gone);
            // Before looking: an exit in between isn't missed.
            gone.as_mut().enable();
            let is_gone = lock(&self.state).is_gone;
            if !is_gone {
                tokio::select! {
                    _ = held => {}
                    () = gone => {}
                }
            }
            if lock(&self.state).is_gone {
                return Err(ApiError::Unclear("the process is gone".to_owned()));
            }
        }
        step.answer.transpose()
    }

    /// Have the recording go on with the command `name`, sent under `id`: its
    /// answer. `None` when none is played, or it is through.
    ///
    /// # Panics
    ///
    /// When it goes on with another one, and whoever looks at the calls after
    /// that does, too: this may be a task nobody waits for.
    fn played(&self, name: &str, id: &str) -> Option<Value> {
        let mut state = lock(&self.state);
        let playing = state.playing.as_mut()?;
        let next = &playing.acts.front()?.name;
        if next == name {
            return playing.act(id);
        }
        let strayed = format!("{name} was sent where {} has {next}", playing.name);
        state.strayed = Some(strayed.clone());
        drop(state);
        self.called.notify_waiters();
        panic!("{strayed}");
    }

    /// What the recording says that a session offers, or else one model.
    fn session(&self) -> Value {
        let state = lock(&self.state);
        let recorded = state.playing.as_ref();
        let recorded = recorded.and_then(|playing| playing.session.clone());
        recorded.unwrap_or_else(|| {
            let model = json!({ "providerId": "custom:codeg", "modelId": "fake-1" });
            json!({
                "settings": {
                    "model": {
                        "available": [{ "ref": model, "label": "Fake", "providerLabel": "Codeg" }],
                        "current": model,
                    },
                },
                "slashCommands": [
                    { "name": "compact", "description": "Compact the conversation" },
                    { "name": "goal", "description": "Set a goal", "inputHint": "<objective>" },
                    { "name": "init", "description": "Write AGENTS.md" },
                ],
            })
        })
    }
}

fn read<T: DeserializeOwned>(answer: Value) -> ApiResult<T> {
    serde_json::from_value(answer).map_err(|error| ApiError::Unclear(error.to_string()))
}

impl Drop for ScriptedServer {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.check();
        }
    }
}

/// What one lease asks of the server.
struct ScriptedApi {
    server: Arc<ScriptedServer>,
    lease: usize,
}

impl ScriptedApi {
    async fn call<T: DeserializeOwned>(
        &self,
        name: &'static str,
        args: Value,
        default: Value,
    ) -> ApiResult<T> {
        let answer = self.server.scripted(self.lease, name, args).await?;
        read(answer.unwrap_or(default))
    }

    /// `change` what the server has for this lease, and hear what is new with
    /// that.
    fn change(&self, change: impl FnOnce(&mut Client)) {
        let mut state = lock(&self.server.state);
        if let Some(client) = state.client(self.lease) {
            change(client);
        }
        state.tell();
    }
}

#[async_trait]
impl ZCodeApi for ScriptedApi {
    async fn command(
        &self,
        session: Option<&str>,
        id: &str,
        command: &Command,
        base: Option<&Base>,
    ) -> ApiResult<Ack> {
        let name = command.name();
        let sent = serde_json::to_value(command).expect("a command is JSON");
        let mut args = json!({ "session": session, "id": id, "payload": sent["payload"] });
        if let Some(base) = base {
            args["base"] = json!(base);
        }
        let scripted = self.server.scripted(self.lease, name, args).await?;
        let ack = scripted.or_else(|| self.server.played(name, id));
        let ack = ack.unwrap_or_else(|| {
            let result = match command {
                Command::CreateSession(_) | Command::ForkAssistant { .. } => {
                    json!({ "type": name, "sessionId": "sess_new" })
                }
                _ => Value::Null,
            };
            json!({ "status": "accepted", "result": result })
        });
        let ack = read_ack(read(ack)?);
        let result = ack.as_ref().ok().and_then(|ack| ack.result.as_ref());
        let opened = match result {
            Some(
                CommandResult::CreateSession { session_id }
                | CommandResult::ForkAssistant { session_id },
            ) => Some(session_id.clone()),
            _ => None,
        };
        self.change(|client| client.opened.extend(opened));
        ack
    }

    async fn command_record(&self, session: &str, id: &str) -> ApiResult<CommandRecord> {
        let args = json!({ "session": session, "id": id });
        self.call("command_record", args, json!({})).await
    }

    async fn follow(&self, session: &str, since: Option<&Position>) -> ApiResult<()> {
        let args = json!({ "session": session, "since": since });
        self.call::<()>("follow", args, Value::Null).await?;
        self.change(|client| {
            if !client.followed.iter().any(|followed| followed == session) {
                client.followed.push(session.to_owned());
            }
        });
        Ok(())
    }

    async fn unfollow(&self, session: &str) -> ApiResult<()> {
        let args = json!({ "session": session });
        self.call::<()>("unfollow", args, Value::Null).await?;
        self.change(|client| client.followed.retain(|followed| followed != session));
        Ok(())
    }

    async fn rows_page(&self, session: &str, before: RowId, limit: u32) -> ApiResult<RowsPage> {
        let args = json!({ "session": session, "before": before, "limit": limit });
        let none = json!({ "rows": [], "atSeq": 0, "atLogEpoch": "", "hasMore": false });
        self.call("rows_page", args, none).await
    }

    async fn resume_session(
        &self,
        session: &str,
        mcp_servers: &[McpServerConfig],
    ) -> ApiResult<SessionInfo> {
        let args = json!({ "session": session, "mcp_servers": mcp_servers });
        let offers = self.server.session();
        let info = self.call("resume_session", args, offers).await?;
        self.change(|client| client.opened.push(session.to_owned()));
        Ok(info)
    }

    async fn read_session(&self, session: &str) -> ApiResult<SessionInfo> {
        let args = json!({ "session": session });
        self.call("read_session", args, self.server.session()).await
    }

    async fn close_session(&self, session: &str) -> ApiResult<()> {
        let args = json!({ "session": session });
        self.call::<()>("close_session", args, Value::Null).await?;
        self.change(|client| client.followed.retain(|followed| followed != session));
        Ok(())
    }

    async fn clear_goal(&self, session: &str) -> ApiResult<()> {
        let args = json!({ "session": session });
        self.call("clear_goal", args, Value::Null).await
    }

    async fn rewind_preview(
        &self,
        session: &str,
        target: &RowTarget,
        base: &Base,
    ) -> ApiResult<RewindPreview> {
        let args = json!({ "session": session, "target": target, "base": base });
        self.call("rewind_preview", args, json!({ "canApply": true }))
            .await
    }

    async fn rewind(&self, session: &str, message: &str, scope: RewindScope) -> ApiResult<()> {
        let args = json!({ "session": session, "message": message, "scope": scope.as_str() });
        if let Some(answer) = self.server.scripted(self.lease, "rewind", args).await? {
            return read(answer);
        }
        self.server.played("rewind", "");
        lock(&self.server.state).tell();
        Ok(())
    }

    async fn upload(
        &self,
        session: &str,
        file_name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> ApiResult<AttachmentRef> {
        let size = bytes.len();
        let args = json!({
            "session": session, "file_name": file_name, "mime": mime, "bytes": size,
        });
        let uploaded = json!({
            "ref": format!("attachment:{file_name}"), "fileName": file_name, "mime": mime,
            "bytes": size,
        });
        self.call("upload", args, uploaded).await
    }

    async fn generate_text(&self, ask: &GenerateText) -> ApiResult<String> {
        self.call("generate_text", json!(ask), json!("")).await
    }

    async fn cancel_generate_text(&self, operation_id: &str) -> ApiResult<()> {
        let args = json!({ "operation_id": operation_id });
        self.call("cancel_generate_text", args, Value::Null).await
    }

    async fn update_account(&self, account: &AccountConfig) -> ApiResult<()> {
        self.call("update_account", json!(account), Value::Null)
            .await
    }
}

/// One lease's hold on the server.
struct ScriptedHold {
    server: Arc<ScriptedServer>,
    lease: usize,
}

#[async_trait]
impl Hold for ScriptedHold {
    fn claim(&self, session: &str) -> bool {
        let mut state = lock(&self.server.state);
        let has_it = |client: &Client| client.claimed.iter().any(|its| its == session);
        if state.clients.iter().any(|client| client.lease != self.lease && has_it(client)) {
            return false;
        }
        if let Some(client) = state.client(self.lease) {
            client.claimed.push(session.to_owned());
        }
        true
    }

    fn reserve(&self) -> bool {
        let mut state = lock(&self.server.state);
        let is_alone = state.clients.len() == 1 && state.client(self.lease).is_some();
        state.is_reserved |= is_alone;
        is_alone
    }

    async fn release(&self) {
        self.server.let_go(self.lease);
    }
}

impl Drop for ScriptedHold {
    fn drop(&mut self) {
        self.server.let_go(self.lease);
    }
}

// ---------------------------------------------------------------------------
// The pool
// ---------------------------------------------------------------------------

/// Leases one [`ScriptedServer`] to all, whatever the launch, and another one
/// once that is over.
#[derive(Default)]
pub struct ScriptedPool {
    server: Mutex<Arc<ScriptedServer>>,
    refusal: Mutex<Option<StartError>>,
    leased: Mutex<Vec<(ResolvedLaunch, PathBuf)>>,
}

impl ScriptedPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// The server the next lease is on. A new one, with nothing in its script,
    /// when the last one was taken out of the pool, has lost its last lease or is
    /// gone: a test that looks at that later keeps it.
    pub fn server(&self) -> Arc<ScriptedServer> {
        let mut server = lock(&self.server);
        if server.is_over() {
            *server = Arc::default();
        }
        Arc::clone(&server)
    }

    /// The next lease fails so.
    pub fn refuse(&self, error: StartError) {
        *lock(&self.refusal) = Some(error);
    }

    /// What it was asked for a lease for so far.
    pub fn leased(&self) -> Vec<(ResolvedLaunch, PathBuf)> {
        lock(&self.leased).clone()
    }
}

#[async_trait]
impl ServerPool for ScriptedPool {
    async fn lease(&self, launch: &ResolvedLaunch, folder: &Path) -> Result<Lease, StartError> {
        lock(&self.leased).push((launch.clone(), folder.to_path_buf()));
        if let Some(error) = lock(&self.refusal).take() {
            return Err(error);
        }
        Ok(self.server().lease())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::zcode::rows::{Applied, News, Rows};
    use crate::drivers::zcode::types::{
        CreateSession, Delivery, FramePayload, LifecycleState, ModelSelection, SendText,
        SessionConfig,
    };

    fn create() -> Command {
        Command::CreateSession(Box::new(CreateSession {
            workspace_id: "/project".to_owned(),
            config: SessionConfig::default(),
            mcp_servers: Vec::new(),
        }))
    }

    fn text(text: &str) -> Command {
        Command::SendText(SendText {
            text: text.to_owned(),
            attachments: Vec::new(),
            requested_delivery: Delivery::Queue,
            held_queue: None,
        })
    }

    fn stop() -> Command {
        Command::Stop {
            expected_foreground_execution_id: None,
        }
    }

    fn write() -> GenerateText {
        GenerateText {
            selection: ModelSelection {
                provider_id: "p".to_owned(),
                model_id: "m".to_owned(),
                options: None,
            },
            messages: Vec::new(),
            query_source: "codeg".to_owned(),
            operation_id: "op_1".to_owned(),
        }
    }

    fn server() -> Arc<ScriptedServer> {
        Arc::new(ScriptedServer::new())
    }

    #[tokio::test]
    async fn a_call_is_answered_from_the_script_and_written_down() {
        let server = server();
        let lease = server.lease();
        let api = &lease.api;
        server.fail("sendText", ApiError::Unclear("timed out".to_owned()));
        let lost = api.command(Some("sess_a"), "c_1", &text("hi"), None).await;
        assert_eq!(lost, Err(ApiError::Unclear("timed out".to_owned())));
        let sent = api.command(Some("sess_a"), "c_1", &text("hi"), None).await;
        assert!(sent.is_ok());

        server.answer(
            "stop",
            json!({ "status": "noop", "reasonCode": "guard.stopTargetChanged" }),
        );
        let base = Base {
            revision: 7,
            log_epoch: "epoch".to_owned(),
        };
        let stopped = api.command(Some("sess_a"), "c_2", &stop(), Some(&base)).await;
        let reason = stopped.unwrap().reason_code;
        assert_eq!(reason.as_deref(), Some("guard.stopTargetChanged"));

        assert_eq!(server.names(), ["sendText", "sendText", "stop"]);
        assert_eq!(
            server.calls_of("stop"),
            [json!({
                "session": "sess_a", "id": "c_2", "payload": {},
                "base": { "baseRevision": 7, "baseLogEpoch": "epoch" },
            })]
        );
    }

    #[tokio::test]
    async fn every_call_the_script_leaves_out_has_an_answer() {
        let server = server();
        let lease = server.lease();
        let api = &lease.api;
        let target = RowTarget {
            row_id: 1,
            entity_id: "msg_1".to_owned(),
        };
        let base = Base {
            revision: 1,
            log_epoch: "epoch".to_owned(),
        };
        let account = AccountConfig {
            revision: "1".to_owned(),
            based_on_z_code_builtin_revision: "1".to_owned(),
            providers: Default::default(),
            states: Default::default(),
        };

        let created = api.command(None, "c_1", &create(), None).await.unwrap();
        assert!(matches!(created.result, Some(CommandResult::CreateSession { .. })));
        assert_eq!(api.command_record("s", "c_1").await.unwrap().ack, None);
        api.follow("s", None).await.unwrap();
        assert!(api.rows_page("s", 9, 200).await.unwrap().rows.is_empty());
        api.resume_session("s", &[]).await.unwrap();
        let session = api.read_session("s").await.unwrap();
        assert_eq!(session.settings.model.available.len(), 1);
        assert_eq!(session.slash_commands.len(), 3);
        api.clear_goal("s").await.unwrap();
        let preview = api.rewind_preview("s", &target, &base).await.unwrap();
        assert!(preview.can_apply);
        api.rewind("s", "msg_1", RewindScope::Both).await.unwrap();
        let uploaded = api.upload("s", "a.png", "image/png", b"abc").await;
        assert_eq!(uploaded.unwrap().bytes, 3);
        api.generate_text(&write()).await.unwrap();
        api.cancel_generate_text("op_1").await.unwrap();
        api.update_account(&account).await.unwrap();
        assert_eq!(server.followed(), ["s"]);
        api.unfollow("s").await.unwrap();
        api.close_session("s").await.unwrap();
        assert!(server.followed().is_empty());
    }

    #[tokio::test]
    async fn a_held_call_waits_until_it_is_let_go_and_keeps_its_answer() {
        let server = server();
        let lease = server.lease();
        let release = server.hold("generate_text");
        server.answer("generate_text", json!("late"));

        let writing = tokio::spawn({
            let api = Arc::clone(&lease.api);
            async move { api.generate_text(&write()).await }
        });
        let asked = server.called("generate_text", 1).await;
        assert_eq!(asked["operationId"], "op_1");
        assert!(!writing.is_finished());
        let other = lease.api.generate_text(&write()).await;
        assert_eq!(other.as_deref(), Ok(""), "the answer is another call's");
        release.send(()).unwrap();
        assert_eq!(writing.await.unwrap().as_deref(), Ok("late"));
    }

    async fn lease(pool: &ScriptedPool) -> Lease {
        let launch = crate::drivers::zcode::tests::launch();
        let lease = pool.lease(&launch, Path::new("/project")).await;
        lease.unwrap_or_else(|error| panic!("{error}"))
    }

    fn frame(session: &str) -> Inbound {
        Inbound::Frame(Frame {
            session: session.to_owned(),
            from: 0,
            to: 1,
            payload: FramePayload::Deltas { deltas: Vec::new() },
        })
    }

    #[tokio::test]
    async fn each_lease_on_a_server_hears_of_its_own_sessions_and_ends_by_itself() {
        let pool = ScriptedPool::new();
        pool.refuse(StartError::TimedOut);
        let launch = crate::drivers::zcode::tests::launch();
        let refused = pool.lease(&launch, Path::new("/project")).await;
        assert_eq!(refused.err(), Some(StartError::TimedOut));

        let server = pool.server();
        let (mut one, mut other) = (lease(&pool).await, lease(&pool).await);
        assert_eq!((server.leases(), pool.leased().len()), (2, 3));
        one.api.follow("sess_a", None).await.unwrap();
        other.api.resume_session("sess_b", &[]).await.unwrap();
        other.api.follow("sess_b", None).await.unwrap();
        assert!(server.say(frame("sess_a")));
        assert!(server.say(frame("sess_b")));
        assert!(!server.say(frame("sess_c")), "nobody follows it");
        let ready = || {
            Inbound::Lifecycle(Lifecycle {
                session_id: "sess_b".to_owned(),
                state: LifecycleState::Ready,
            })
        };
        assert!(server.say(ready()));
        assert_eq!(one.inbound.try_recv(), Ok(frame("sess_a")));
        assert!(one.inbound.try_recv().is_err());
        assert_eq!(other.inbound.try_recv(), Ok(frame("sess_b")));
        assert_eq!(other.inbound.try_recv(), Ok(ready()));

        assert!(!one.hold.reserve(), "the other one is there");
        one.hold.release().await;
        one.hold.release().await;
        assert_eq!(server.leases(), 1);
        assert!(!server.say(frame("sess_a")));
        let late = one.api.unfollow("sess_a").await;
        assert!(matches!(late, Err(ApiError::NotSent(_))));
        assert!(server.say(frame("sess_b")), "the other one goes on");

        assert!(!one.hold.reserve());
        assert!(other.hold.reserve());
        assert!(server.is_reserved());
        assert!(!Arc::ptr_eq(&server, &pool.server()), "nobody else gets on");
        drop(other.hold);
        assert_eq!(server.leases(), 0);
    }

    #[tokio::test]
    async fn every_lease_hears_that_the_process_is_gone() {
        let pool = ScriptedPool::new();
        let server = pool.server();
        let exit = || Inbound::Exited(Default::default());
        assert!(!server.say(exit()), "nobody listens yet");

        let server = pool.server();
        let (mut one, mut other) = (lease(&pool).await, lease(&pool).await);
        let _held = server.hold("generate_text");
        let writing = tokio::spawn({
            let api = Arc::clone(&one.api);
            async move { api.generate_text(&write()).await }
        });
        server.called("generate_text", 1).await;
        assert!(server.say(exit()));
        for lease in [&mut one, &mut other] {
            assert_eq!(lease.inbound.recv().await, Some(exit()));
            assert_eq!(lease.inbound.recv().await, None);
            let late = lease.api.clear_goal("sess_a").await;
            assert!(matches!(late, Err(ApiError::NotSent(_))));
        }
        let unanswered = writing.await.unwrap();
        assert!(matches!(unanswered, Err(ApiError::Unclear(_))));

        let next = lease(&pool).await;
        next.api.clear_goal("sess_a").await.unwrap();
        assert_eq!(pool.server().names(), ["clear_goal"]);
        assert_eq!(server.names(), ["generate_text"]);
    }

    #[tokio::test]
    async fn a_server_ends_with_its_last_lease() {
        let pool = ScriptedPool::new();
        let server = pool.server();
        let one = lease(&pool).await;
        let other = lease(&pool).await;
        drop(one);
        assert!(Arc::ptr_eq(&server, &pool.server()));
        drop(other);
        assert!(!Arc::ptr_eq(&server, &pool.server()));
    }

    #[tokio::test]
    async fn a_recording_goes_on_as_the_driver_does() {
        let pool = ScriptedPool::new();
        let server = pool.server();
        server.play(&Recording::load("guide/wire.ndjson"));
        let mut lease = lease(&pool).await;
        let api = Arc::clone(&lease.api);

        let created = api.command(None, "mine_1", &create(), None).await.unwrap();
        let session_id = match created.result {
            Some(CommandResult::CreateSession { session_id }) => session_id,
            other => panic!("it is the recorded answer: {other:?}"),
        };
        let mut rows = Rows::of_conversation(&session_id);
        let mut news = Vec::new();
        let mut hear = |rows: &mut Rows| {
            let mut frames = 0;
            while let Ok(inbound) = lease.inbound.try_recv() {
                if let Inbound::Frame(frame) = inbound {
                    frames += 1;
                    match rows.apply(frame) {
                        Applied::News(more) => news.extend(more),
                        missing => panic!("{missing:?}"),
                    }
                }
            }
            frames
        };
        assert_eq!(hear(&mut rows), 0, "it isn't followed yet");
        api.follow(&session_id, None).await.unwrap();
        assert_eq!(hear(&mut rows), 1, "the snapshot");
        for id in ["mine_2", "mine_3", "mine_4"] {
            let sent = api.command(Some(&session_id), id, &text("hi"), None).await;
            sent.unwrap();
            assert!(hear(&mut rows) > 0);
        }

        let taken = news.iter().filter_map(|news| match news {
            News::Taken { command_id, .. } => Some(command_id.as_str()),
            _ => None,
        });
        assert_eq!(taken.collect::<Vec<_>>(), ["mine_2", "mine_3", "mine_4"]);
        assert_eq!(server.to_play(), ["sendText", "sendText"]);
    }

    #[tokio::test]
    #[should_panic(expected = "stop was sent where guide/wire.ndjson has createSession")]
    async fn another_command_than_the_recorded_one_fails_the_test() {
        let server = server();
        server.play(&Recording::load("guide/wire.ndjson"));
        let lease = server.lease();
        let sending = tokio::spawn({
            let api = Arc::clone(&lease.api);
            async move { api.command(Some("sess_a"), "c_1", &stop(), None).await }
        });
        assert!(sending.await.is_err(), "it panics where it is sent");
        // And where the test waits for what never comes.
        server.called("createSession", 1).await;
    }
}
