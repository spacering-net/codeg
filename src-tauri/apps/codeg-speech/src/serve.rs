//! The protocol: one thread reads requests, another works through the
//! utterances one by one. Nothing here knows the engine library.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use codeg_protocol::speech::{
    read_frame, write_frame, BackendChoice, EngineKind, SpeechErrorCode, SpeechEvent,
    SpeechRequest, SAMPLE_RATE,
};

use crate::cut::{quietest, Pending, Piece};
use crate::pace::{Previews, Speed};
use crate::text;

/// What [`SpeechRequest::Load`] asks for.
#[derive(Debug, Clone)]
pub struct LoadRequest {
    pub model_path: String,
    pub vad_path: Option<String>,
    pub backend: BackendChoice,
    pub threads: u32,
}

pub struct Loaded {
    pub recognizer: Box<dyn Recognizer>,
    pub vad: Option<Box<dyn Vad>>,
    pub version: String,
    pub backend: String,
    pub hotwords: bool,
    /// How long half a second of silence takes.
    pub warm_up: Duration,
}

pub struct Failure {
    pub code: SpeechErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Heard {
    pub text: String,
    pub language: Option<String>,
    /// The model gave up before the end of the audio.
    pub cut_short: bool,
}

pub enum RunError {
    /// [`Stop`] stopped it.
    Stopped,
    /// Too long for the model, or it gave up before the end of the audio;
    /// with what it had by then.
    TooMuch(Heard),
    Failed(Failure),
}

pub trait Recognizer {
    fn run(
        &mut self,
        pcm: &[f32],
        language: Option<&str>,
        hotwords: &[String],
    ) -> Result<Heard, RunError>;
}

/// Finds speech in a stream of audio.
pub trait Vad {
    /// The probabilities of the [`crate::cut::FRAME`]s completed by `pcm`.
    fn feed(&mut self, pcm: &[f32]) -> Result<Vec<f32>, String>;
    fn reset(&mut self);
}

/// Stops the recognizer from another thread (`true`), or lets it run again.
pub type Stop = Arc<dyn Fn(bool) + Send + Sync>;

/// Where events go. Shared with whatever sees the engine make progress.
pub struct Events(Mutex<EventsInner>);

struct EventsInner {
    writer: Box<dyn Write + Send>,
    /// What the engine is busy with: loading, or an utterance.
    busy: Option<Option<String>>,
    last: Instant,
}

/// Often enough to be told from being stuck, and no more.
const PROGRESS_EVERY: Duration = Duration::from_secs(1);

impl Events {
    pub fn new(writer: impl Write + Send + 'static) -> Arc<Self> {
        Arc::new(Self(Mutex::new(EventsInner {
            writer: Box::new(writer),
            busy: None,
            last: Instant::now(),
        })))
    }

    fn send(&self, event: &SpeechEvent) -> io::Result<()> {
        let mut inner = lock(&self.0);
        inner.last = Instant::now();
        write_frame(&mut inner.writer, event, &[])
    }

    fn busy(&self, with: Option<Option<String>>) {
        lock(&self.0).busy = with;
    }

    /// The engine got something done. Call it as often as that happens, and
    /// only then: codeg ends a process that stays silent for long.
    pub fn progress(&self) {
        let mut inner = lock(&self.0);
        let Some(id) = inner.busy.clone() else {
            return;
        };
        if inner.last.elapsed() >= PROGRESS_EVERY {
            inner.last = Instant::now();
            // A closed pipe ends the process through stdin.
            let _ = write_frame(&mut inner.writer, &SpeechEvent::Progress { id }, &[]);
        }
    }
}

struct Job {
    id: String,
    language: Option<String>,
    hotwords: Vec<String>,
    live: bool,
    audio: VecDeque<i16>,
    finished: bool,
    cancelled: bool,
}

#[derive(Default)]
struct State {
    load: Option<LoadRequest>,
    /// The first is the one being worked on.
    jobs: VecDeque<Job>,
    /// The model is at it, and can be stopped.
    running: bool,
    previewing: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    stop: Stop,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Work until `reader` ends (`Ok`), or until nothing more can come of it.
/// The threads may still be busy then: the caller ends the process.
pub fn serve(
    reader: impl Read + Send + 'static,
    events: Arc<Events>,
    stop: Stop,
    load: impl FnOnce(&LoadRequest) -> Result<Loaded, Failure> + Send + 'static,
) -> io::Result<()> {
    let shared = Arc::new(Shared {
        state: Mutex::default(),
        changed: Condvar::new(),
        stop,
    });
    let (ended, end) = mpsc::channel();
    thread::spawn({
        let (shared, ended) = (shared.clone(), ended.clone());
        move || ended.send(shared.read(reader))
    });
    thread::spawn(move || ended.send(shared.work(&events, load)));
    end.recv()
        .unwrap_or_else(|_| Err(io::Error::other("a thread of the engine died")))
}

/// What there is to do for the utterance being worked on.
enum Turn {
    Audio {
        pcm: Vec<f32>,
        /// More is there already.
        more: bool,
        /// And none will come.
        last: bool,
    },
    Cancelled,
}

/// Audio handed over at once, so that a long recording makes progress.
const TURN: usize = 30 * SAMPLE_RATE;

impl Shared {
    fn read(&self, mut reader: impl Read) -> io::Result<()> {
        while let Some((request, audio)) = read_frame::<SpeechRequest>(&mut reader)? {
            let mut state = lock(&self.state);
            self.take(&mut state, request, audio);
            drop(state);
            self.changed.notify_all();
        }
        Ok(())
    }

    fn take(&self, state: &mut State, request: SpeechRequest, audio: Vec<i16>) {
        fn job<'a>(state: &'a mut State, id: &str) -> Option<&'a mut Job> {
            let mut jobs = state.jobs.iter_mut();
            jobs.find(|job| job.id == id && !job.cancelled)
        }
        match request {
            SpeechRequest::Load {
                model_path,
                vad_path,
                backend,
                threads,
            } => {
                state.load = Some(LoadRequest {
                    model_path,
                    vad_path,
                    backend,
                    threads,
                })
            }
            SpeechRequest::Start {
                id,
                language,
                hotwords,
                live,
            } => state.jobs.push_back(Job {
                id,
                language,
                hotwords,
                live,
                audio: VecDeque::new(),
                finished: false,
                cancelled: false,
            }),
            SpeechRequest::Audio { id } => {
                if let Some(job) = job(state, &id) {
                    job.audio.extend(audio);
                }
            }
            SpeechRequest::Finish { id } => {
                if let Some(job) = job(state, &id) {
                    job.finished = true;
                    // The preview under way is of no use any more.
                    if state.previewing && state.jobs[0].finished {
                        (self.stop)(true);
                    }
                }
            }
            SpeechRequest::Cancel { id } => {
                let mut jobs = state.jobs.iter();
                match jobs.position(|job| job.id == id && !job.cancelled) {
                    Some(0) => {
                        state.jobs[0].cancelled = true;
                        // Before its first run the model may still be
                        // loading, for others too: that is not to stop.
                        if state.running {
                            (self.stop)(true);
                        }
                    }
                    Some(i) => drop(state.jobs.remove(i)),
                    None => {}
                }
            }
        }
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        let state = self.changed.wait(state);
        state.unwrap_or_else(PoisonError::into_inner)
    }

    /// The next audio, or none of it when `due` comes first.
    fn turn(&self, due: Option<Instant>) -> Turn {
        let mut state = lock(&self.state);
        loop {
            let job = &mut state.jobs[0];
            if job.cancelled {
                return Turn::Cancelled;
            }
            let left = due.map(|due| due.saturating_duration_since(Instant::now()));
            if !job.audio.is_empty() || job.finished || left.is_some_and(|left| left.is_zero()) {
                let take = job.audio.len().min(TURN);
                let pcm = job.audio.drain(..take);
                return Turn::Audio {
                    pcm: pcm.map(|sample| f32::from(sample) / 32768.0).collect(),
                    more: !job.audio.is_empty(),
                    last: job.finished && job.audio.is_empty(),
                };
            }
            state = match left {
                None => self.wait(state),
                Some(left) => {
                    let waited = self.changed.wait_timeout(state, left);
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
    }

    /// Whether a run may begin; it can be stopped from here on.
    fn begin(&self, preview: bool) -> bool {
        let mut state = lock(&self.state);
        if state.jobs[0].cancelled || (preview && state.jobs[0].finished) {
            return false;
        }
        state.previewing = preview;
        state.running = true;
        (self.stop)(false);
        true
    }

    /// Whether anybody still wants what came of it. Some models cannot be
    /// stopped, and finish all the same.
    fn end(&self) -> bool {
        let mut state = lock(&self.state);
        state.previewing = false;
        state.running = false;
        !state.jobs[0].cancelled
    }

    fn work(
        &self,
        events: &Events,
        load: impl FnOnce(&LoadRequest) -> Result<Loaded, Failure>,
    ) -> io::Result<()> {
        let mut state = lock(&self.state);
        let request = loop {
            match state.load.take() {
                Some(request) => break request,
                None => state = self.wait(state),
            }
        };
        drop(state);

        let started = Instant::now();
        events.busy(Some(None));
        events.send(&SpeechEvent::Progress { id: None })?;
        let loaded = match load(&request) {
            Ok(loaded) => loaded,
            Err(Failure { code, message }) => {
                events.send(&SpeechEvent::Error {
                    id: None,
                    code,
                    message: message.clone(),
                })?;
                return Err(io::Error::other(message));
            }
        };
        events.busy(None);
        events.send(&SpeechEvent::Ready {
            engine: EngineKind::Real,
            version: loaded.version,
            backend: loaded.backend,
            load_ms: started.elapsed().as_millis() as u64,
            hotwords: loaded.hotwords,
        })?;

        let mut worker = Worker {
            shared: self,
            events,
            recognizer: loaded.recognizer,
            vad: loaded.vad,
            speed: Speed::guess(loaded.warm_up),
        };
        loop {
            let mut state = lock(&self.state);
            while state.jobs.is_empty() {
                state = self.wait(state);
            }
            let job = &state.jobs[0];
            let spec = Spec {
                id: job.id.clone(),
                language: job.language.clone(),
                hotwords: job.hotwords.clone(),
                live: job.live,
            };
            drop(state);

            events.busy(Some(Some(spec.id.clone())));
            let outcome = worker.utterance(&spec);
            events.busy(None);
            lock(&self.state).jobs.pop_front();
            let event = match outcome {
                Ok(heard) => SpeechEvent::Final {
                    id: spec.id,
                    text: heard.text,
                    language: heard.language,
                    cut_short: heard.cut_short,
                },
                Err(Halt::Stopped) => continue,
                Err(Halt::Broken(e)) => return Err(e),
                Err(Halt::Failed(Failure { code, message })) => SpeechEvent::Error {
                    id: Some(spec.id),
                    code,
                    message,
                },
            };
            events.send(&event)?;
        }
    }
}

struct Spec {
    id: String,
    language: Option<String>,
    hotwords: Vec<String>,
    live: bool,
}

/// Why there is no text.
enum Halt {
    /// Cancelled, or a preview overtaken by the end.
    Stopped,
    Failed(Failure),
    /// Nobody listens.
    Broken(io::Error),
}

impl From<io::Error> for Halt {
    fn from(e: io::Error) -> Self {
        Self::Broken(e)
    }
}

struct Worker<'a> {
    shared: &'a Shared,
    events: &'a Events,
    recognizer: Box<dyn Recognizer>,
    vad: Option<Box<dyn Vad>>,
    speed: Speed,
}

/// A piece the model gave up on is halved while it is at least this long.
const SPLIT_FROM: usize = 8 * SAMPLE_RATE;

impl Worker<'_> {
    fn utterance(&mut self, spec: &Spec) -> Result<Heard, Halt> {
        let mut pending = Pending::new(self.vad.is_none());
        if let Some(vad) = &mut self.vad {
            vad.reset();
        }
        let mut previews = Previews::new(spec.live);
        let mut done = Heard::default();
        // The last preview, which may turn out to be all there is.
        let mut seen: Option<(Piece, Heard)> = None;
        let mut shown = (String::new(), String::new());
        let mut cut = false;
        loop {
            let due = previews.due().filter(|_| previews.on());
            let (pcm, more, last) = match self.shared.turn(due) {
                Turn::Cancelled => return Err(Halt::Stopped),
                Turn::Audio { pcm, more, last } => (pcm, more, last),
            };
            self.listen(&mut pending, &pcm);

            while let Some(piece) = pending.take_cut(self.speed.limits()) {
                let heard = self.settle(spec, &piece, &mut seen)?;
                add(&mut done, heard);
                previews.hurry();
                cut = true;
            }
            if last {
                if let Some(piece) = pending.peek() {
                    let heard = self.settle(spec, &piece, &mut seen)?;
                    add(&mut done, heard);
                }
                return Ok(done);
            }
            if !spec.live || more {
                continue;
            }

            let mut tail = None;
            if previews.is_due(Instant::now()) {
                let piece = pending.peek().filter(|p| p.pcm.len() >= SAMPLE_RATE);
                match piece.filter(|p| seen.as_ref().is_none_or(|(old, _)| old.ranges != p.ranges))
                {
                    // Until more audio comes.
                    None => previews.hurry(),
                    Some(piece) => {
                        let started = Instant::now();
                        match self.recognize(spec, &piece.pcm, true) {
                            Ok(heard) => {
                                previews.ran(piece.pcm.len(), started, started.elapsed());
                                tail = Some(heard.text.clone());
                                seen = Some((piece, heard));
                            }
                            Err(Halt::Stopped) => continue,
                            // Whether it is broken for good, the end tells.
                            Err(Halt::Failed(_)) => previews.stop(),
                            Err(e) => return Err(e),
                        }
                    }
                }
            }
            if cut || tail.is_some() {
                let now = (done.text.clone(), tail.unwrap_or_default());
                if now != shown {
                    self.events.send(&SpeechEvent::Partial {
                        id: spec.id.clone(),
                        stable: now.0.clone(),
                        tail: now.1.clone(),
                    })?;
                    shown = now;
                }
                cut = false;
            }
        }
    }

    fn listen(&mut self, pending: &mut Pending, pcm: &[f32]) {
        if pcm.is_empty() {
            return;
        }
        self.events.progress();
        let speech = match &mut self.vad {
            None => Vec::new(),
            Some(vad) => vad.feed(pcm).unwrap_or_else(|e| {
                eprintln!("codeg-speech: voice activity: {e}; going on without");
                pending.go_blind();
                self.vad = None;
                Vec::new()
            }),
        };
        pending.push(pcm, &speech);
    }

    /// The text of a piece for good.
    fn settle(
        &mut self,
        spec: &Spec,
        piece: &Piece,
        seen: &mut Option<(Piece, Heard)>,
    ) -> Result<Heard, Halt> {
        match seen.take() {
            Some((old, heard)) if old.ranges == piece.ranges && !heard.cut_short => Ok(heard),
            _ => self.recognize(spec, &piece.pcm, false),
        }
    }

    fn recognize(&mut self, spec: &Spec, pcm: &[f32], preview: bool) -> Result<Heard, Halt> {
        if !self.shared.begin(preview) {
            return Err(Halt::Stopped);
        }
        let started = Instant::now();
        let language = spec.language.as_deref();
        let outcome = self.recognizer.run(pcm, language, &spec.hotwords);
        if !self.shared.end() {
            return Err(Halt::Stopped);
        }
        match outcome {
            Ok(heard) => {
                self.speed.measured(pcm.len(), started.elapsed());
                self.events.progress();
                Ok(heard)
            }
            Err(RunError::Stopped) => Err(Halt::Stopped),
            Err(RunError::Failed(failure)) => Err(Halt::Failed(failure)),
            Err(RunError::TooMuch(_)) if pcm.len() >= SPLIT_FROM && !preview => {
                self.events.progress();
                let half = quietest(pcm, pcm.len() / 3..pcm.len() * 2 / 3);
                let mut heard = self.recognize(spec, &pcm[..half], false)?;
                add(&mut heard, self.recognize(spec, &pcm[half..], false)?);
                Ok(heard)
            }
            Err(RunError::TooMuch(heard)) => Ok(Heard {
                cut_short: true,
                ..heard
            }),
        }
    }
}

fn add(done: &mut Heard, next: Heard) {
    text::append(&mut done.text, &next.text);
    done.language = done.language.take().or(next.language);
    done.cut_short |= next.cut_short;
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::cut::FRAME;

    /// Speech is what is loud.
    struct Loudness {
        rest: Vec<f32>,
        broken: bool,
    }

    impl Vad for Loudness {
        fn feed(&mut self, pcm: &[f32]) -> Result<Vec<f32>, String> {
            if self.broken {
                return Err("broken".into());
            }
            self.rest.extend_from_slice(pcm);
            let whole = self.rest.len() / FRAME * FRAME;
            let frames: Vec<f32> = self.rest.drain(..whole).collect();
            Ok(frames.chunks(FRAME).map(|f| f[0].abs() * 2.0).collect())
        }

        fn reset(&mut self) {
            self.rest.clear();
        }
    }

    type Hear = Box<dyn FnMut(&[f32]) -> Result<Heard, RunError> + Send>;

    struct Stub(Hear);

    impl Recognizer for Stub {
        fn run(&mut self, pcm: &[f32], _: Option<&str>, _: &[String]) -> Result<Heard, RunError> {
            (self.0)(pcm)
        }
    }

    /// Whole seconds of audio, as a word.
    fn seconds(pcm: &[f32]) -> Heard {
        Heard {
            text: format!("{}s", pcm.len() / SAMPLE_RATE),
            ..Heard::default()
        }
    }

    struct Client {
        requests: Option<io::PipeWriter>,
        events: io::PipeReader,
        ended: mpsc::Receiver<io::Result<()>>,
    }

    impl Client {
        fn new(stopped: Arc<AtomicBool>, broken_vad: bool, hear: Hear) -> Self {
            Self::loading(stopped, move |_| {
                Ok(Loaded {
                    recognizer: Box::new(Stub(hear)),
                    vad: Some(Box::new(Loudness {
                        rest: Vec::new(),
                        broken: broken_vad,
                    })),
                    version: "0".into(),
                    backend: "cpu".into(),
                    hotwords: false,
                    warm_up: Duration::ZERO,
                })
            })
        }

        fn loading(
            stopped: Arc<AtomicBool>,
            load: impl FnOnce(&LoadRequest) -> Result<Loaded, Failure> + Send + 'static,
        ) -> Self {
            let (reader, requests) = io::pipe().unwrap();
            let (events, writer) = io::pipe().unwrap();
            let (sender, ended) = mpsc::channel();
            let stop: Stop = Arc::new(move |stop| stopped.store(stop, Ordering::SeqCst));
            thread::spawn(move || sender.send(serve(reader, Events::new(writer), stop, load)));
            let mut client = Self {
                requests: Some(requests),
                events,
                ended,
            };
            client.send(SpeechRequest::Load {
                model_path: "m".into(),
                vad_path: None,
                backend: BackendChoice::Cpu,
                threads: 1,
            });
            client
        }

        fn send(&mut self, request: SpeechRequest) {
            write_frame(self.requests.as_mut().unwrap(), &request, &[]).unwrap();
        }

        fn start(&mut self, id: &str, live: bool) {
            self.send(SpeechRequest::Start {
                id: id.into(),
                language: None,
                hotwords: Vec::new(),
                live,
            });
        }

        /// So many seconds of a level: 0 is silence.
        fn audio(&mut self, id: &str, seconds: usize, level: i16) {
            let request = SpeechRequest::Audio { id: id.into() };
            let pcm = vec![level; seconds * SAMPLE_RATE];
            write_frame(self.requests.as_mut().unwrap(), &request, &pcm).unwrap();
        }

        fn finish(&mut self, id: &str) {
            self.send(SpeechRequest::Finish { id: id.into() });
        }

        /// The next event that is not about being busy.
        fn next(&mut self) -> SpeechEvent {
            loop {
                match read_frame(&mut self.events).unwrap().unwrap().0 {
                    SpeechEvent::Progress { .. } | SpeechEvent::Ready { .. } => {}
                    event => return event,
                }
            }
        }

        fn end(&self) -> io::Result<()> {
            self.ended.recv_timeout(Duration::from_secs(10)).unwrap()
        }
    }

    const LOUD: i16 = 16_000;

    fn flag() -> Arc<AtomicBool> {
        Arc::default()
    }

    fn done(id: &str, text: &str) -> SpeechEvent {
        SpeechEvent::Final {
            id: id.into(),
            text: text.into(),
            language: None,
            cut_short: false,
        }
    }

    #[test]
    fn utterances_sent_while_loading_are_answered_in_order() {
        let (go, wait) = mpsc::channel::<()>();
        let mut client = Client::new(
            flag(),
            false,
            Box::new(move |pcm| {
                let _ = wait.recv();
                Ok(seconds(pcm))
            }),
        );
        for id in ["a", "b", "c", "d"] {
            client.start(id, false);
        }
        client.audio("b", 7, LOUD);
        client.audio("a", 3, LOUD);
        client.audio("c", 2, 0);
        client.audio("unknown", 2, LOUD);
        for id in ["d", "c", "b", "a"] {
            client.finish(id);
        }
        drop(go);
        assert_eq!(client.next(), done("a", "3s"));
        assert_eq!(client.next(), done("b", "7s"));
        // Silence is not even shown to the model.
        assert_eq!(client.next(), done("c", ""));
        assert_eq!(client.next(), done("d", ""));
        drop(client.requests.take());
        assert!(client.end().is_ok());
    }

    #[test]
    fn a_long_one_settles_piece_by_piece() {
        let mut client = Client::new(flag(), false, Box::new(|pcm| Ok(seconds(pcm))));
        client.start("u", true);
        client.audio("u", 20, LOUD);
        client.audio("u", 1, 0);
        client.audio("u", 15, LOUD);
        let settled = loop {
            match client.next() {
                SpeechEvent::Partial { stable, tail, .. } if !stable.is_empty() => {
                    break (stable, tail)
                }
                SpeechEvent::Partial { .. } => {}
                event => panic!("{event:?}"),
            }
        };
        assert_eq!(settled, ("20s".into(), "15s".into()));
        client.finish("u");
        assert_eq!(client.next(), done("u", "20s 15s"));
    }

    /// Hears nothing until told to stop.
    fn stuck(stopped: &Arc<AtomicBool>, started: mpsc::Sender<()>) -> Hear {
        let stopped = stopped.clone();
        let mut first = true;
        Box::new(move |pcm| {
            if !std::mem::take(&mut first) {
                return Ok(seconds(pcm));
            }
            let _ = started.send(());
            while !stopped.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(1));
            }
            Err(RunError::Stopped)
        })
    }

    #[test]
    fn cancelling_stops_the_run_and_the_next_one_begins() {
        let (stopped, (sender, started)) = (flag(), mpsc::channel());
        let mut client = Client::new(stopped.clone(), false, stuck(&stopped, sender));
        for id in ["a", "b", "c"] {
            client.start(id, false);
            client.audio(id, 2, LOUD);
            client.finish(id);
        }
        started.recv().unwrap();
        for id in ["b", "a"] {
            client.send(SpeechRequest::Cancel { id: id.into() });
        }
        assert_eq!(client.next(), done("c", "2s"));
    }

    #[test]
    fn cancelling_does_not_stop_the_loading() {
        let stopped = flag();
        let ((sender, started), (go, wait)) = (mpsc::channel(), mpsc::channel::<()>());
        let mut client = Client::loading(stopped.clone(), move |_| {
            let _ = sender.send(());
            let _ = wait.recv();
            Err(Failure {
                code: SpeechErrorCode::ModelLoad,
                message: "bad".into(),
            })
        });
        started.recv().unwrap();
        client.start("a", false);
        client.send(SpeechRequest::Cancel { id: "a".into() });
        // The reader has seen the cancel once it closed its end.
        drop(client.requests.take());
        assert!(client.end().is_ok());
        assert!(!stopped.load(Ordering::SeqCst));
        drop(go);
    }

    #[test]
    fn it_says_when_a_part_was_given_up() {
        let hear = |pcm: &[f32]| Err(RunError::TooMuch(seconds(pcm)));
        let mut client = Client::new(flag(), false, Box::new(hear));
        client.start("a", false);
        client.audio("a", 2, LOUD);
        client.finish("a");
        let event = client.next();
        assert!(matches!(event, SpeechEvent::Final { cut_short, .. } if cut_short));
    }

    #[test]
    fn nothing_is_said_of_a_cancelled_one_even_if_it_could_not_be_stopped() {
        let ((sender, started), (go, wait)) = (mpsc::channel(), mpsc::channel::<()>());
        let hear = move |pcm: &[f32]| {
            let _ = sender.send(());
            let _ = wait.recv();
            Ok(seconds(pcm))
        };
        let mut client = Client::new(flag(), false, Box::new(hear));
        for (id, length) in [("a", 1), ("b", 2)] {
            client.start(id, true);
            client.audio(id, length, LOUD);
        }
        started.recv().unwrap();
        client.send(SpeechRequest::Cancel { id: "a".into() });
        client.finish("b");
        // The reader has seen the cancel once it closed its end.
        drop(client.requests.take());
        assert!(client.end().is_ok());
        drop(go);
        assert_eq!(client.next(), done("b", "2s"));
    }

    #[test]
    fn the_end_does_not_wait_for_a_preview() {
        let (stopped, (sender, started)) = (flag(), mpsc::channel());
        let mut client = Client::new(stopped.clone(), false, stuck(&stopped, sender));
        client.start("a", true);
        client.audio("a", 2, LOUD);
        started.recv().unwrap();
        client.audio("a", 1, LOUD);
        client.finish("a");
        assert_eq!(client.next(), done("a", "3s"));
    }

    #[test]
    fn a_preview_of_everything_is_the_answer() {
        let mut runs = 0;
        let hear = move |pcm: &[f32]| {
            runs += 1;
            assert_eq!(runs, 1);
            Ok(seconds(pcm))
        };
        let mut client = Client::new(flag(), false, Box::new(hear));
        client.start("a", true);
        client.audio("a", 2, LOUD);
        assert!(matches!(client.next(), SpeechEvent::Partial { tail, .. } if tail == "2s"));
        client.finish("a");
        assert_eq!(client.next(), done("a", "2s"));
    }

    #[test]
    fn what_is_too_much_is_halved() {
        let hear = |pcm: &[f32]| match pcm.len() > 11 * SAMPLE_RATE {
            true => Err(RunError::TooMuch(seconds(pcm))),
            false => Ok(seconds(pcm)),
        };
        let mut client = Client::new(flag(), false, Box::new(hear));
        client.start("a", true);
        client.audio("a", 20, LOUD);
        // A preview shows what there is; the answer does not stop there.
        assert!(matches!(client.next(), SpeechEvent::Partial { tail, .. } if tail == "20s"));
        client.finish("a");
        let SpeechEvent::Final { text, .. } = client.next() else {
            panic!()
        };
        assert!(text.split(' ').count() >= 2, "{text}");
    }

    #[test]
    fn a_failure_is_the_utterances_own() {
        let mut first = true;
        let hear = move |pcm: &[f32]| match std::mem::take(&mut first) {
            true => Err(RunError::Failed(Failure {
                code: SpeechErrorCode::OutOfMemory,
                message: "no memory".into(),
            })),
            false => Ok(seconds(pcm)),
        };
        // Without a working voice activity model, too.
        let mut client = Client::new(flag(), true, Box::new(hear));
        for id in ["a", "b"] {
            client.start(id, false);
            client.audio(id, 2, 1);
            client.finish(id);
        }
        assert_eq!(
            client.next(),
            SpeechEvent::Error {
                id: Some("a".into()),
                code: SpeechErrorCode::OutOfMemory,
                message: "no memory".into(),
            }
        );
        assert_eq!(client.next(), done("b", "2s"));
    }

    #[test]
    fn a_model_that_does_not_load_ends_it() {
        let mut client = Client::loading(flag(), |request| {
            assert_eq!((request.model_path.as_str(), request.threads), ("m", 1));
            assert_eq!(request.vad_path, None);
            assert_eq!(request.backend, BackendChoice::Cpu);
            Err(Failure {
                code: SpeechErrorCode::ModelLoad,
                message: "bad".into(),
            })
        });
        let event = client.next();
        assert!(matches!(event, SpeechEvent::Error { id: None, .. }));
        assert!(client.end().is_err());
    }

    #[test]
    fn it_ends_with_its_stdin_however_busy() {
        let (stopped, (sender, started)) = (flag(), mpsc::channel());
        let mut client = Client::new(stopped.clone(), false, stuck(&stopped, sender));
        client.start("a", false);
        client.audio("a", 2, LOUD);
        client.finish("a");
        started.recv().unwrap();
        drop(client.requests.take());
        assert!(client.end().is_ok());
    }
}
