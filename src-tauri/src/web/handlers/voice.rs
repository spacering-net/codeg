//! HTTP handlers of voice input — the web-mode mirror of the Tauri commands
//! in `commands::voice`, over the same core functions.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::Extension;
use axum::http::HeaderMap;
use axum::Json;
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::voice::*;
use crate::voice::{
    AppendResult, CloudSettings, FinishParams, StartParams, StartResult, Transcript, VoiceModel,
    VoiceSettings, VoiceStatus,
};
use crate::voice_polish::{PolishPrepared, PolishRequest, Polished};

/// Body limit of `voice_append`.
pub const VOICE_APPEND_BODY_LIMIT: usize = VOICE_APPEND_MAX_BYTES;

pub async fn voice_get_status(Extension(state): Extension<Arc<AppState>>) -> Json<VoiceStatus> {
    Json(voice_get_status_core(&state.voice).await)
}

pub async fn voice_get_settings(Extension(state): Extension<Arc<AppState>>) -> Json<VoiceSettings> {
    Json(voice_get_settings_core(&state.voice).await)
}

#[derive(Deserialize)]
pub struct SetSettingsParams {
    pub settings: VoiceSettings,
}

pub async fn voice_set_settings(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetSettingsParams>,
) -> Result<Json<VoiceSettings>, AppCommandError> {
    voice_set_settings_core(&state.voice, params.settings)
        .await
        .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelParams {
    pub model_id: String,
}

pub async fn voice_model_download(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ModelParams>,
) -> Result<Json<VoiceModel>, AppCommandError> {
    voice_model_download_core(&state.voice, &params.model_id).map(Json)
}

pub async fn voice_model_cancel(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ModelParams>,
) -> Json<()> {
    voice_model_cancel_core(&state.voice, &params.model_id);
    Json(())
}

pub async fn voice_model_delete(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ModelParams>,
) -> Result<Json<()>, AppCommandError> {
    voice_model_delete_core(&state.voice, &params.model_id)
        .await
        .map(Json)
}

pub async fn voice_prepare(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<()>, AppCommandError> {
    voice_prepare_core(&state.voice).await.map(Json)
}

#[derive(Deserialize)]
pub struct CloudTestParams {
    pub settings: CloudSettings,
}

pub async fn voice_cloud_test(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<CloudTestParams>,
) -> Result<Json<Transcript>, AppCommandError> {
    voice_cloud_test_core(&state.voice, params.settings)
        .await
        .map(Json)
}

/// A call's arguments under the one name the Tauri command takes them by.
#[derive(Deserialize)]
pub struct Params<T> {
    pub params: T,
}

pub async fn voice_start(
    Extension(state): Extension<Arc<AppState>>,
    Json(call): Json<Params<StartParams>>,
) -> Result<Json<StartResult>, AppCommandError> {
    voice_start_core(&state.voice, call.params).await.map(Json)
}

/// The body is the audio; the arguments are in `BINARY_ARGS_HEADER`.
pub async fn voice_append(
    Extension(state): Extension<Arc<AppState>>,
    headers: HeaderMap,
    audio: Bytes,
) -> Result<Json<AppendResult>, AppCommandError> {
    let params = parse_binary_args(
        headers
            .get(BINARY_ARGS_HEADER)
            .and_then(|value| value.to_str().ok()),
    )?;
    voice_append_core(&state.voice, params, &audio)
        .await
        .map(Json)
}

/// Held for as long as the recognition takes.
pub async fn voice_finish(
    Extension(state): Extension<Arc<AppState>>,
    Json(call): Json<Params<FinishParams>>,
) -> Result<Json<Transcript>, AppCommandError> {
    voice_finish_core(&state.voice, call.params).await.map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolishPrepareParams {
    pub folder_path: Option<String>,
}

pub async fn voice_polish_prepare(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<PolishPrepareParams>,
) -> Result<Json<PolishPrepared>, AppCommandError> {
    voice_polish_prepare_core(
        &state.db,
        &state.connection_manager,
        &state.data_dir,
        params.folder_path.as_deref(),
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
pub struct PolishParams {
    pub request: PolishRequest,
}

pub async fn voice_polish(
    Json(params): Json<PolishParams>,
) -> Result<Json<Polished>, AppCommandError> {
    voice_polish_core(params.request).await.map(Json)
}

#[derive(Deserialize)]
pub struct CancelParams {
    pub id: String,
}

pub async fn voice_cancel(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<CancelParams>,
) -> Json<()> {
    voice_cancel_core(&state.voice, &params.id);
    Json(())
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use axum_test::{TestResponse, TestServer};
    use serde_json::{json, Value};

    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::web::shutdown::ShutdownSignal;

    struct Site {
        server: TestServer,
        _dir: tempfile::TempDir,
    }

    impl Site {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let static_dir = dir.path().join("static");
            std::fs::create_dir_all(&static_dir).unwrap();
            std::fs::write(static_dir.join("index.html"), "<html></html>").unwrap();
            let state = AppState::new_for_test(fresh_in_memory_db().await, dir.path().join("app"));
            let router = crate::web::router::build_router(
                Arc::new(state),
                "shared".to_string(),
                static_dir,
                Arc::new(ShutdownSignal::new()),
            );
            Self {
                server: TestServer::new(router).unwrap(),
                _dir: dir,
            }
        }

        async fn call(&self, command: &str, args: Value) -> TestResponse {
            self.server
                .post(&format!("/api/{command}"))
                .authorization_bearer("shared")
                .json(&args)
                .await
        }

        /// As `callBinary` of the web transport sends it.
        async fn append(&self, audio: Vec<u8>) -> TestResponse {
            let args = json!({ "sessionId": "unknown", "offset": 0 }).to_string();
            self.server
                .post("/api/voice_append")
                .authorization_bearer("shared")
                .add_header(BINARY_ARGS_HEADER, urlencoding::encode(&args).into_owned())
                .bytes(audio.into())
                .content_type("application/octet-stream")
                .await
        }
    }

    #[track_caller]
    fn assert_gone(response: TestResponse) {
        response.assert_status(StatusCode::NOT_FOUND);
        assert_eq!(
            response.json::<Value>()["i18n_key"],
            "voice.session_gone",
            "the page starts again on this key"
        );
    }

    #[tokio::test]
    async fn audio_is_the_body_and_its_arguments_a_header() {
        let site = Site::new().await;
        // Got as far as looking for the recording, at the size limit too.
        assert_gone(site.append(vec![0; 4]).await);
        assert_gone(site.append(vec![0; VOICE_APPEND_BODY_LIMIT]).await);

        site.append(vec![0; VOICE_APPEND_BODY_LIMIT + 1])
            .await
            .assert_status(StatusCode::PAYLOAD_TOO_LARGE);
        site.append(vec![0; 3])
            .await
            .assert_status(StatusCode::BAD_REQUEST);
        site.server
            .post("/api/voice_append")
            .authorization_bearer("shared")
            .bytes(vec![0u8; 4].into())
            .await
            .assert_status(StatusCode::BAD_REQUEST);
        site.server
            .post("/api/voice_append")
            .bytes(vec![0u8; 4].into())
            .await
            .assert_status(StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn unknown_recordings_are_gone_and_nothing_to_cancel() {
        let site = Site::new().await;
        let finish = json!({ "params": { "sessionId": "unknown", "totalSamples": 1 } });
        assert_gone(site.call("voice_finish", finish).await);
        site.call("voice_cancel", json!({ "id": "unknown" }))
            .await
            .assert_status_ok();
    }

    #[tokio::test]
    async fn settings_are_kept_tidied_and_starting_needs_an_engine() {
        let site = Site::new().await;
        let settings = json!({ "enabled": false, "engine": "local", "language": "zh-CN" });
        let saved = site
            .call("voice_set_settings", json!({ "settings": settings }))
            .await;
        saved.assert_status_ok();
        let saved: Value = saved.json();
        assert_eq!(saved["language"], "zh");
        let read = site.call("voice_get_settings", json!({})).await;
        assert_eq!(read.json::<Value>(), saved);

        let start = json!({ "params": { "clientId": "page" } });
        let refused = site.call("voice_start", start).await;
        refused.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(refused.json::<Value>()["i18n_key"], "voice.not_configured");
    }
}
