//! opencode driver: `events`. What reaches the session from its server, in one
//! order.
//!
//! `/api/event` is a live stream only: what happens while nobody reads it is
//! gone, and a reader that falls too far behind is cut off. OpenCode keeps no
//! event, only the messages they made. So the reader:
//!
//! - opens the stream before the first call about a session, and never waits
//!   for anything while it reads;
//! - reads on after a frame it can't read, or whose type is new;
//! - takes 45 s without a frame for a broken stream: OpenCode sends a heartbeat
//!   every 15 s;
//! - after a break subscribes again first, then reads how things
//!   [stand](Standing), with the messages of every session it follows that has
//!   gone on meanwhile ([`last_seq`] is past the last [`Durable::seq`] seen of
//!   it), and passes that on before what the new stream has sent by then.
//!
//! A server that runs and can't be caught up with for [`GIVE_UP`] is killed.
//!
//! The session's actor gets all of it as [`Inbound`], through a channel
//! without a limit.
//!
//! [`last_seq`]: OpenCodeApi::last_seq
//! [`Durable::seq`]: super::types::Durable::seq

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use futures::stream::{BoxStream, StreamExt};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::{timeout, timeout_at, Instant};

use super::client::{ApiError, ApiResult, ErrorTag, OpenCodeApi};
use super::server::ExitReport;
use super::types::{
    Event, EventBody, FormInfo, InboxInfo, JobInfo, LocationRef, MessageOrder, MessageQuery,
    Millis, PermissionRequest, SessionMessage, GLOBAL_SESSION,
};

/// What the actor is told, in order.
#[derive(Debug)]
pub enum Inbound {
    Event(Box<Event>),
    /// The stream broke and is being opened again: until [`Self::CaughtUp`],
    /// events may be missing.
    Lost {
        /// For the log.
        reason: String,
    },
    /// The stream runs again. The missed events don't come any more: this is
    /// what they led to. The first ones after it may be in it already.
    CaughtUp(Box<Standing>),
    /// The process is gone: the last there is.
    Exited(ExitReport),
}

/// How things stand in the server, for what no event says again: read as a
/// session opens and after the stream broke.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Standing {
    /// The sessions it runs now. One that isn't among them is idle, though its
    /// execution's end was never seen.
    pub running: Vec<String>,
    /// What was sent to the session and isn't delivered yet.
    pub inbox: Vec<InboxInfo>,
    /// The requests that wait for an answer. One that Codeg shows and isn't
    /// here was answered elsewhere, or withdrawn.
    pub permissions: Vec<PermissionRequest>,
    pub forms: Vec<PlacedForm>,
    /// The background jobs of the session and its sub-agents that run, or
    /// ended without the agent having read it. `None` when the list couldn't be
    /// read, which says nothing of any job: only one that is missing from a
    /// list that was read is over.
    pub jobs: Option<Vec<JobInfo>>,
    /// After a break, by session: its messages from the one the last event seen
    /// was about, oldest first. They take the place of the events that were
    /// missed. A text that is still being written is in them as far as it got,
    /// and the deltas that follow may repeat some of that; a reasoning is empty
    /// until it ends. The `ended` event has all of either.
    pub messages: Vec<(String, Vec<SessionMessage>)>,
}

/// A form with the folder it waits in, which its answer needs.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedForm {
    pub at: LocationRef,
    pub form: FormInfo,
}

/// How things stand for `session`, without the messages. `places` are the
/// folders its requests may wait in: its own, and those its sub-agents work in.
pub async fn standing(
    api: &dyn OpenCodeApi,
    session: &str,
    places: &[LocationRef],
) -> ApiResult<Standing> {
    let mut standing = Standing {
        running: api.active_sessions().await?,
        inbox: api.inbox(session).await?,
        // Experimental: without it the driver knows of the jobs that events
        // tell of.
        jobs: api.jobs(session).await.ok(),
        ..Standing::default()
    };
    for at in places {
        let permissions = unless_gone(api.permissions(at).await)?;
        standing.permissions.extend(permissions);
        let forms = unless_gone(api.forms(at).await)?;
        standing.forms.extend(forms.into_iter().map(|form| PlacedForm {
            at: at.clone(),
            form,
        }));
    }
    Ok(standing)
}

/// Nothing waits in a folder that isn't there any more (404), such as a
/// sub-agent's worktree.
fn unless_gone<T>(answer: ApiResult<Vec<T>>) -> ApiResult<Vec<T>> {
    match answer {
        Err(ApiError::Refused { status: 404, .. }) => Ok(Vec::new()),
        answer => answer,
    }
}

/// How long a stream may be silent. OpenCode sends a heartbeat every 15 s.
const SILENCE: Duration = Duration::from_secs(45);
/// How long a stream may take to open.
const OPENING: Duration = Duration::from_secs(30);
/// How long the process has, once its stream broke, to turn out to be gone.
const LAST_BREATH: Duration = Duration::from_millis(200);
/// How long what a process said last may take to be read after its end.
const LAST_WORDS: Duration = Duration::from_secs(1);
/// The pauses between the attempts to catch up.
const FIRST_PAUSE: Duration = Duration::from_millis(100);
const MAX_PAUSE: Duration = Duration::from_secs(2);
/// How long a server that runs may take to be caught up with.
const GIVE_UP: Duration = Duration::from_secs(120);
/// A session that did something this long before a break, or later, may have
/// done it unseen: the silence that shows a break comes first.
const UNSEEN: Duration = Duration::from_secs(60);
/// How many messages are read at once: most breaks are short.
const PAGE: u32 = 50;

/// Where the streams come from.
#[async_trait]
pub(super) trait Feed: Send + Sync {
    /// Open one. It ends with an error, or just ends, when it breaks.
    async fn open(&self) -> ApiResult<BoxStream<'static, Result<Vec<u8>, String>>>;
}

/// Puts server-sent events together again, wherever their bytes were split.
#[derive(Debug, Default)]
pub(super) struct Frames {
    /// The line that hasn't ended yet.
    line: Vec<u8>,
    /// The data of the frame that hasn't ended yet.
    data: Vec<u8>,
}

impl Frames {
    /// The frames that end in `bytes`. One that isn't JSON is left out, and so
    /// is a comment, such as a heartbeat.
    pub(super) fn push(&mut self, bytes: &[u8]) -> Vec<Value> {
        let mut frames = Vec::new();
        for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
            self.line.extend_from_slice(piece);
            if !self.line.ends_with(b"\n") {
                break;
            }
            let line = std::mem::take(&mut self.line);
            let line = line.trim_ascii_end();
            if line.is_empty() {
                let data = std::mem::take(&mut self.data);
                if !data.is_empty() {
                    match serde_json::from_slice(&data) {
                        Ok(frame) => frames.push(frame),
                        Err(_) => tracing::warn!(
                            target: "codeg_lib::drivers::opencode::events",
                            "[opencode] a frame of {} bytes can't be read",
                            data.len()
                        ),
                    }
                }
            } else if let Some(data) = line.strip_prefix(b"data:") {
                if !self.data.is_empty() {
                    self.data.push(b'\n');
                }
                self.data.extend_from_slice(data.trim_ascii_start());
            }
        }
        frames
    }
}

/// A stream of events that is open.
pub(super) struct Stream {
    bytes: BoxStream<'static, Result<Vec<u8>, String>>,
    frames: Frames,
    /// Read and not taken yet.
    ready: VecDeque<Event>,
}

impl Stream {
    /// Open one. Whatever happens once this returns is on it: OpenCode says
    /// `server.connected` when it has begun to listen.
    pub(super) async fn open(feed: &dyn Feed) -> Result<Self, String> {
        let opening = async {
            let bytes = feed.open().await.map_err(|error| error.to_string())?;
            let mut stream = Self {
                bytes,
                frames: Frames::default(),
                ready: VecDeque::new(),
            };
            let first = stream.next().await?;
            if first.body != EventBody::ServerConnected {
                stream.ready.push_front(first);
            }
            Ok::<_, String>(stream)
        };
        match timeout(OPENING, opening).await {
            Ok(opened) => opened,
            Err(_) => Err("the event stream did not open in time".to_owned()),
        }
    }

    /// The next event, or why there is none any more. Nothing is lost when this
    /// is dropped before it is done.
    async fn next(&mut self) -> Result<Event, String> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Ok(event);
            }
            let bytes = match timeout(SILENCE, self.bytes.next()).await {
                Ok(Some(bytes)) => bytes?,
                Ok(None) => return Err("the event stream ended".to_owned()),
                Err(_) => return Err("the event stream went silent".to_owned()),
            };
            let frames = self.frames.push(&bytes);
            self.ready.extend(frames.into_iter().filter_map(Event::read));
        }
    }
}

/// What is known of a session: where to take it up again after a break.
#[derive(Debug, Clone, PartialEq)]
struct Known {
    /// The session whose sub-agent it is.
    parent: Option<String>,
    at: Option<LocationRef>,
    /// The place of the last event seen ([`Durable::seq`]).
    ///
    /// [`Durable::seq`]: super::types::Durable::seq
    seq: Option<u64>,
    /// The assistant message of the last step seen.
    message: Option<String>,
    /// When that one began, or else when the session became known: a message
    /// from before was seen, or is history.
    since: Millis,
}

impl Known {
    fn new(since: Millis) -> Self {
        Self {
            parent: None,
            at: None,
            seq: None,
            message: None,
            since,
        }
    }
}

fn now() -> Millis {
    Millis(Utc::now().timestamp_millis())
}

/// The sessions of a server's stream, and those the driver follows.
#[derive(Debug, Default)]
pub(super) struct Following(Mutex<Sessions>);

#[derive(Debug, Default)]
struct Sessions {
    followed: Vec<String>,
    known: BTreeMap<String, Known>,
}

impl Following {
    /// See [`ServerHandle::follow`](super::server::ServerHandle::follow).
    pub(super) fn follow(&self, session: &str, at: &LocationRef) {
        let mut sessions = self.lock();
        if !sessions.followed.iter().any(|followed| followed == session) {
            sessions.followed.push(session.to_owned());
        }
        sessions.know(session, now()).at = Some(at.clone());
    }

    /// See [`ServerHandle::unfollow`](super::server::ServerHandle::unfollow).
    pub(super) fn unfollow(&self, session: &str) {
        self.lock().followed.retain(|followed| followed != session);
    }

    fn lock(&self) -> MutexGuard<'_, Sessions> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn followed(&self) -> Vec<String> {
        self.lock().followed.clone()
    }

    /// `session` and the sub-agents known of it, however deep.
    fn family(&self, session: &str) -> Vec<(String, Known)> {
        let sessions = self.lock();
        let mut family: Vec<(String, Known)> = Vec::new();
        family.extend(sessions.known.get_key_value(session).map(owned));
        let mut looked_at = 0;
        while let Some((parent, _)) = family.get(looked_at).cloned() {
            looked_at += 1;
            let children = sessions
                .known
                .iter()
                .filter(|(_, known)| known.parent.as_deref() == Some(parent.as_str()))
                .map(owned);
            for child in children {
                if !family.iter().any(|(known, _)| *known == child.0) {
                    family.push(child);
                }
            }
        }
        family
    }

    /// Keep what `event` says of its session.
    fn note(&self, event: &Event) {
        let Some(session) = event.session.as_deref() else {
            return;
        };
        if session == GLOBAL_SESSION {
            return;
        }
        let mut sessions = self.lock();
        let known = sessions.know(session, event.created.unwrap_or_else(now));
        if let Some(durable) = &event.durable {
            if durable.aggregate_id == session {
                known.seq = known.seq.max(Some(durable.seq));
            }
        }
        match &event.body {
            EventBody::Created(created) => {
                known.parent = created.parent_id.clone();
                known.at = Some(created.location.clone());
            }
            EventBody::Moved(moved) => known.at = Some(moved.location.clone()),
            EventBody::StepStarted(step) => {
                known.message = Some(step.message_id.clone());
                known.since = step.started;
            }
            _ => {}
        }
    }

    /// Take each session up again from where it was `read` to.
    fn learn(&self, read: Vec<(String, Known)>) {
        self.lock().known.extend(read);
    }
}

impl Sessions {
    fn know(&mut self, session: &str, since: Millis) -> &mut Known {
        self.known
            .entry(session.to_owned())
            .or_insert_with(|| Known::new(since))
    }
}

fn owned((session, known): (&String, &Known)) -> (String, Known) {
    (session.clone(), known.clone())
}

/// Reads a server's events for as long as the server runs.
pub(super) struct Reader {
    pub(super) feed: Arc<dyn Feed>,
    pub(super) api: Arc<dyn OpenCodeApi>,
    pub(super) following: Arc<Following>,
    pub(super) inbound: mpsc::UnboundedSender<Inbound>,
}

impl Reader {
    /// Read `stream`, and the ones after it, until `exited` says how the
    /// process ended. `kill` ends one that can't be caught up with.
    pub(super) async fn run(
        self,
        mut stream: Stream,
        exited: impl Future<Output = ExitReport> + Send,
        kill: impl Fn() + Send,
    ) {
        tokio::pin!(exited);
        let report = loop {
            let reason = tokio::select! {
                reason = self.pass_on(&mut stream) => reason,
                report = &mut exited => {
                    // Its last words may still be on the way.
                    let _ = timeout(LAST_WORDS, self.pass_on(&mut stream)).await;
                    break report;
                }
            };
            // The stream of a server that ends goes first.
            if let Ok(report) = timeout(LAST_BREATH, &mut exited).await {
                break report;
            }
            tracing::warn!(
                target: "codeg_lib::drivers::opencode::events",
                "[opencode] the events broke off: {reason}"
            );
            self.tell(Inbound::Lost { reason });
            tokio::select! {
                caught_up = self.catch_up() => match caught_up {
                    Some(next) => stream = next,
                    None => {
                        kill();
                        break exited.await;
                    }
                },
                report = &mut exited => break report,
            }
        };
        self.tell(Inbound::Exited(report));
    }

    /// Pass on the events of `stream` until it breaks, and say why it did.
    async fn pass_on(&self, stream: &mut Stream) -> String {
        loop {
            match stream.next().await {
                Ok(event) => self.pass(event),
                Err(reason) => return reason,
            }
        }
    }

    fn pass(&self, event: Event) {
        self.following.note(&event);
        self.tell(Inbound::Event(Box::new(event)));
    }

    /// Nobody may listen any more: then the connection is about to go.
    fn tell(&self, inbound: Inbound) {
        let _ = self.inbound.send(inbound);
    }

    /// Open a stream again and pass on what was missed; `None` when that didn't
    /// work out in time.
    async fn catch_up(&self) -> Option<Stream> {
        let unseen = Millis(now().0 - UNSEEN.as_millis() as i64);
        let deadline = Instant::now() + GIVE_UP;
        let mut pause = FIRST_PAUSE;
        loop {
            let reason = match timeout_at(deadline, self.try_catch_up(unseen)).await {
                Ok(Ok(stream)) => return Some(stream),
                Ok(Err(reason)) => reason,
                Err(_) => return None,
            };
            tracing::debug!(
                target: "codeg_lib::drivers::opencode::events",
                "[opencode] not caught up yet: {reason}"
            );
            if Instant::now() + pause >= deadline {
                return None;
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(MAX_PAUSE);
        }
    }

    async fn try_catch_up(&self, unseen: Millis) -> Result<Stream, String> {
        let mut stream = Stream::open(&*self.feed).await?;
        // OpenCode cuts a reader off that doesn't read.
        let mut meanwhile = Vec::new();
        let (standing, known) = {
            let reading = missed(&*self.api, &self.following, unseen);
            tokio::pin!(reading);
            loop {
                tokio::select! {
                    read = &mut reading => break read.map_err(|error| error.to_string())?,
                    event = stream.next() => meanwhile.push(event?),
                }
            }
        };
        // Nothing waits from here on: all of it is told, or none.
        self.following.learn(known);
        self.tell(Inbound::CaughtUp(Box::new(standing)));
        for event in meanwhile {
            self.pass(event);
        }
        Ok(stream)
    }
}

/// How the sessions followed stand after a break, with their messages, and what
/// is known of them then. `unseen` is since when something may have been missed.
async fn missed(
    api: &dyn OpenCodeApi,
    following: &Following,
    unseen: Millis,
) -> ApiResult<(Standing, Vec<(String, Known)>)> {
    let mut all: Option<Standing> = None;
    let mut learnt = Vec::new();
    for session in following.followed() {
        let at = match api.session(&session).await {
            // It was deleted: nothing of it stands.
            Err(error) if error.tag() == Some(ErrorTag::SessionNotFound) => continue,
            info => info?.location,
        };
        let mut family = following.family(&session);
        if let Some((_, known)) = family.first_mut() {
            known.at = Some(at);
        }
        look_at_sub_agents(api, &mut family, unseen).await?;
        let mut places: Vec<LocationRef> = Vec::new();
        for at in family.iter().filter_map(|(_, known)| known.at.as_ref()) {
            if !places.contains(at) {
                places.push(at.clone());
            }
        }
        let mut stands = match standing(api, &session, &places).await {
            Err(error) if error.tag() == Some(ErrorTag::SessionNotFound) => continue,
            stands => stands?,
        };
        for (id, known) in &mut family {
            let messages = match missed_messages(api, id, known).await {
                Err(error) if error.tag() == Some(ErrorTag::SessionNotFound) => continue,
                messages => messages?,
            };
            if !messages.is_empty() {
                stands.messages.push((id.clone(), messages));
            }
        }
        learnt.extend(family);
        all = Some(match all {
            Some(all) => both(all, stands),
            None => stands,
        });
    }
    let all = match all {
        Some(all) => all,
        None => Standing {
            running: api.active_sessions().await?,
            ..Standing::default()
        },
    };
    Ok((all, learnt))
}

/// Where the sub-agents in `family` work now, and with them those that began,
/// or were sent on, unseen.
async fn look_at_sub_agents(
    api: &dyn OpenCodeApi,
    family: &mut Vec<(String, Known)>,
    unseen: Millis,
) -> ApiResult<()> {
    let mut looked_at = 0;
    while let Some((parent, _)) = family.get(looked_at).cloned() {
        looked_at += 1;
        for child in unless_gone(api.child_sessions(&parent).await)? {
            if let Some((_, known)) = family.iter_mut().find(|(id, _)| *id == child.id) {
                known.at = Some(child.location);
                continue;
            }
            if child.time.updated < unseen {
                continue;
            }
            let known = Known {
                parent: Some(parent.clone()),
                at: Some(child.location),
                ..Known::new(unseen)
            };
            family.push((child.id, known));
        }
    }
    Ok(())
}

/// The messages of `session` that events were missed of, oldest first, and
/// `known` as it is with them.
async fn missed_messages(
    api: &dyn OpenCodeApi,
    session: &str,
    known: &mut Known,
) -> ApiResult<Vec<SessionMessage>> {
    // Before the messages, so that they have at least as much. Experimental:
    // without it the messages are read in any case.
    let seq = match api.last_seq(session).await {
        Err(ApiError::Refused { .. } | ApiError::Unreadable(_)) => None,
        seq => seq?,
    };
    if seq.is_some() && seq <= known.seq {
        return Ok(Vec::new());
    }
    let mut messages = Vec::new();
    let mut query = MessageQuery {
        order: MessageOrder::NewestFirst,
        limit: Some(PAGE),
        cursor: None,
    };
    'pages: loop {
        let page = api.messages(session, &query).await?;
        if page.messages.is_empty() {
            break;
        }
        for message in page.messages {
            let is_last_seen = known.message.as_ref() == Some(&message.id);
            if !is_last_seen && message.created().is_some_and(|created| created < known.since) {
                break 'pages;
            }
            messages.push(message);
            if is_last_seen {
                break 'pages;
            }
        }
        if page.next.is_none() {
            break;
        }
        query.cursor = page.next;
    }
    known.seq = seq.or(known.seq);
    let newest = messages.iter().find(|message| message.kind == "assistant");
    if let Some((message, created)) = newest.and_then(|newest| Some((newest, newest.created()?))) {
        known.message = Some(message.id.clone());
        known.since = created;
    }
    messages.reverse();
    Ok(messages)
}

/// Two sessions of one server.
fn both(mut one: Standing, other: Standing) -> Standing {
    one.inbox.extend(other.inbox);
    for request in other.permissions {
        if !one.permissions.contains(&request) {
            one.permissions.push(request);
        }
    }
    for form in other.forms {
        if !one.forms.contains(&form) {
            one.forms.push(form);
        }
    }
    one.jobs = one.jobs.zip(other.jobs).map(|(mut jobs, more)| {
        jobs.extend(more);
        jobs
    });
    one.messages.extend(other.messages);
    // The later look.
    one.running = other.running;
    one
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::sync::oneshot;

    use super::*;
    use crate::drivers::opencode::scripted::ScriptedApi;

    #[tokio::test]
    async fn how_things_stand_is_read_from_every_folder_and_without_the_jobs_if_need_be() {
        let api = ScriptedApi::new();
        api.answer("active_sessions", json!(["ses_a"]));
        let next = json!({
            "id": "msg_0006", "sessionID": "ses_a", "type": "user", "delivery": "steer",
            "payload": { "text": "next" },
        });
        api.answer("inbox", json!([next]));
        api.fail("jobs", ApiError::refused(404, ""));
        let asked = |id: &str| json!([{ "id": id, "sessionID": "ses_a", "action": "bash" }]);
        api.answer("permissions", asked("per_1"));
        api.answer("permissions", asked("per_2"));
        api.answer("forms", json!([]));
        api.answer(
            "forms",
            json!([{ "id": "frm_1", "sessionID": "global", "title": "Ask", "fields": [] }]),
        );

        let places = [LocationRef::new("/project"), LocationRef::new("/other")];
        let standing = standing(&api, "ses_a", &places).await.unwrap();

        assert_eq!(standing.running, ["ses_a"]);
        assert_eq!(standing.inbox[0].item.text(), Some("next"));
        assert_eq!(standing.jobs, None, "nothing is known of the jobs");
        let asked: Vec<&str> = standing.permissions.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(asked, ["per_1", "per_2"]);
        assert_eq!(standing.forms.len(), 1);
        assert_eq!(standing.forms[0].at, places[1]);
    }

    #[tokio::test]
    async fn no_jobs_is_something_else_than_no_list_of_them() {
        let api = ScriptedApi::new();
        assert_eq!(standing(&api, "ses_a", &[]).await.unwrap().jobs, Some(Vec::new()));

        let job = json!({
            "kind": "shell", "id": "sh_1", "sessionID": "ses_a", "status": "running",
            "time": { "started": 0 }, "shellID": "sh_1", "command": "sleep 60",
        });
        api.answer("jobs", json!([job]));
        let jobs = standing(&api, "ses_a", &[]).await.unwrap().jobs.unwrap();
        assert_eq!(jobs[0].id, "sh_1");
    }

    #[test]
    fn frames_are_put_together_wherever_they_were_split() {
        let sent = ": heartbeat\n\n\
            data: {\"type\":\"a\",\"data\":{\"text\":\"größer\"}}\n\n\
            data: not JSON\n\n\
            event: x\r\ndata:{\"type\":\"b\",\r\ndata: \"data\":{}}\r\n\r\n\
            data: {\"type\":\"unfinished\"}\n";
        let whole = [
            json!({ "type": "a", "data": { "text": "größer" } }),
            json!({ "type": "b", "data": {} }),
        ];
        for cut in 0..=sent.len() {
            let (one, other) = sent.as_bytes().split_at(cut);
            let mut frames = Frames::default();
            let mut read = frames.push(one);
            read.extend(frames.push(other));
            assert_eq!(read, whole, "cut at {cut}");
        }
        let mut frames = Frames::default();
        let read: Vec<Value> = sent
            .as_bytes()
            .chunks(1)
            .flat_map(|byte| frames.push(byte))
            .collect();
        assert_eq!(read, whole);
    }

    type Bytes = Result<Vec<u8>, String>;

    /// The streams a server opens, one after another, written by a test.
    #[derive(Default)]
    struct Streams(Mutex<VecDeque<mpsc::UnboundedReceiver<Bytes>>>);

    impl Streams {
        /// The next stream that is opened: what is sent is on it.
        fn next(&self) -> mpsc::UnboundedSender<Bytes> {
            let (write, read) = mpsc::unbounded_channel();
            write
                .send(Ok(frame(json!({ "id": "evt_0", "type": "server.connected", "data": {} }))))
                .unwrap();
            self.0.lock().unwrap().push_back(read);
            write
        }
    }

    #[async_trait]
    impl Feed for Streams {
        async fn open(&self) -> ApiResult<BoxStream<'static, Bytes>> {
            let next = self.0.lock().unwrap().pop_front();
            let read = next.ok_or_else(|| ApiError::NotSent("refused".to_owned()))?;
            let bytes = futures::stream::unfold(read, |mut read| async move {
                let bytes = read.recv().await?;
                Some((bytes, read))
            });
            Ok(bytes.boxed())
        }
    }

    fn frame(event: Value) -> Vec<u8> {
        format!("data: {event}\n\n").into_bytes()
    }

    fn counted(kind: &str, seq: u64, data: Value) -> Vec<u8> {
        let session = data["sessionID"].clone();
        frame(json!({
            "id": format!("evt_{seq}"),
            "created": 1000 + seq,
            "type": kind,
            "durable": { "aggregateID": session, "seq": seq, "version": 1 },
            "data": data,
        }))
    }

    fn step(message: &str, seq: u64) -> Vec<u8> {
        let data = json!({
            "sessionID": "ses_a", "assistantMessageID": message, "agent": "build",
            "model": { "providerID": "p", "id": "m" }, "started": 1000 + seq,
        });
        counted("session.step.started", seq, data)
    }

    fn row(id: &str, kind: &str, created: u64) -> Value {
        json!({ "id": id, "type": kind, "time": { "created": created } })
    }

    /// A reader at work.
    struct Reading {
        streams: Arc<Streams>,
        api: Arc<ScriptedApi>,
        following: Arc<Following>,
        inbound: mpsc::UnboundedReceiver<Inbound>,
        /// Ends the process.
        end: Arc<Mutex<Option<oneshot::Sender<ExitReport>>>>,
    }

    impl Reading {
        /// One that follows `ses_a`, and the first stream it reads.
        async fn start() -> (Self, mpsc::UnboundedSender<Bytes>) {
            let streams = Arc::new(Streams::default());
            let first = streams.next();
            let stream = Stream::open(&*streams).await.unwrap();
            let api = Arc::new(ScriptedApi::new());
            let following = Arc::new(Following::default());
            let (tell, inbound) = mpsc::unbounded_channel();
            let (end, ended) = oneshot::channel();
            let end = Arc::new(Mutex::new(Some(end)));
            let reader = Reader {
                feed: Arc::clone(&streams) as Arc<dyn Feed>,
                api: Arc::clone(&api) as Arc<dyn OpenCodeApi>,
                following: Arc::clone(&following),
                inbound: tell,
            };
            let killed = Arc::clone(&end);
            let kill = move || {
                let end = killed.lock().unwrap().take();
                let _ = end.expect("it still runs").send(ExitReport {
                    status: None,
                    stderr: "killed".to_owned(),
                });
            };
            let exited = async move { ended.await.unwrap_or_default() };
            tokio::spawn(reader.run(stream, exited, kill));
            following.follow("ses_a", &LocationRef::new("/project"));
            let reading = Self {
                streams,
                api,
                following,
                inbound,
                end,
            };
            (reading, first)
        }

        async fn next(&mut self) -> Inbound {
            self.inbound.recv().await.expect("the reader goes on")
        }

        /// The type of the next event.
        async fn event(&mut self) -> String {
            match self.next().await {
                Inbound::Event(event) => event.body.kind().to_owned(),
                other => panic!("no event: {other:?}"),
            }
        }

        async fn caught_up(&mut self) -> Standing {
            assert!(matches!(self.next().await, Inbound::Lost { .. }));
            match self.next().await {
                Inbound::CaughtUp(standing) => *standing,
                other => panic!("not caught up: {other:?}"),
            }
        }

        fn exit(&self) {
            let end = self.end.lock().unwrap().take();
            let _ = end.expect("it runs").send(ExitReport::default());
        }
    }

    #[tokio::test]
    async fn a_break_in_the_middle_of_an_event_is_made_up_for_by_the_messages() {
        let (mut reading, first) = Reading::start().await;
        first.send(Ok(step("msg_2", 3))).unwrap();
        let text = json!({
            "sessionID": "ses_a", "assistantMessageID": "msg_2", "ordinal": 0, "text": "Hi",
        });
        let mut half = counted("session.text.ended", 4, text);
        half.truncate(half.len() / 2);
        first.send(Ok(half)).unwrap();
        assert_eq!(reading.event().await, "session.step.started");

        reading.api.answer("active_sessions", json!(["ses_a"]));
        reading.api.answer("last_seq", json!(9));
        let release = reading.api.hold("messages");
        reading.api.answer(
            "messages",
            json!({ "data": [row("msg_3", "user", 1008), row("msg_2", "assistant", 1003)],
                    "cursor": { "next": "c" } }),
        );
        let second = reading.streams.next();
        second.send(Ok(step("msg_4", 10))).unwrap();
        first.send(Err("reset".to_owned())).unwrap();

        // What the new stream says waits for what was missed.
        reading.api.called("messages", 1).await;
        assert!(matches!(reading.next().await, Inbound::Lost { reason } if reason == "reset"));
        assert!(reading.inbound.try_recv().is_err());
        release.send(()).unwrap();
        let Inbound::CaughtUp(standing) = reading.next().await else {
            panic!("not caught up");
        };
        assert_eq!(standing.running, ["ses_a"]);
        assert_eq!(standing.messages.len(), 1);
        let (session, messages) = &standing.messages[0];
        assert_eq!(session, "ses_a");
        let ids: Vec<&str> = messages.iter().map(|message| message.id.as_str()).collect();
        assert_eq!(ids, ["msg_2", "msg_3"], "from the one that was at work, oldest first");
        assert_eq!(reading.event().await, "session.step.started");

        // Nothing went on when it breaks again: nothing is read twice.
        let _third = reading.streams.next();
        reading.api.answer("last_seq", json!(10));
        drop(second);
        assert!(reading.caught_up().await.messages.is_empty());
        assert_eq!(reading.api.calls_of("messages").len(), 1);

        reading.exit();
        assert!(matches!(reading.next().await, Inbound::Exited(_)));
        assert!(reading.inbound.recv().await.is_none(), "the exit is the last there is");
    }

    #[tokio::test]
    async fn a_session_that_was_only_resumed_gets_no_history_after_a_break() {
        let (mut reading, first) = Reading::start().await;
        let _second = reading.streams.next();
        reading.api.answer("last_seq", json!(400));
        reading.api.answer("messages", json!({ "data": [row("msg_1", "assistant", 5)] }));
        drop(first);
        assert!(reading.caught_up().await.messages.is_empty());
    }

    #[tokio::test]
    async fn a_sub_agent_that_began_unseen_is_caught_up_with_in_its_own_folder() {
        let (mut reading, first) = Reading::start().await;
        let _second = reading.streams.next();
        let child = |id: &str, updated: i64| {
            json!({
                "id": id, "parentID": "ses_a", "location": { "directory": "/worktree" },
                "time": { "created": updated, "updated": updated },
            })
        };
        reading.api.answer(
            "child_sessions",
            json!([child("ses_new", now().0), child("ses_old", 1000)]),
        );
        reading.api.answer("messages", json!({ "data": [] }));
        reading.api.answer(
            "messages",
            json!({ "data": [row("msg_9", "assistant", u64::try_from(now().0).unwrap())] }),
        );
        drop(first);

        let standing = reading.caught_up().await;
        let sessions: Vec<&str> = standing.messages.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(sessions, ["ses_new"]);
        let asked: Vec<Value> = reading.api.calls_of("permissions");
        assert_eq!(
            asked,
            [
                json!({ "at": { "directory": "/project" } }),
                json!({ "at": { "directory": "/worktree" } }),
            ]
        );
        let family = reading.following.family("ses_a");
        assert_eq!(family.len(), 2);
        assert_eq!(family[1].1.message.as_deref(), Some("msg_9"));
    }

    #[tokio::test]
    async fn what_moved_unseen_is_asked_about_in_its_new_folder_from_then_on() {
        let (api, following) = (ScriptedApi::new(), Following::default());
        let before = LocationRef::new("/project");
        following.follow("ses_a", &before);
        let child = Known {
            parent: Some("ses_a".to_owned()),
            at: Some(before),
            ..Known::new(now())
        };
        following.learn(vec![("ses_b".to_owned(), child)]);
        let moved = |id: &str, to: &str| json!({ "id": id, "location": { "directory": to } });
        api.answer("session", moved("ses_a", "/moved"));
        api.answer("child_sessions", json!([moved("ses_b", "/worktree")]));
        api.answer(
            "permissions",
            json!([{ "id": "per_1", "sessionID": "ses_a", "action": "bash" }]),
        );

        let (stands, known) = missed(&api, &following, now()).await.unwrap();
        assert_eq!(stands.permissions.len(), 1);
        let asked: Vec<Value> = api.calls_of("permissions");
        assert_eq!(
            asked,
            [
                json!({ "at": { "directory": "/moved" } }),
                json!({ "at": { "directory": "/worktree" } }),
            ]
        );
        following.learn(known);
        let family = following.family("ses_a").into_iter();
        let places: Vec<LocationRef> = family.filter_map(|(_, known)| known.at).collect();
        assert_eq!(places, [LocationRef::new("/moved"), LocationRef::new("/worktree")]);
    }

    #[tokio::test]
    async fn what_is_gone_has_nothing_to_catch_up_with() {
        let api = ScriptedApi::new();
        let gone = r#"{"_tag":"LocationNotFoundError","message":"Location not found"}"#;
        api.fail("permissions", ApiError::refused(404, gone));
        api.fail("forms", ApiError::refused(404, gone));
        let places = [LocationRef::new("/removed")];
        let stands = standing(&api, "ses_a", &places).await.unwrap();
        assert_eq!(stands, Standing { jobs: Some(Vec::new()), ..Standing::default() });

        let following = Following::default();
        following.follow("ses_a", &places[0]);
        let deleted = r#"{"_tag":"SessionNotFoundError","message":"Session not found"}"#;
        api.fail("inbox", ApiError::refused(404, deleted));
        let (stands, _) = missed(&api, &following, now()).await.unwrap();
        assert_eq!(stands, Standing::default());

        following.unfollow("ses_a");
        assert!(following.followed().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_goes_silent_is_broken_and_heartbeats_keep_it() {
        let (mut reading, first) = Reading::start().await;
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_secs(15)).await;
            first.send(Ok(b": heartbeat\n\n".to_vec())).unwrap();
        }
        assert!(reading.inbound.try_recv().is_err());

        let _second = reading.streams.next();
        let begun = Instant::now();
        reading.caught_up().await;
        let waited = begun.elapsed();
        assert!(waited >= SILENCE && waited < SILENCE + Duration::from_secs(1), "{waited:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_cannot_be_caught_up_with_is_killed() {
        let (mut reading, first) = Reading::start().await;
        drop(first);
        assert!(matches!(reading.next().await, Inbound::Lost { .. }));
        let Inbound::Exited(report) = reading.next().await else {
            panic!("it still runs");
        };
        assert_eq!(report.stderr, "killed");
    }

    #[tokio::test]
    async fn a_process_that_ends_takes_its_stream_with_it_and_says_so_once() {
        let (mut reading, first) = Reading::start().await;
        first.send(Ok(step("msg_2", 3))).unwrap();
        reading.exit();
        drop(first);
        assert_eq!(reading.event().await, "session.step.started");
        assert!(matches!(reading.next().await, Inbound::Exited(_)));
        assert!(reading.inbound.recv().await.is_none());
    }
}
