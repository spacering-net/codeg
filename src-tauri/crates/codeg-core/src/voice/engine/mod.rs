//! The engine process: `codeg-speech`, one model, started when a recording
//! needs it and let go when idle.
//!
//! - [`host`]: the task that owns the process and the queue in front of it,
//!   and decides what happens when the process crashes or gets stuck;
//! - [`link`]: the frames over the process's pipes;
//! - [`machine`]: what of this computer the task needs: the program, free
//!   memory, and which models have to run on the CPU here.

mod host;
mod link;
mod machine;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use sea_orm::DatabaseConnection;
use tokio::sync::{mpsc, oneshot, watch};

use self::host::{Host, Msg, Shared};
use self::machine::{LocalMachine, Machine, Program};
use super::types::{
    LoadedModel, PartialText, Transcript, VoiceError, VoiceErrorCode, MAX_RECORDING_SAMPLES,
};

/// The model a recording needs and how to run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadSpec {
    pub model_id: String,
    pub model_path: PathBuf,
    pub vad_path: Option<PathBuf>,
    /// Try the graphics card.
    pub gpu: bool,
    /// Let the process go after this long without work; `None` keeps it.
    pub idle: Option<Duration>,
}

#[derive(Debug, Clone, Default)]
pub struct UtteranceSpec {
    pub language: Option<String>,
    pub hotwords: Vec<String>,
    pub live: bool,
}

pub struct EngineHost {
    program: Arc<Program>,
    machine: Arc<dyn Machine>,
    shared: Arc<Shared>,
    /// To the [`Host`] task, which the first use starts: the host is built
    /// before there is a runtime to run it on.
    inbox: OnceLock<mpsc::UnboundedSender<Msg>>,
    next_id: AtomicU64,
}

impl EngineHost {
    /// `conn`: where "this model runs on the CPU here" is remembered.
    pub fn new(conn: DatabaseConnection) -> Self {
        let program = Arc::new(Program::default());
        let machine = Arc::new(LocalMachine::new(program.clone(), conn));
        Self::on(program, machine)
    }

    fn on(program: Arc<Program>, machine: Arc<dyn Machine>) -> Self {
        Self {
            program,
            machine,
            shared: Arc::default(),
            inbox: OnceLock::new(),
            next_id: AtomicU64::new(0),
        }
    }

    /// The desktop's resource directory, where some platforms' bundles carry
    /// the engine. Set once at startup.
    pub fn set_resource_dir(&self, dir: PathBuf) {
        self.program.set_resource_dir(dir);
    }

    /// The engine program, if this installation has one.
    pub fn locate(&self) -> Option<PathBuf> {
        self.program.locate()
    }

    fn inbox(&self) -> &mpsc::UnboundedSender<Msg> {
        self.inbox.get_or_init(|| {
            let (sender, inbox) = mpsc::unbounded_channel();
            let host = Host::new(self.machine.clone(), self.shared.clone());
            tokio::spawn(host.run(inbox));
            sender
        })
    }

    /// Load the model and warm it up, or do nothing when it is loaded.
    pub async fn prepare(&self, spec: &LoadSpec) -> Result<LoadedModel, VoiceError> {
        let (reply, answer) = oneshot::channel();
        let _ = self.inbox().send(Msg::Prepare(spec.clone(), reply));
        answer.await.unwrap_or_else(|_| Err(gone()))
    }

    /// Open an utterance. Returns at once: loading, and other utterances
    /// before this one, go on behind it, and what fails there is told by
    /// [`Utterance::finish`].
    pub fn start(&self, spec: &LoadSpec, utterance: UtteranceSpec) -> Utterance {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let take = Arc::new(Take {
            id: format!("u{id}"),
            audio: Mutex::default(),
            partial: Mutex::default(),
            outcome: watch::Sender::new(None),
        });
        let inbox = self.inbox().clone();
        let _ = inbox.send(Msg::Start(spec.clone(), utterance, take.clone()));
        Utterance { take, inbox }
    }

    pub fn loaded(&self) -> Option<LoadedModel> {
        self.shared.loaded()
    }

    /// End the process if it holds `model_id` and is idle; `ModelInUse` when
    /// it is working.
    pub async fn release(&self, model_id: &str) -> Result<(), VoiceError> {
        // Never used, so nothing runs.
        let Some(inbox) = self.inbox.get() else {
            return Ok(());
        };
        let (reply, answer) = oneshot::channel();
        let _ = inbox.send(Msg::Release(model_id.to_string(), reply));
        // No answer: the host is gone, and the process with it.
        answer.await.unwrap_or(Ok(()))
    }

    /// End the process now, whatever it is doing. Nothing starts after this.
    pub fn shut_down(&self) {
        self.shared.close();
    }
}

/// One recording on its way through the engine. Dropping it cancels it.
///
/// The audio is kept until the end, so that a process that dies on the
/// graphics card is replaced by one on the CPU without anybody speaking
/// again.
pub struct Utterance {
    take: Arc<Take>,
    inbox: mpsc::UnboundedSender<Msg>,
}

impl Utterance {
    /// The next samples. Never waits. What goes beyond
    /// [`MAX_RECORDING_SAMPLES`] is dropped; the caller refuses it first.
    pub fn push(&self, samples: &[i16]) {
        if self.take.settled() {
            return;
        }
        {
            let mut audio = lock(&self.take.audio);
            let room = MAX_RECORDING_SAMPLES.saturating_sub(audio.len());
            audio.extend_from_slice(&samples[..samples.len().min(room)]);
        }
        let _ = self.inbox.send(Msg::Pushed);
    }

    pub fn partial(&self) -> Option<PartialText> {
        lock(&self.take.partial).clone()
    }

    pub async fn finish(&self) -> Result<Transcript, VoiceError> {
        let mut outcome = self.take.outcome.subscribe();
        let _ = self.inbox.send(Msg::Finish(self.take.clone()));
        let settled = async {
            let settled = outcome.wait_for(Option::is_some).await.ok()?;
            (*settled).clone()
        };
        let outcome = tokio::select! {
            biased;
            outcome = settled => outcome,
            _ = self.inbox.closed() => None,
        };
        outcome.unwrap_or_else(|| Err(gone()))
    }

    pub fn cancel(&self) {
        self.take.settle(Err(VoiceError::new(
            VoiceErrorCode::Cancelled,
            "the recording was cancelled",
        )));
        let _ = self.inbox.send(Msg::Cancel(self.take.clone()));
    }
}

impl Drop for Utterance {
    fn drop(&mut self) {
        if !self.take.settled() {
            self.cancel();
        }
    }
}

type Outcome = Result<Transcript, VoiceError>;

/// What an [`Utterance`] and the host task share of a recording.
struct Take {
    /// On the wire.
    id: String,
    audio: Mutex<Vec<i16>>,
    partial: Mutex<Option<PartialText>>,
    /// Set once.
    outcome: watch::Sender<Option<Outcome>>,
}

impl Take {
    fn settled(&self) -> bool {
        self.outcome.borrow().is_some()
    }

    /// The first outcome stands. The audio is not needed any more.
    fn settle(&self, outcome: Outcome) {
        self.outcome.send_if_modified(|slot| {
            if slot.is_some() {
                return false;
            }
            *slot = Some(outcome);
            true
        });
        *lock(&self.audio) = Vec::new();
    }

    fn hear(&self, stable: String, tail: String) {
        let mut partial = lock(&self.partial);
        // A second process starts over from the first sample: what the first
        // one had settled stays until that is passed.
        let settled = partial.as_ref().map_or(0, |p| p.stable.len());
        if stable.len() >= settled {
            *partial = Some(PartialText { stable, tail });
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn gone() -> VoiceError {
    VoiceError::new(
        VoiceErrorCode::EngineFailed,
        "the speech engine has been shut down",
    )
}
