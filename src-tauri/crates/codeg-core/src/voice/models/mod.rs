//! The models of the engine on this machine: which there are, and getting
//! them here.

mod catalog;
mod disk;
mod fetch;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use self::catalog::{Artifact, Model};
use self::disk::Place;
use self::fetch::{unless_cancelled, Fetcher, Limits, Step};
use super::types::{ModelState, VoiceError, VoiceErrorCode, VoiceModel, VOICE_MODEL_EVENT};
use crate::web::event_bridge::{emit_event, EventEmitter};

/// Where the models come from, in the order they are tried.
const SOURCES: [&str; 2] = ["https://huggingface.co", "https://hf-mirror.com"];

/// Replaces [`SOURCES`] with one server laid out like Hugging Face, e.g. a
/// mirror inside a company.
const SOURCE_ENV: &str = "CODEG_SPEECH_MODELS_URL";

/// How often a running download reports its bytes.
const REPORT_EVERY: Duration = Duration::from_millis(250);

/// The files of a downloaded model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFiles {
    pub model: PathBuf,
    /// The voice activity model, downloaded with the first one.
    pub vad: Option<PathBuf>,
}

pub struct ModelStore {
    shared: Arc<Shared>,
}

struct Config {
    dir: PathBuf,
    models: Vec<Model>,
    vad: Artifact,
    sources: Vec<String>,
    limits: Limits,
    free_space: fn(&Path) -> Option<u64>,
}

struct Shared {
    emitter: EventEmitter,
    slots: Vec<Arc<Slot>>,
    vad: Place,
    /// Held while the voice activity model is worked on, for whichever model.
    vad_busy: tokio::sync::Mutex<()>,
    sources: Vec<String>,
    limits: Limits,
    free_space: fn(&Path) -> Option<u64>,
    /// Held from looking at a model to having sent its event, so that the
    /// last event tells the latest state.
    publishing: Mutex<()>,
}

/// A model of the catalog, here.
struct Slot {
    model: Model,
    place: Place,
    /// Held while the files are worked on. A cancelled download may still
    /// have them open when the next one starts.
    busy: tokio::sync::Mutex<()>,
    state: Mutex<SlotState>,
}

#[derive(Default)]
struct SlotState {
    /// The running download.
    job: Option<Arc<Job>>,
    /// Why the last one ended.
    failed: Option<VoiceErrorCode>,
}

struct Job {
    cancel: CancellationToken,
    received: AtomicU64,
    verifying: AtomicBool,
}

impl ModelStore {
    pub fn new(emitter: EventEmitter) -> Self {
        let sources = match std::env::var(SOURCE_ENV) {
            Ok(url) if !url.trim().is_empty() => {
                vec![url.trim().trim_end_matches('/').to_string()]
            }
            _ => SOURCES.map(String::from).to_vec(),
        };
        Self::with_config(
            emitter,
            Config {
                dir: disk::models_dir(),
                models: catalog::MODELS.to_vec(),
                vad: catalog::VAD,
                sources,
                limits: Limits::default(),
                free_space: disk::free_space,
            },
        )
    }

    fn with_config(emitter: EventEmitter, config: Config) -> Self {
        let slots = config
            .models
            .into_iter()
            .map(|model| {
                Arc::new(Slot {
                    place: Place::new(&config.dir, model.artifact),
                    model,
                    busy: tokio::sync::Mutex::default(),
                    state: Mutex::default(),
                })
            })
            .collect();
        Self {
            shared: Arc::new(Shared {
                emitter,
                slots,
                vad: Place::new(&config.dir, config.vad),
                vad_busy: tokio::sync::Mutex::default(),
                sources: config.sources,
                limits: config.limits,
                free_space: config.free_space,
                publishing: Mutex::default(),
            }),
        }
    }

    /// Every model of the catalog with its state here.
    pub fn list(&self) -> Vec<VoiceModel> {
        self.shared.slots.iter().map(|slot| slot.look()).collect()
    }

    pub fn get(&self, id: &str) -> Option<VoiceModel> {
        self.slot(id).map(|slot| slot.look())
    }

    /// The model's files when it is downloaded and verified.
    pub fn files(&self, id: &str) -> Option<ModelFiles> {
        let slot = self.slot(id)?;
        slot.place.is_verified().then(|| ModelFiles {
            model: slot.place.file.clone(),
            vad: self
                .shared
                .vad
                .is_verified()
                .then(|| self.shared.vad.file.clone()),
        })
    }

    /// Start downloading in the background, or join the download that is
    /// running. Progress goes out as `VOICE_MODEL_EVENT`.
    pub fn download(&self, id: &str) -> Result<VoiceModel, VoiceError> {
        let slot = self.slot(id).ok_or_else(|| unknown(id))?;
        let job = {
            let mut state = lock(&slot.state);
            let nothing_to_do =
                state.job.is_some() || (slot.place.is_verified() && self.shared.vad.is_verified());
            (!nothing_to_do).then(|| {
                let job = Arc::new(Job {
                    cancel: CancellationToken::new(),
                    received: AtomicU64::new(slot.place.received()),
                    verifying: AtomicBool::new(false),
                });
                state.job = Some(job.clone());
                state.failed = None;
                job
            })
        };
        if let Some(job) = job {
            self.shared.publish(slot);
            let (shared, slot) = (self.shared.clone(), slot.clone());
            tokio::spawn(async move { shared.run(&slot, &job).await });
        }
        Ok(slot.look())
    }

    /// Stop a download; what came stays for the next one.
    pub fn cancel(&self, id: &str) {
        let Some(slot) = self.slot(id) else { return };
        // Taken out here rather than by the download when it notices: a new
        // one started right away must not join the one that is ending.
        let job = lock(&slot.state).job.take();
        if let Some(job) = job {
            job.cancel.cancel();
            self.shared.publish(slot);
        }
    }

    /// Delete the model's files, partial ones included. The caller has let
    /// the engine go of them.
    pub async fn delete(&self, id: &str) -> Result<(), VoiceError> {
        let slot = self.slot(id).ok_or_else(|| unknown(id))?;
        self.cancel(id);
        let removed = {
            let _busy = slot.busy.lock().await;
            slot.place.remove()
        };
        if removed.is_ok() {
            lock(&slot.state).failed = None;
            self.shared.remove_unused_vad();
        }
        self.shared.publish(slot);
        removed.map_err(disk::remove_error)
    }

    fn slot(&self, id: &str) -> Option<&Arc<Slot>> {
        self.shared.slots.iter().find(|slot| slot.model.id == id)
    }
}

impl Slot {
    fn look(&self) -> VoiceModel {
        let (job, failed) = {
            let state = lock(&self.state);
            (state.job.clone(), state.failed)
        };
        let size = self.place.artifact.size;
        let (state, received) = match job {
            Some(job) if job.verifying.load(Ordering::Relaxed) => (ModelState::Verifying, size),
            Some(job) => (
                ModelState::Downloading,
                job.received.load(Ordering::Relaxed),
            ),
            None if self.place.is_verified() => (ModelState::Ready, size),
            None if failed.is_some() => (ModelState::Failed, self.place.received()),
            None => (ModelState::Absent, self.place.received()),
        };
        let model = &self.model;
        VoiceModel {
            id: model.id.to_string(),
            name: model.name.to_string(),
            size,
            languages: model.languages.iter().map(|l| l.to_string()).collect(),
            hotwords: model.hotwords,
            license: model.license.to_string(),
            source_url: format!(
                "https://huggingface.co/handy-computer/{}",
                model.artifact.repo
            ),
            state,
            received,
            error: failed.filter(|_| state == ModelState::Failed),
        }
    }
}

impl Shared {
    fn publish(&self, slot: &Slot) {
        let _order = lock(&self.publishing);
        emit_event(&self.emitter, VOICE_MODEL_EVENT, slot.look());
    }

    async fn run(&self, slot: &Slot, job: &Arc<Job>) {
        let outcome = self.fetch(slot, job).await;
        let failed = outcome
            .err()
            .filter(|e| e.code != VoiceErrorCode::Cancelled);
        if let Some(e) = &failed {
            tracing::warn!(
                target: "codeg_lib::voice::models",
                "[voice] model {} was not downloaded: {e}",
                slot.model.id
            );
        }
        {
            let mut state = lock(&slot.state);
            // A cancelled one is out already, and another may have its place.
            if state.job.as_ref().is_some_and(|now| Arc::ptr_eq(now, job)) {
                state.job = None;
                state.failed = failed.map(|e| e.code);
            }
        }
        self.publish(slot);
    }

    async fn fetch(&self, slot: &Slot, job: &Job) -> Result<(), VoiceError> {
        let _busy = unless_cancelled(&job.cancel, slot.busy.lock()).await?;
        let mut fetcher = Fetcher::new(
            &self.sources,
            &self.limits,
            self.free_space,
            job.cancel.clone(),
        )?;
        {
            // Not counted: it is a thousandth of any model.
            let _busy = unless_cancelled(&job.cancel, self.vad_busy.lock()).await?;
            fetcher.obtain(&self.vad, &|_| {}).await?;
        }

        let reported = Mutex::new(Instant::now());
        let report = |step: Step| {
            let changed = match step {
                Step::Received(bytes) => {
                    job.received.store(bytes, Ordering::Relaxed);
                    job.verifying.swap(false, Ordering::Relaxed)
                }
                Step::Verifying => !job.verifying.swap(true, Ordering::Relaxed),
            };
            let mut reported = lock(&reported);
            if changed || reported.elapsed() >= REPORT_EVERY {
                *reported = Instant::now();
                self.publish(slot);
            }
        };
        fetcher.obtain(&slot.place, &report).await
    }

    /// Delete the voice activity model with the last model that needs it.
    fn remove_unused_vad(&self) {
        // Held by a download: it is needed.
        let Ok(_busy) = self.vad_busy.try_lock() else {
            return;
        };
        let needed = self
            .slots
            .iter()
            .any(|slot| lock(&slot.state).job.is_some() || slot.place.is_verified());
        if needed {
            return;
        }
        if let Err(e) = self.vad.remove() {
            tracing::warn!(
                target: "codeg_lib::voice::models",
                "[voice] cannot delete the voice activity model: {e}"
            );
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unknown(id: &str) -> VoiceError {
    VoiceError::new(VoiceErrorCode::Internal, format!("no model called {id}"))
}
