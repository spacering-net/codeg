//! [`VoiceService`]: the voice feature behind the commands and handlers.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use sea_orm::DatabaseConnection;
use tokio_util::sync::CancellationToken;

use super::cloud::{self, CloudTarget};
use super::engine::{EngineHost, LoadSpec, Utterance, UtteranceSpec};
use super::models::ModelStore;
use super::settings::{language_code, tidy_text};
use super::types::*;
use crate::web::event_bridge::{emit_event, EventEmitter};

mod recordings;

use recordings::{Recognition, Recordings};

/// Words the page may add to the user's for one recording.
const MAX_HINTS: usize = 20;

pub struct VoiceService {
    conn: DatabaseConnection,
    emitter: EventEmitter,
    engine: EngineHost,
    models: ModelStore,
    recordings: Arc<Recordings>,
}

impl VoiceService {
    pub fn new(conn: DatabaseConnection, emitter: EventEmitter) -> Arc<Self> {
        Arc::new(Self {
            engine: EngineHost::new(conn.clone()),
            models: ModelStore::new(emitter.clone()),
            recordings: Arc::default(),
            conn,
            emitter,
        })
    }

    /// See [`EngineHost::set_resource_dir`].
    pub fn set_resource_dir(&self, dir: PathBuf) {
        self.engine.set_resource_dir(dir);
    }

    /// `problem` is the first thing to put right, in this order: no engine
    /// chosen, or voice input off; on this machine, no engine program, no
    /// model chosen, the model not here; in the cloud, what
    /// [`cloud::target`] says.
    #[codeg_macros::boxed_async]
    pub async fn status(&self) -> VoiceStatus {
        let settings = self.settings().await;
        // Also while another engine is chosen: the settings page says where
        // audio would go before anybody switches.
        let target = cloud::target(&self.conn, &settings.cloud).await;
        let problem = match settings.active_engine() {
            None => Some(VoiceErrorCode::NotConfigured),
            Some(VoiceEngineKind::Local) => self.load_spec(&settings.local).err().map(|e| e.code),
            Some(VoiceEngineKind::Cloud) => target.as_ref().err().map(|e| e.code),
        };
        VoiceStatus {
            engine: settings.active_engine(),
            ready: problem.is_none(),
            problem,
            engine_installed: self.engine.locate().is_some(),
            gpu_expected: gpu_expected(),
            loaded: self.engine.loaded(),
            models: self.models.list(),
            cloud: target.ok().map(|t| t.status),
        }
    }

    #[codeg_macros::boxed_async]
    pub async fn settings(&self) -> VoiceSettings {
        super::settings::load(&self.conn).await
    }

    #[codeg_macros::boxed_async]
    pub async fn set_settings(&self, settings: VoiceSettings) -> Result<VoiceSettings, VoiceError> {
        let before = self.settings().await;
        let saved = super::settings::save(&self.conn, settings).await?;
        if (before.active_engine(), &before.local) != (saved.active_engine(), &saved.local) {
            // The process runs what was chosen before. One still at work goes
            // on, and is replaced by the next recording or let go when idle.
            let held = self.engine.loaded().map(|loaded| loaded.model_id);
            if let Some(model_id) = held.or(before.local.model_id) {
                if let Err(e) = self.engine.release(&model_id).await {
                    tracing::debug!(target: "codeg_lib::voice::session", "[voice] the engine keeps running for now: {e}");
                }
            }
        }
        emit_event(&self.emitter, VOICE_SETTINGS_EVENT, ());
        Ok(saved)
    }

    pub fn download_model(&self, id: &str) -> Result<VoiceModel, VoiceError> {
        self.models.download(id)
    }

    pub fn cancel_model_download(&self, id: &str) {
        self.models.cancel(id);
    }

    /// `ModelInUse` while it is recognizing. The settings keep naming the
    /// model, so that the status says it is missing and downloading it again
    /// is all it takes.
    #[codeg_macros::boxed_async]
    pub async fn delete_model(&self, id: &str) -> Result<(), VoiceError> {
        self.engine.release(id).await?;
        self.models.delete(id).await
    }

    /// Get ready for a recording: load the model, or nothing in the cloud.
    /// Returns when it is loaded, or at once with what is not set up.
    #[codeg_macros::boxed_async]
    pub async fn prepare(&self) -> Result<(), VoiceError> {
        let settings = self.settings().await;
        match settings.active_engine() {
            None => Err(no_engine_chosen()),
            Some(VoiceEngineKind::Local) => {
                let spec = self.load_spec(&settings.local)?;
                self.engine.prepare(&spec).await.map(|_| ())
            }
            Some(VoiceEngineKind::Cloud) => Ok(()),
        }
    }

    #[codeg_macros::boxed_async]
    pub async fn start(&self, params: StartParams) -> Result<StartResult, VoiceError> {
        let settings = self.settings().await;
        let engine = settings.active_engine();
        let language = params
            .language
            .as_deref()
            .and_then(language_code)
            .or(settings.language);
        let hotwords = hotwords(&settings.terms, &params.hints);
        let live = engine == Some(VoiceEngineKind::Local);
        let recognition: Arc<dyn Recognition> = match engine {
            None => return Err(no_engine_chosen()),
            Some(VoiceEngineKind::Local) => {
                let spec = self.load_spec(&settings.local)?;
                let model = self.models.get(&spec.model_id);
                let utterance = UtteranceSpec {
                    // One the model does not know is left for it to find out.
                    language: language.filter(|l| model.is_some_and(|m| m.languages.contains(l))),
                    hotwords,
                    live,
                };
                Arc::new(self.engine.start(&spec, utterance))
            }
            Some(VoiceEngineKind::Cloud) => {
                let target = cloud::target(&self.conn, &settings.cloud).await?;
                Arc::new(CloudRecording {
                    target,
                    language,
                    terms: hotwords,
                    samples: Mutex::default(),
                    cancel: CancellationToken::new(),
                })
            }
        };
        let session_id = self.recordings.open(params.client_id, recognition)?;
        Ok(StartResult { session_id, live })
    }

    #[codeg_macros::boxed_async]
    pub async fn append(
        &self,
        params: AppendParams,
        samples: &[i16],
    ) -> Result<AppendResult, VoiceError> {
        self.recordings
            .append(&params.session_id, params.offset, samples)
    }

    /// Goes on when the caller goes away; asked again within a minute, it
    /// gives the same answer.
    #[codeg_macros::boxed_async]
    pub async fn finish(&self, params: FinishParams) -> Result<Transcript, VoiceError> {
        self.recordings
            .finish(&params.session_id, params.total_samples)
            .await
    }

    /// Forget a recording, or stop it being recognized. An unknown id is
    /// nothing to do.
    pub fn cancel(&self, session_id: &str) {
        self.recordings.cancel(session_id);
    }

    #[codeg_macros::boxed_async]
    pub async fn cloud_test(&self, settings: CloudSettings) -> Result<Transcript, VoiceError> {
        let target = cloud::target(&self.conn, &settings).await?;
        cloud::test(&target).await
    }

    /// The process is ending.
    pub fn shut_down(&self) {
        self.recordings.cancel_all();
        self.engine.shut_down();
    }

    /// The chosen model and how to run it, when it can run.
    fn load_spec(&self, local: &LocalSettings) -> Result<LoadSpec, VoiceError> {
        if self.engine.locate().is_none() {
            return Err(VoiceError::new(
                VoiceErrorCode::EngineMissing,
                "This installation has no speech engine",
            ));
        }
        let model_id = local.model_id.clone().ok_or_else(|| {
            VoiceError::new(VoiceErrorCode::NotConfigured, "No speech model is chosen")
        })?;
        let files = self.models.files(&model_id).ok_or_else(|| {
            VoiceError::new(
                VoiceErrorCode::ModelMissing,
                format!("The speech model {model_id} is not downloaded"),
            )
        })?;
        Ok(LoadSpec {
            model_id,
            model_path: files.model,
            vad_path: files.vad,
            gpu: local.gpu,
            idle: (local.idle_minutes > 0)
                .then(|| Duration::from_secs(u64::from(local.idle_minutes) * 60)),
        })
    }
}

fn no_engine_chosen() -> VoiceError {
    VoiceError::new(VoiceErrorCode::NotConfigured, "Voice input is not set up")
}

/// The user's words, then the page's, each once.
fn hotwords(terms: &[VoiceTerm], hints: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    terms
        .iter()
        .map(|term| term.word.as_str())
        .chain(hints.iter().take(MAX_HINTS).map(String::as_str))
        .map(|word| tidy_text(word, MAX_TERM_CHARS))
        .filter(|word| !word.is_empty() && seen.insert(word.to_lowercase()))
        .collect()
}

/// Whether models will probably run on a graphics card here: where the
/// engine is built for one, and a driver seems to be there.
fn gpu_expected() -> bool {
    if cfg!(target_os = "macos") {
        return cfg!(target_arch = "aarch64");
    }
    if cfg!(target_os = "windows") {
        // The Vulkan loader comes with the graphics drivers.
        return cfg!(target_arch = "x86_64")
            && std::env::var_os("SystemRoot").is_some_and(|root| {
                Path::new(&root)
                    .join("System32")
                    .join("vulkan-1.dll")
                    .exists()
            });
    }
    cfg!(target_os = "linux")
        && std::fs::read_dir("/dev/dri").is_ok_and(|nodes| {
            nodes
                .flatten()
                .any(|node| node.file_name().to_string_lossy().starts_with("renderD"))
        })
}

#[async_trait]
impl Recognition for Utterance {
    fn push(&self, samples: &[i16]) {
        Utterance::push(self, samples);
    }

    fn partial(&self) -> Option<PartialText> {
        Utterance::partial(self)
    }

    async fn finish(&self) -> Result<Transcript, VoiceError> {
        Utterance::finish(self).await
    }

    fn cancel(&self) {
        Utterance::cancel(self);
    }
}

/// A recording for the cloud: kept in memory until it is whole.
struct CloudRecording {
    target: CloudTarget,
    language: Option<String>,
    terms: Vec<String>,
    samples: Mutex<Vec<i16>>,
    cancel: CancellationToken,
}

#[async_trait]
impl Recognition for CloudRecording {
    fn push(&self, samples: &[i16]) {
        self.samples
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(samples);
    }

    fn partial(&self) -> Option<PartialText> {
        None
    }

    async fn finish(&self) -> Result<Transcript, VoiceError> {
        let samples =
            std::mem::take(&mut *self.samples.lock().unwrap_or_else(PoisonError::into_inner));
        cloud::transcribe(
            &self.target,
            &samples,
            self.language.as_deref(),
            &self.terms,
            &self.cancel,
        )
        .await
    }

    fn cancel(&self) {
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::web::event_bridge::WebEventBroadcaster;

    fn start_params() -> StartParams {
        StartParams {
            client_id: "page".into(),
            language: None,
            hints: Vec::new(),
        }
    }

    #[tokio::test]
    async fn nothing_starts_before_an_engine_is_chosen() {
        let db = fresh_in_memory_db().await;
        let voice = VoiceService::new(db.conn.clone(), EventEmitter::Noop);
        for (enabled, engine) in [(true, None), (false, Some(VoiceEngineKind::Local))] {
            let settings = VoiceSettings {
                enabled,
                engine,
                ..VoiceSettings::default()
            };
            voice.set_settings(settings).await.unwrap();
            let status = voice.status().await;
            assert_eq!(status.engine, None);
            // Off, it is still known what was chosen.
            assert_eq!(voice.settings().await.engine, engine);
            assert!(!status.ready);
            assert_eq!(status.problem, Some(VoiceErrorCode::NotConfigured));
            assert_eq!(
                voice.start(start_params()).await.unwrap_err().code,
                VoiceErrorCode::NotConfigured
            );
            assert_eq!(
                voice.prepare().await.unwrap_err().code,
                VoiceErrorCode::NotConfigured
            );
        }
    }

    #[tokio::test]
    async fn the_cloud_needs_a_provider_and_no_warming_up() {
        let db = fresh_in_memory_db().await;
        let voice = VoiceService::new(db.conn.clone(), EventEmitter::Noop);
        let settings = VoiceSettings {
            engine: Some(VoiceEngineKind::Cloud),
            ..VoiceSettings::default()
        };
        voice.set_settings(settings).await.unwrap();
        voice.prepare().await.unwrap();
        let status = voice.status().await;
        assert!(!status.ready && status.cloud.is_none());
        assert_eq!(status.problem, Some(VoiceErrorCode::NotConfigured));
        assert_eq!(
            voice.start(start_params()).await.unwrap_err().code,
            VoiceErrorCode::NotConfigured
        );
    }

    #[tokio::test]
    async fn saving_the_settings_is_announced() {
        let db = fresh_in_memory_db().await;
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let voice = VoiceService::new(db.conn.clone(), EventEmitter::test_web_only(broadcaster));
        let mut settings = VoiceSettings::default();
        settings.local.gpu = false;
        let saved = voice.set_settings(settings).await.unwrap();
        assert_eq!(voice.settings().await, saved);
        let event = events.try_recv().unwrap();
        assert_eq!(event.channel, VOICE_SETTINGS_EVENT);
        assert!(event.payload.is_null());
    }

    #[test]
    fn hotwords_are_the_users_then_the_pages() {
        let terms = [VoiceTerm {
            word: "worktree".into(),
            heard: vec!["word tree".into()],
        }];
        let hints = [" my  project ", "WorkTree", ""].map(String::from);
        assert_eq!(hotwords(&terms, &hints), ["worktree", "my project"]);
        let many: Vec<String> = (0..MAX_HINTS + 1).map(|i| format!("hint {i}")).collect();
        assert_eq!(hotwords(&[], &many).len(), MAX_HINTS);
    }
}
