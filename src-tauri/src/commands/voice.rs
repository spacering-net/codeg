//! Commands of voice input (`crate::voice`), and of the rewrite by an agent
//! (`crate::voice_polish`). The web handlers in `web::handlers::voice` call
//! the same core functions. The microphone permission is
//! `commands::voice_mic`, on the desktop only.
//!
//! In a desktop window these always run on this machine, also when the window
//! shows a remote workspace.

use std::path::Path;

use crate::acp::manager::ConnectionManager;
use crate::app_error::AppCommandError;
use crate::db::AppDatabase;
use crate::voice::{
    AppendParams, AppendResult, CloudSettings, FinishParams, StartParams, StartResult, Transcript,
    VoiceModel, VoiceService, VoiceSettings, VoiceStatus, MAX_CHUNK_SAMPLES,
};
use crate::voice_polish::{self, PolishPrepared, PolishRequest, Polished};

/// The most bytes one `voice_append` body may have.
pub const VOICE_APPEND_MAX_BYTES: usize = MAX_CHUNK_SAMPLES * 2;

/// The header that carries a call's arguments when its body is audio:
/// percent-encoded JSON.
pub const BINARY_ARGS_HEADER: &str = "x-codeg-args";

/// The arguments of a call whose body is audio, from [`BINARY_ARGS_HEADER`].
pub fn parse_binary_args<T: serde::de::DeserializeOwned>(
    header: Option<&str>,
) -> Result<T, AppCommandError> {
    let raw = header.ok_or_else(|| AppCommandError::invalid_input("Missing call arguments"))?;
    let json = urlencoding::decode(raw).map_err(|e| {
        AppCommandError::invalid_input("Bad call arguments").with_detail(e.to_string())
    })?;
    serde_json::from_str(&json).map_err(|e| {
        AppCommandError::invalid_input("Bad call arguments").with_detail(e.to_string())
    })
}

pub async fn voice_get_status_core(voice: &VoiceService) -> VoiceStatus {
    voice.status().await
}

pub async fn voice_get_settings_core(voice: &VoiceService) -> VoiceSettings {
    voice.settings().await
}

pub async fn voice_set_settings_core(
    voice: &VoiceService,
    settings: VoiceSettings,
) -> Result<VoiceSettings, AppCommandError> {
    Ok(voice.set_settings(settings).await?)
}

pub fn voice_model_download_core(
    voice: &VoiceService,
    model_id: &str,
) -> Result<VoiceModel, AppCommandError> {
    Ok(voice.download_model(model_id)?)
}

pub fn voice_model_cancel_core(voice: &VoiceService, model_id: &str) {
    voice.cancel_model_download(model_id);
}

pub async fn voice_model_delete_core(
    voice: &VoiceService,
    model_id: &str,
) -> Result<(), AppCommandError> {
    Ok(voice.delete_model(model_id).await?)
}

pub async fn voice_prepare_core(voice: &VoiceService) -> Result<(), AppCommandError> {
    Ok(voice.prepare().await?)
}

pub async fn voice_cloud_test_core(
    voice: &VoiceService,
    settings: CloudSettings,
) -> Result<Transcript, AppCommandError> {
    Ok(voice.cloud_test(settings).await?)
}

pub async fn voice_start_core(
    voice: &VoiceService,
    params: StartParams,
) -> Result<StartResult, AppCommandError> {
    Ok(voice.start(params).await?)
}

/// `audio`: 16 kHz mono signed 16-bit little-endian.
pub async fn voice_append_core(
    voice: &VoiceService,
    params: AppendParams,
    audio: &[u8],
) -> Result<AppendResult, AppCommandError> {
    if audio.len() > VOICE_APPEND_MAX_BYTES || !audio.len().is_multiple_of(2) {
        return Err(AppCommandError::invalid_input("Bad audio piece")
            .with_detail(format!("{} bytes", audio.len())));
    }
    let samples = codeg_protocol::speech::samples_from_bytes(audio);
    Ok(voice.append(params, &samples).await?)
}

pub async fn voice_finish_core(
    voice: &VoiceService,
    params: FinishParams,
) -> Result<Transcript, AppCommandError> {
    Ok(voice.finish(params).await?)
}

pub async fn voice_polish_prepare_core(
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    folder_path: Option<&str>,
) -> Result<PolishPrepared, AppCommandError> {
    Ok(voice_polish::prepare(db, manager, data_dir, folder_path).await?)
}

pub async fn voice_polish_core(request: PolishRequest) -> Result<Polished, AppCommandError> {
    Ok(voice_polish::run(request).await?)
}

/// `id`: a recording's or a polish's.
pub fn voice_cancel_core(voice: &VoiceService, id: &str) {
    voice.cancel(id);
    voice_polish::cancel(id);
}

#[cfg(feature = "tauri-runtime")]
mod desktop {
    use std::borrow::Cow;
    use std::sync::Arc;

    use serde::Deserialize;
    use tauri::ipc::{InvokeBody, Request};
    use tauri::State;

    use super::*;

    type Voice<'a> = State<'a, Arc<VoiceService>>;

    #[tauri::command]
    pub async fn voice_get_status(voice: Voice<'_>) -> Result<VoiceStatus, AppCommandError> {
        Ok(voice_get_status_core(&voice).await)
    }

    #[tauri::command]
    pub async fn voice_get_settings(voice: Voice<'_>) -> Result<VoiceSettings, AppCommandError> {
        Ok(voice_get_settings_core(&voice).await)
    }

    #[tauri::command]
    pub async fn voice_set_settings(
        voice: Voice<'_>,
        settings: VoiceSettings,
    ) -> Result<VoiceSettings, AppCommandError> {
        voice_set_settings_core(&voice, settings).await
    }

    #[tauri::command]
    pub async fn voice_model_download(
        voice: Voice<'_>,
        model_id: String,
    ) -> Result<VoiceModel, AppCommandError> {
        voice_model_download_core(&voice, &model_id)
    }

    #[tauri::command]
    pub async fn voice_model_cancel(
        voice: Voice<'_>,
        model_id: String,
    ) -> Result<(), AppCommandError> {
        voice_model_cancel_core(&voice, &model_id);
        Ok(())
    }

    #[tauri::command]
    pub async fn voice_model_delete(
        voice: Voice<'_>,
        model_id: String,
    ) -> Result<(), AppCommandError> {
        voice_model_delete_core(&voice, &model_id).await
    }

    #[tauri::command]
    pub async fn voice_prepare(voice: Voice<'_>) -> Result<(), AppCommandError> {
        voice_prepare_core(&voice).await
    }

    #[tauri::command]
    pub async fn voice_cloud_test(
        voice: Voice<'_>,
        settings: CloudSettings,
    ) -> Result<Transcript, AppCommandError> {
        voice_cloud_test_core(&voice, settings).await
    }

    #[tauri::command]
    pub async fn voice_start(
        voice: Voice<'_>,
        params: StartParams,
    ) -> Result<StartResult, AppCommandError> {
        voice_start_core(&voice, params).await
    }

    /// The audio is the raw body; the arguments are in [`BINARY_ARGS_HEADER`].
    #[tauri::command]
    pub async fn voice_append(
        voice: Voice<'_>,
        request: Request<'_>,
    ) -> Result<AppendResult, AppCommandError> {
        let params = parse_binary_args(
            request
                .headers()
                .get(BINARY_ARGS_HEADER)
                .and_then(|v| v.to_str().ok()),
        )?;
        voice_append_core(&voice, params, &audio_bytes(request.body())?).await
    }

    fn audio_bytes(body: &InvokeBody) -> Result<Cow<'_, [u8]>, AppCommandError> {
        match body {
            InvokeBody::Raw(audio) => Ok(Cow::Borrowed(audio)),
            // Where the webview cannot post raw bytes, Tauri sends them as an
            // array of numbers.
            InvokeBody::Json(value) => Vec::<u8>::deserialize(value)
                .map(Cow::Owned)
                .map_err(|_| AppCommandError::invalid_input("Bad audio piece")),
        }
    }

    #[tauri::command]
    pub async fn voice_finish(
        voice: Voice<'_>,
        params: FinishParams,
    ) -> Result<Transcript, AppCommandError> {
        voice_finish_core(&voice, params).await
    }

    #[tauri::command]
    pub async fn voice_polish_prepare(
        app: tauri::AppHandle,
        db: State<'_, AppDatabase>,
        manager: State<'_, ConnectionManager>,
        folder_path: Option<String>,
    ) -> Result<PolishPrepared, AppCommandError> {
        use tauri::Manager;
        // The same data directory a session launch resolves (see `acp_connect`).
        let data_dir = crate::paths::resolve_effective_data_dir(
            &app.path().app_data_dir().unwrap_or_default(),
        );
        voice_polish_prepare_core(&db, &manager, &data_dir, folder_path.as_deref()).await
    }

    #[tauri::command]
    pub async fn voice_polish(request: PolishRequest) -> Result<Polished, AppCommandError> {
        voice_polish_core(request).await
    }

    #[tauri::command]
    pub async fn voice_cancel(voice: Voice<'_>, id: String) -> Result<(), AppCommandError> {
        voice_cancel_core(&voice, &id);
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn audio_arrives_raw_or_as_numbers() {
            let raw = InvokeBody::Raw(vec![0, 127, 255]);
            assert_eq!(&*audio_bytes(&raw).unwrap(), [0, 127, 255]);
            let numbers = InvokeBody::Json(serde_json::json!([0, 127, 255]));
            assert_eq!(&*audio_bytes(&numbers).unwrap(), [0, 127, 255]);
            for bad in [serde_json::json!([256]), serde_json::json!({})] {
                assert!(audio_bytes(&InvokeBody::Json(bad)).is_err());
            }
        }
    }
}
#[cfg(feature = "tauri-runtime")]
pub use desktop::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::web::event_bridge::EventEmitter;

    #[test]
    fn arguments_come_percent_encoded() {
        // encodeURIComponent(JSON.stringify({ sessionId: "a+b 中", offset: 16000 }))
        let header = "%7B%22sessionId%22%3A%22a%2Bb%20%E4%B8%AD%22%2C%22offset%22%3A16000%7D";
        let params: AppendParams = parse_binary_args(Some(header)).unwrap();
        assert_eq!(params.session_id, "a+b 中");
        assert_eq!(params.offset, 16000);

        for bad in [
            None,
            Some(""),
            Some("%7B%7D"),
            Some("%FF"),
            Some("nonsense"),
        ] {
            assert!(
                parse_binary_args::<AppendParams>(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }

    #[tokio::test]
    async fn a_piece_is_whole_samples_and_at_most_five_seconds() {
        let db = fresh_in_memory_db().await;
        let voice = VoiceService::new(db.conn.clone(), EventEmitter::Noop);
        let refusal = |bytes: usize| {
            let voice = voice.clone();
            async move {
                let params = AppendParams {
                    session_id: "unknown".into(),
                    offset: 0,
                };
                voice_append_core(&voice, params, &vec![0; bytes])
                    .await
                    .unwrap_err()
                    .i18n_key
            }
        };
        // Refused as a piece, before anybody looks for its recording.
        assert_eq!(refusal(3).await, None);
        assert_eq!(refusal(VOICE_APPEND_MAX_BYTES + 2).await, None);
        let gone = Some("voice.session_gone".to_string());
        assert_eq!(refusal(VOICE_APPEND_MAX_BYTES).await, gone);
        assert_eq!(refusal(0).await, gone);
    }
}
