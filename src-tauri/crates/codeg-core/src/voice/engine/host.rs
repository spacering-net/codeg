//! The task that owns the engine process.
//!
//! Recordings and loads wait in one queue, in the order they were asked for.
//! The process gets every recording at the front of the queue that wants its
//! model, and works them off in that order; the first one that wants another
//! model waits until those before it are through, and then the process is
//! replaced.
//!
//! A process that fails on the graphics card is replaced by one on the CPU,
//! which gets the recordings again from their first sample. Once the CPU has
//! managed what the graphics card did not, the model stays on the CPU: for
//! good after a crash, until codeg restarts after anything that may have been
//! chance.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeg_protocol::speech::{
    BackendChoice, EngineKind, SpeechErrorCode, SpeechEvent, SpeechRequest,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::link::{read_events, wait_ended, write_requests, Ended, News, Out, Running, What};
use super::machine::Machine;
use super::{gone, lock, LoadSpec, Take, UtteranceSpec};
use crate::voice::types::{LoadedModel, Transcript, VoiceError, VoiceErrorCode};

/// Without a word for this long while there is work: stuck. Not a limit on
/// the work itself, and long enough for a first compilation of shaders.
const STUCK: Duration = Duration::from_secs(25);

/// How long a cancelled recognition may take to stop.
const CANCEL_PATIENCE: Duration = Duration::from_secs(1);

/// How long a killed process may take to be gone.
const KILL_PATIENCE: Duration = Duration::from_secs(2);

pub(super) enum Msg {
    Prepare(LoadSpec, oneshot::Sender<Result<LoadedModel, VoiceError>>),
    Start(LoadSpec, UtteranceSpec, Arc<Take>),
    /// Some recording has more audio.
    Pushed,
    Finish(Arc<Take>),
    Cancel(Arc<Take>),
    Release(String, oneshot::Sender<Result<(), VoiceError>>),
}

/// What [`super::EngineHost`] reads and does without asking the task.
#[derive(Default)]
pub(super) struct Shared(Mutex<SharedState>);

#[derive(Default)]
struct SharedState {
    closed: bool,
    running: Option<Arc<dyn Running>>,
    loaded: Option<LoadedModel>,
}

impl Shared {
    pub fn loaded(&self) -> Option<LoadedModel> {
        lock(&self.0).loaded.clone()
    }

    fn closed(&self) -> bool {
        lock(&self.0).closed
    }

    pub fn close(&self) {
        let mut state = lock(&self.0);
        state.closed = true;
        state.loaded = None;
        if let Some(running) = state.running.take() {
            running.kill();
        }
    }

    /// `false`, and the process is ended, when nothing may start any more.
    fn adopt(&self, running: &Arc<dyn Running>) -> bool {
        let mut state = lock(&self.0);
        if state.closed {
            running.kill();
        } else {
            state.running = Some(running.clone());
        }
        !state.closed
    }

    fn set_loaded(&self, model: LoadedModel) {
        let mut state = lock(&self.0);
        if !state.closed {
            state.loaded = Some(model);
        }
    }

    fn clear(&self) {
        let mut state = lock(&self.0);
        state.running = None;
        state.loaded = None;
    }
}

struct Item {
    spec: LoadSpec,
    work: Work,
}

enum Work {
    /// The sender is taken when it is answered.
    Load(Option<oneshot::Sender<Result<LoadedModel, VoiceError>>>),
    Speech(Speech),
}

impl Item {
    fn fail(&mut self, error: VoiceError) {
        match &mut self.work {
            Work::Load(reply) => {
                if let Some(reply) = reply.take() {
                    let _ = reply.send(Err(error));
                }
            }
            Work::Speech(speech) => speech.take.settle(Err(error)),
        }
    }
}

struct Speech {
    take: Arc<Take>,
    spec: UtteranceSpec,
    /// [`super::Utterance::finish`] was called.
    finished: bool,
    /// How often a process on the CPU died on it.
    cpu_deaths: u32,
    told: Told,
}

/// How much of a recording the current process has been told.
#[derive(Default)]
struct Told {
    start: bool,
    samples: usize,
    finish: bool,
}

impl Speech {
    /// Takes it back from the process, to be told again from the start.
    fn take_back(&mut self, out: &mpsc::UnboundedSender<Out>) {
        if self.told.start {
            let id = self.take.id.clone();
            let _ = out.send(Out::Say(SpeechRequest::Cancel { id }));
            self.told = Told::default();
        }
    }

    fn tell(&mut self, out: &mpsc::UnboundedSender<Out>) {
        // Nothing to do when a send fails: the process is gone, which its
        // reader tells, and the next one is told from the start.
        let id = || self.take.id.clone();
        if !self.told.start {
            let _ = out.send(Out::Say(SpeechRequest::Start {
                id: id(),
                language: self.spec.language.clone(),
                hotwords: self.spec.hotwords.clone(),
                live: self.spec.live,
            }));
            self.told.start = true;
        }
        if self.told.finish {
            return;
        }
        let samples = lock(&self.take.audio).len();
        if samples > self.told.samples {
            let range = self.told.samples..samples;
            let _ = out.send(Out::Audio(self.take.clone(), range));
            self.told.samples = samples;
        }
        if self.finished {
            let _ = out.send(Out::Say(SpeechRequest::Finish { id: id() }));
            self.told.finish = true;
        }
    }
}

struct Process {
    /// Tells its words from an earlier one's.
    number: u64,
    spec: LoadSpec,
    backend: BackendChoice,
    /// On the CPU because of a note from an earlier run, made with this
    /// version of the engine.
    noted_version: Option<String>,
    running: Arc<dyn Running>,
    out: mpsc::UnboundedSender<Out>,
    loaded: Option<LoadedModel>,
    /// It owes a sign of life by `last_sign` + [`STUCK`].
    owes: bool,
    last_sign: Instant,
    /// The question whether it is through with a cancelled recording, and
    /// when the answer is due.
    probe: Option<(String, Instant)>,
    idle_since: Option<Instant>,
}

impl Process {
    fn fits(&self, spec: &LoadSpec) -> bool {
        same_engine(&self.spec, spec)
    }

    /// Whether what goes wrong may be the graphics card's fault. Until it has
    /// loaded, that is unknown and assumed.
    fn on_gpu(&self) -> bool {
        let cpu = |model: &LoadedModel| model.backend.eq_ignore_ascii_case("cpu");
        self.backend == BackendChoice::Auto && !self.loaded.as_ref().is_some_and(cpu)
    }
}

/// How a process failed.
#[derive(Debug)]
enum Failure {
    Ended(Ended),
    Stuck,
    Reported(SpeechErrorCode, String),
}

impl Failure {
    /// The graphics card itself failed; not memory that was short, somebody
    /// ending the process, or a first compilation of shaders that was slow.
    fn condemns_the_card(&self) -> bool {
        match self {
            Self::Ended(ended) => !ended.killed,
            Self::Reported(code, _) => *code == SpeechErrorCode::ModelLoad,
            Self::Stuck => false,
        }
    }

    fn error(&self) -> VoiceError {
        match self {
            Self::Ended(ended) => VoiceError::new(
                VoiceErrorCode::EngineFailed,
                format!("the speech engine stopped: {}", ended.how),
            ),
            Self::Stuck => VoiceError::new(
                VoiceErrorCode::TimedOut,
                "the speech engine does not answer",
            ),
            Self::Reported(code, message) => reported(*code, message),
        }
    }
}

fn reported(code: SpeechErrorCode, message: &str) -> VoiceError {
    let code = match code {
        SpeechErrorCode::OutOfMemory => VoiceErrorCode::OutOfMemory,
        SpeechErrorCode::ModelLoad | SpeechErrorCode::Failed => VoiceErrorCode::EngineFailed,
    };
    VoiceError::new(code, format!("the speech engine reports: {message}"))
}

/// A model that failed on the graphics card and has to show that it does
/// better on the CPU: a broken model must not switch the card off.
struct Trial {
    model_id: String,
    /// Loading is not enough, it failed recognizing.
    must_recognize: bool,
    /// See [`Failure::condemns_the_card`].
    lasting: bool,
}

pub(super) struct Host {
    machine: Arc<dyn Machine>,
    shared: Arc<Shared>,
    /// Handed to each process's reader.
    news: mpsc::UnboundedSender<News>,
    news_inbox: mpsc::UnboundedReceiver<News>,
    items: Vec<Item>,
    process: Option<Process>,
    processes: u64,
    trial: Option<Trial>,
    /// Models kept off the graphics card until codeg restarts.
    cpu_only: HashSet<String>,
}

impl Host {
    pub fn new(machine: Arc<dyn Machine>, shared: Arc<Shared>) -> Self {
        let (news, news_inbox) = mpsc::unbounded_channel();
        Self {
            machine,
            shared,
            news,
            news_inbox,
            items: Vec::new(),
            process: None,
            processes: 0,
            trial: None,
            cpu_only: HashSet::new(),
        }
    }

    /// Until the [`super::EngineHost`] and every utterance are gone.
    pub async fn run(mut self, mut inbox: mpsc::UnboundedReceiver<Msg>) {
        loop {
            let deadline = self.next_deadline();
            tokio::select! {
                // What has been said counts before a deadline that passed
                // while this task was busy.
                biased;
                Some(news) = self.news_inbox.recv() => self.hear(news).await,
                msg = inbox.recv() => match msg {
                    Some(msg) => self.take_in(msg).await,
                    None => break,
                },
                _ = sleep_until(deadline) => self.deadline_passed().await,
            }
            self.go_on().await;
        }
        self.stop_process().await;
    }

    async fn take_in(&mut self, msg: Msg) {
        match msg {
            Msg::Prepare(spec, reply) => self.items.push(Item {
                spec,
                work: Work::Load(Some(reply)),
            }),
            Msg::Start(spec, utterance, take) => self.items.push(Item {
                spec,
                work: Work::Speech(Speech {
                    take,
                    spec: utterance,
                    finished: false,
                    cpu_deaths: 0,
                    told: Told::default(),
                }),
            }),
            // `go_on` passes new audio on.
            Msg::Pushed => {}
            Msg::Finish(take) => {
                if let Some(speech) = self.speech(&take.id) {
                    speech.finished = true;
                }
            }
            Msg::Cancel(take) => self.cancel(&take.id),
            Msg::Release(model_id, reply) => {
                let _ = reply.send(self.release(&model_id).await);
            }
        }
    }

    async fn release(&mut self, model_id: &str) -> Result<(), VoiceError> {
        if self.items.iter().any(|item| item.spec.model_id == model_id) {
            return Err(VoiceError::new(
                VoiceErrorCode::ModelInUse,
                "the model is being used",
            ));
        }
        let holds = |process: &Process| process.spec.model_id == model_id;
        if self.process.as_ref().is_some_and(holds) {
            self.stop_process().await;
        }
        Ok(())
    }

    fn speech(&mut self, id: &str) -> Option<&mut Speech> {
        self.items.iter_mut().find_map(|item| match &mut item.work {
            Work::Speech(speech) if speech.take.id == id => Some(speech),
            _ => None,
        })
    }

    fn position(&self, id: &str) -> Option<usize> {
        self.items
            .iter()
            .position(|item| matches!(&item.work, Work::Speech(speech) if speech.take.id == id))
    }

    /// Takes the recording out of the queue.
    fn remove(&mut self, id: &str) -> Option<Speech> {
        let at = self.position(id)?;
        match self.items.remove(at).work {
            Work::Speech(speech) => Some(speech),
            Work::Load(_) => None,
        }
    }

    fn cancel(&mut self, id: &str) {
        let Some(at) = self.position(id) else {
            return;
        };
        let at_work = self.is_at_work(at);
        let Some(mut speech) = self.remove(id) else {
            return;
        };
        let Some(process) = self.process.as_mut() else {
            return;
        };
        if !speech.told.start {
            return;
        }
        speech.take_back(&process.out);
        process.last_sign = Instant::now();
        if at_work {
            self.start_over_from(at, Some(id));
        }
    }

    /// Whether this is what the process works on: the first recording it was
    /// told anything of.
    fn is_at_work(&self, at: usize) -> bool {
        let speech = |item: &Item| matches!(item.work, Work::Speech(_));
        matches!(&self.items[at].work, Work::Speech(s) if s.told.samples > 0)
            && !self.items[..at].iter().any(speech)
    }

    /// Takes the recordings from there on back from the process, to be told
    /// again in the order they have now. `stopped`: the one it was working on.
    fn start_over_from(&mut self, at: usize, stopped: Option<&str>) {
        let Some(process) = self.process.as_mut() else {
            return;
        };
        for item in &mut self.items[at..] {
            if let Work::Speech(speech) = &mut item.work {
                speech.take_back(&process.out);
            }
        }
        // One taken back is never heard of again, so whether the engine has
        // let go of it shows only in the next thing it does. That is an empty
        // recording made up here, ahead of those that wait: they are not to
        // blame if it does not.
        let Some(id) = stopped.filter(|_| process.loaded.is_some() && process.probe.is_none())
        else {
            return;
        };
        let probe = format!("{id}-probe");
        let _ = process.out.send(Out::Say(SpeechRequest::Start {
            id: probe.clone(),
            language: None,
            hotwords: Vec::new(),
            live: false,
        }));
        let _ = process
            .out
            .send(Out::Say(SpeechRequest::Finish { id: probe.clone() }));
        process.probe = Some((probe, Instant::now() + CANCEL_PATIENCE));
    }

    /// Whoever has finished speaking waits for the text. One still speaking
    /// does not, or is a page long gone: it starts over behind them.
    fn let_finished_pass(&mut self) {
        let speaking = |item: &Item| matches!(&item.work, Work::Speech(s) if !s.finished);
        let finished = |item: &Item| matches!(&item.work, Work::Speech(s) if s.finished);
        let Some(at) = self.items.iter().position(speaking) else {
            return;
        };
        if !self.items[at..].iter().any(finished) {
            return;
        }
        let stopped = match &self.items[at].work {
            Work::Speech(speech) if self.is_at_work(at) => Some(speech.take.id.clone()),
            _ => None,
        };
        self.start_over_from(at, stopped.as_deref());
        self.items[at..].sort_by_key(|item| !finished(item));
    }

    /// After every message: have the right process, tell it what is new, and
    /// see what it owes.
    async fn go_on(&mut self) {
        self.let_finished_pass();
        while let Some(first) = self.items.first() {
            let spec = first.spec.clone();
            match self.process.as_ref().map(|process| process.fits(&spec)) {
                Some(true) => break,
                // What it had to do came before this, and is done.
                Some(false) => self.stop_process().await,
                None => {
                    if let Err(error) = self.start_process(&spec).await {
                        self.fail_all(&spec, &error);
                    }
                }
            }
        }

        let Some(process) = self.process.as_mut() else {
            return;
        };
        let mut before_others = true;
        self.items.retain_mut(|item| {
            before_others &= process.fits(&item.spec);
            if !before_others {
                return true;
            }
            process.spec.idle = item.spec.idle;
            match &mut item.work {
                Work::Load(reply) => {
                    let Some(model) = &process.loaded else {
                        return true;
                    };
                    if let Some(reply) = reply.take() {
                        let _ = reply.send(Ok(model.clone()));
                    }
                    false
                }
                Work::Speech(speech) => {
                    speech.tell(&process.out);
                    true
                }
            }
        });

        // A recording that is still being made gives the engine nothing to
        // hurry with, and those behind it wait for it.
        let answer_due = |item: &Item| matches!(&item.work, Work::Speech(s) if s.told.finish);
        let owes = process.loaded.is_none() || self.items.first().is_some_and(answer_due);
        if owes && !process.owes {
            process.last_sign = Instant::now();
        }
        process.owes = owes;
        if process.loaded.is_some() && self.items.is_empty() {
            process.idle_since.get_or_insert_with(Instant::now);
        } else {
            process.idle_since = None;
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let process = self.process.as_ref()?;
        let stuck = process.owes.then(|| process.last_sign + STUCK);
        let probe = process.probe.as_ref().map(|(_, due)| *due);
        let idle = process
            .idle_since
            .zip(process.spec.idle)
            .and_then(|(since, idle)| since.checked_add(idle));
        [stuck, probe, idle].into_iter().flatten().min()
    }

    async fn deadline_passed(&mut self) {
        let Some(process) = self.process.as_ref() else {
            return;
        };
        let now = Instant::now();
        if process.probe.as_ref().is_some_and(|(_, due)| now >= *due) {
            tracing::info!(
                target: "codeg_lib::voice::engine",
                "the speech engine did not stop a cancelled recognition; ending it"
            );
            self.stop_process().await;
        } else if process.owes && now >= process.last_sign + STUCK {
            self.failed(Failure::Stuck).await;
        } else if process.idle_since.is_some() {
            tracing::debug!(
                target: "codeg_lib::voice::engine",
                "ending the idle speech engine"
            );
            self.stop_process().await;
        }
    }

    async fn hear(&mut self, news: News) {
        let Some(process) = self.process.as_mut() else {
            return;
        };
        if process.number != news.process {
            return;
        }
        process.last_sign = Instant::now();
        let event = match news.what {
            What::Event(event) => event,
            What::Ended(ended) => return self.failed(Failure::Ended(ended)).await,
        };
        match event {
            SpeechEvent::Ready {
                engine,
                version,
                backend,
                load_ms,
                ..
            } => self.ready(engine, version, backend, load_ms).await,
            SpeechEvent::Progress { .. } => {}
            SpeechEvent::Partial { id, stable, tail } => {
                if let Some(speech) = self.speech(&id) {
                    speech.take.hear(stable, tail);
                }
            }
            SpeechEvent::Final {
                id,
                text,
                language,
                cut_short,
            } => {
                if self.answers_probe(&id) {
                    return;
                }
                if let Some(speech) = self.remove(&id) {
                    self.worked_on_the_cpu(true).await;
                    let language = language.or(speech.spec.language);
                    speech.take.settle(Ok(Transcript {
                        text,
                        language,
                        cut_short,
                    }));
                }
            }
            SpeechEvent::Error {
                id: Some(id),
                code,
                message,
            } => {
                if self.answers_probe(&id) || self.speech(&id).is_none() {
                    return;
                }
                if self.process.as_ref().is_some_and(Process::on_gpu) {
                    return self.failed(Failure::Reported(code, message)).await;
                }
                // The CPU does no better.
                self.trial = None;
                if let Some(speech) = self.remove(&id) {
                    speech.take.settle(Err(reported(code, &message)));
                }
            }
            SpeechEvent::Error {
                id: None,
                code,
                message,
            } => self.failed(Failure::Reported(code, message)).await,
        }
    }

    fn answers_probe(&mut self, id: &str) -> bool {
        let Some(process) = self.process.as_mut() else {
            return false;
        };
        let answered = process.probe.as_ref().is_some_and(|(probe, _)| probe == id);
        if answered {
            process.probe = None;
        }
        answered
    }

    async fn ready(&mut self, engine: EngineKind, version: String, backend: String, load_ms: u64) {
        let Some(process) = self.process.as_mut() else {
            return;
        };
        if engine == EngineKind::Fake && !self.machine.takes_stand_in() {
            let spec = process.spec.clone();
            self.stop_process().await;
            let error = VoiceError::new(
                VoiceErrorCode::EngineMissing,
                "the installed speech engine is the stand-in for tests",
            );
            return self.fail_all(&spec, &error);
        }
        let model = LoadedModel {
            model_id: process.spec.model_id.clone(),
            backend,
            version,
            load_ms,
        };
        tracing::info!(
            target: "codeg_lib::voice::engine",
            model = %model.model_id,
            backend = %model.backend,
            version = %model.version,
            load_ms,
            "speech model loaded"
        );
        process.loaded = Some(model.clone());
        // Another version of the engine may do better: it gets to try the
        // graphics card, with the next process.
        let noted = process.noted_version.take();
        if noted.is_some_and(|noted| noted != model.version) {
            self.machine.note_cpu_only(&model.model_id, None).await;
        }
        self.shared.set_loaded(model);
        self.worked_on_the_cpu(false).await;
    }

    /// The CPU managed to load a model, or (`recognized`) a recording. Keeps
    /// the model there if the graphics card had failed at that.
    async fn worked_on_the_cpu(&mut self, recognized: bool) {
        let Some(process) = self.process.as_ref() else {
            return;
        };
        let (BackendChoice::Cpu, Some(model)) = (process.backend, &process.loaded) else {
            return;
        };
        let Some(trial) = self
            .trial
            .take_if(|t| t.model_id == model.model_id && (recognized || !t.must_recognize))
        else {
            return;
        };
        if trial.lasting {
            self.machine
                .note_cpu_only(&trial.model_id, Some(&model.version))
                .await;
        }
        self.cpu_only.insert(trial.model_id);
    }

    /// The process crashed, is stuck or gave up.
    async fn failed(&mut self, failure: Failure) {
        let Some(process) = self.process.as_ref() else {
            return;
        };
        let spec = process.spec.clone();
        let on_gpu = process.on_gpu();
        let was_loaded = process.loaded.is_some();
        tracing::warn!(
            target: "codeg_lib::voice::engine",
            model = %spec.model_id,
            on_gpu,
            was_loaded,
            last_words = %process.running.last_words(),
            "the speech engine failed: {failure:?}"
        );
        self.stop_process().await;

        let first = self.items.first_mut();
        let Some(first) = first.filter(|item| same_engine(&item.spec, &spec)) else {
            // Nobody waits for it. Ended while idle, that says nothing about
            // the graphics card either.
            return;
        };
        if on_gpu {
            self.trial = Some(Trial {
                model_id: spec.model_id,
                must_recognize: was_loaded,
                lasting: failure.condemns_the_card(),
            });
            return;
        }
        if !was_loaded {
            self.trial = None;
            return self.fail_all(&spec, &failure.error());
        }
        // The first in the queue is what it was working on. That gets one
        // more try, unless it has already cost somebody the wait for a
        // process that does not answer.
        if let (Failure::Ended(_), Work::Speech(speech)) = (&failure, &mut first.work) {
            speech.cpu_deaths += 1;
            if speech.cpu_deaths < 2 {
                return;
            }
        }
        self.trial = None;
        first.fail(failure.error());
        self.items.remove(0);
    }

    fn fail_all(&mut self, spec: &LoadSpec, error: &VoiceError) {
        self.items.retain_mut(|item| {
            let waits = same_engine(&item.spec, spec);
            if waits {
                item.fail(error.clone());
            }
            !waits
        });
    }

    /// Ends the process, if there is one, and waits until it is gone: its
    /// memory is needed for the next, and its model file may be about to be
    /// deleted. What it was told is to be told again.
    async fn stop_process(&mut self) {
        let Some(process) = self.process.take() else {
            return;
        };
        self.shared.clear();
        process.running.kill();
        wait_ended(&*process.running, KILL_PATIENCE).await;
        for item in &mut self.items {
            if let Work::Speech(speech) = &mut item.work {
                speech.told = Told::default();
            }
        }
    }

    async fn start_process(&mut self, spec: &LoadSpec) -> Result<(), VoiceError> {
        self.trial
            .take_if(|trial| !spec.gpu || trial.model_id != spec.model_id);
        let known = !spec.gpu || self.trial.is_some() || self.cpu_only.contains(&spec.model_id);
        let noted_version = if known {
            None
        } else {
            self.machine.noted_cpu_only(&spec.model_id).await
        };
        let backend = if known || noted_version.is_some() {
            BackendChoice::Cpu
        } else {
            BackendChoice::Auto
        };

        if self.shared.closed() {
            return Err(gone());
        }
        self.check_memory(&spec.model_path)?;
        let link = self.machine.launch(backend).await?;
        if !self.shared.adopt(&link.running) {
            return Err(gone());
        }
        self.processes += 1;
        let (out, requests) = mpsc::unbounded_channel();
        tokio::spawn(read_events(
            self.processes,
            link.reader,
            link.running.clone(),
            self.news.clone(),
        ));
        tokio::spawn(write_requests(link.writer, requests));
        let path = |path: &Path| path.to_string_lossy().into_owned();
        let _ = out.send(Out::Say(SpeechRequest::Load {
            model_path: path(&spec.model_path),
            vad_path: spec.vad_path.as_deref().map(path),
            backend,
            threads: threads(),
        }));
        self.process = Some(Process {
            number: self.processes,
            spec: spec.clone(),
            backend,
            noted_version,
            running: link.running,
            out,
            loaded: None,
            owes: true,
            last_sign: Instant::now(),
            probe: None,
            idle_since: None,
        });
        Ok(())
    }

    /// Refuses a model that would push the machine into swapping, or get
    /// something on it killed.
    fn check_memory(&self, model: &Path) -> Result<(), VoiceError> {
        // An unreadable file is the engine's to report.
        let size = std::fs::metadata(model).map_or(0, |meta| meta.len());
        // Measured: at most 1.65 times the file, on the CPU while working.
        let needed = size / 3 * 5;
        match self.machine.free_memory() {
            Some(free) if free < needed => Err(VoiceError::new(
                VoiceErrorCode::OutOfMemory,
                format!(
                    "the model needs about {} MB of memory, {} MB are free",
                    needed >> 20,
                    free >> 20
                ),
            )),
            _ => Ok(()),
        }
    }
}

/// Whether one process can serve both. How long it may idle is no difference.
fn same_engine(a: &LoadSpec, b: &LoadSpec) -> bool {
    a.model_id == b.model_id
        && a.model_path == b.model_path
        && a.vad_path == b.vad_path
        && a.gpu == b.gpu
}

/// Half the processors: with one thread each, the engine's threads wait for
/// each other, and everything else on the machine for them.
fn threads() -> u32 {
    let processors = std::thread::available_parallelism().map_or(4, |n| n.get());
    (processors / 2).clamp(2, 8) as u32
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}
