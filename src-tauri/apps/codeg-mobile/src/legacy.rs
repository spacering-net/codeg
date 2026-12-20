//! The computers the previous native app kept, brought over
//! (`codeg_mobile_core::legacy`).
//!
//! At start the previous app's servers are taken over once (its data read,
//! kept here as pending imports, then erased). The launcher lists them
//! ([`legacy_pending`]) and asks for the import ([`legacy_import`]) whenever
//! it lists the computers: each pending server is paired like a computer
//! added by address and token, its shared token exchanged for a device token
//! of this phone. One that does not answer stays pending for the next time;
//! one whose token the computer refuses stays listed with the reason until
//! the user forgets it ([`legacy_forget`]).

use std::sync::Mutex;

use codeg_mobile_core::direct;
use codeg_mobile_core::legacy::{
    after_failure, pending_token_key, AfterFailure, PendingImports, PendingServer,
};
use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::commands::{default_name, device_name, keep_direct, CommandError};
use crate::state::MobileState;

pub struct LegacyImports {
    pending: Mutex<PendingImports>,
    /// One take-over at a time (at start, and before the first listing).
    // Phones only: a desktop has no previous app.
    #[cfg_attr(not(mobile), allow(dead_code))]
    taking_over: tokio::sync::Mutex<()>,
    /// One import at a time: the launcher asks whenever it lists the
    /// computers.
    importing: tokio::sync::Mutex<()>,
}

impl LegacyImports {
    pub fn load(app: &AppHandle) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = app.path().app_data_dir()?;
        Ok(Self {
            pending: Mutex::new(PendingImports::load(dir.join("legacy-import.json"))),
            taking_over: tokio::sync::Mutex::new(()),
            importing: tokio::sync::Mutex::new(()),
        })
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, PendingImports> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A server of the previous app not added yet, for the launcher.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingView {
    pub id: String,
    pub name: String,
    pub address: String,
    pub plaintext: bool,
    /// Why it will not be added (an error code); none while it is tried.
    pub failed: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportView {
    /// How many computers this call added.
    pub imported: usize,
    pub pending: Vec<PendingView>,
}

fn pending_views(imports: &LegacyImports) -> Vec<PendingView> {
    imports
        .pending()
        .pending()
        .iter()
        .map(|p| PendingView {
            id: p.id.clone(),
            name: p.name.clone(),
            address: p.address.clone(),
            plaintext: direct::normalize_base_url(&p.address)
                .is_ok_and(|base| base.scheme() == "http"),
            failed: p.failed.clone(),
        })
        .collect()
}

/// At start: takes over the previous app's data, unless that was done.
pub async fn take_over_at_start(app: AppHandle) {
    take_over(&app).await;
}

/// Reads the previous app's servers into the pending imports and erases its
/// data (once; again only after a failure). Off the async runtime: the
/// platform calls block.
async fn take_over(app: &AppHandle) {
    #[cfg(mobile)]
    {
        use tauri_plugin_codeg_secrets::SecretsExt;

        let imports = app.state::<LegacyImports>();
        let _taking_over = imports.taking_over.lock().await;
        if imports.pending().is_settled() {
            return;
        }
        let app = app.clone();
        let result = tauri::async_runtime::spawn_blocking(move || {
            let state = app.state::<MobileState>();
            let imports = app.state::<LegacyImports>();
            let old = crate::native_store::NativeLegacyApp(app.codeg_secrets().clone());
            let taken = imports.pending().take_over(&old, state.secrets());
            taken
        })
        .await;
        match result {
            Ok(Ok(0)) => {}
            Ok(Ok(taken)) => log::info!("{taken} computers to bring over from the previous app"),
            Ok(Err(err)) => log::warn!("could not take over the previous app's data: {err}"),
            Err(err) => log::warn!("taking over the previous app's data stopped: {err}"),
        }
    }
    // No previous app on a desktop.
    #[cfg(not(mobile))]
    let _ = app;
}

enum Outcome {
    Added,
    /// The computer is in the list already (added again by hand).
    Listed,
    Retry,
    GiveUp(&'static str),
}

async fn import_one(state: &MobileState, server: &PendingServer) -> Outcome {
    let token = match state.secrets().get(&pending_token_key(&server.id)) {
        Ok(Some(token)) => token,
        Ok(None) => return Outcome::GiveUp("unauthorized"),
        Err(err) => {
            log::warn!(
                "could not read the token to import {}: {err}",
                server.address
            );
            return Outcome::Retry;
        }
    };
    if let Ok(base) = direct::normalize_base_url(&server.address) {
        let base = direct::base_string(&base);
        if state.with_hosts(|hosts| hosts.find_by_direct(&base).is_some()) {
            return Outcome::Listed;
        }
    }
    // The previous app reached the computer at this very address, plain
    // http included: the user chose it there, so it comes over as it was
    // (marked plaintext in the list) rather than being asked about again.
    let paired =
        match direct::pair(state.api(), &server.address, &token, &device_name(), true).await {
            Ok(paired) => paired,
            Err(err) => {
                log::info!("{} is not imported yet: {err}", server.address);
                return match after_failure(&err) {
                    AfterFailure::Retry => Outcome::Retry,
                    AfterFailure::GiveUp => Outcome::GiveUp(err.code()),
                };
            }
        };
    let name = if server.name.trim().is_empty() {
        default_name(&direct::base_string(&paired.base))
    } else {
        server.name.clone()
    };
    match keep_direct(state, paired, name).await {
        Ok(_) => Outcome::Added,
        Err(err) => {
            log::warn!("could not keep {}: {}", server.address, err.detail);
            Outcome::Retry
        }
    }
}

/// The previous app's computers not added yet (read from it first, the
/// first time). Answers at once: nothing is contacted.
#[tauri::command]
pub async fn legacy_pending(
    app: AppHandle,
    imports: State<'_, LegacyImports>,
) -> Result<Vec<PendingView>, CommandError> {
    take_over(&app).await;
    Ok(pending_views(&imports))
}

/// Adds the previous app's computers that can be reached now; answers what
/// is still pending.
#[tauri::command]
pub async fn legacy_import(
    app: AppHandle,
    state: State<'_, MobileState>,
    imports: State<'_, LegacyImports>,
) -> Result<ImportView, CommandError> {
    let state = state.inner().clone();
    let _importing = imports.importing.lock().await;
    take_over(&app).await;
    let to_try = imports.pending().to_try();
    let outcomes =
        futures_util::future::join_all(to_try.iter().map(|server| import_one(&state, server)))
            .await;
    let mut imported = 0;
    for (server, outcome) in to_try.iter().zip(outcomes) {
        let kept = match outcome {
            Outcome::Retry => Ok(()),
            Outcome::GiveUp(code) => imports.pending().give_up(&server.id, code),
            Outcome::Added | Outcome::Listed => {
                if matches!(outcome, Outcome::Added) {
                    imported += 1;
                }
                imports.pending().finish(&server.id, state.secrets())
            }
        };
        if let Err(err) = kept {
            log::warn!("could not update the computers to import: {err}");
        }
    }
    Ok(ImportView {
        imported,
        pending: pending_views(&imports),
    })
}

/// Drops a server of the previous app the user does not want added.
#[tauri::command]
pub async fn legacy_forget(
    state: State<'_, MobileState>,
    imports: State<'_, LegacyImports>,
    id: String,
) -> Result<Vec<PendingView>, CommandError> {
    imports
        .pending()
        .finish(&id, state.secrets())
        .map_err(|err| CommandError::new("storage", err.to_string()))?;
    Ok(pending_views(&imports))
}
