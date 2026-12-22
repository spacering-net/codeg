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
//! the user forgets it ([`legacy_forget`]). A plain `http://` one is not
//! contacted until the user agreed to it ([`legacy_allow_plaintext`]).

use codeg_mobile_core::direct;
use codeg_mobile_core::legacy::{
    pair_pending, Attempt, ImportQueue, PendingImports, PendingServer,
};
use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::commands::{default_name, keep_direct, CommandError};
use crate::local_network;
use crate::state::MobileState;

pub struct LegacyImports {
    queue: ImportQueue,
    /// One take-over at a time (at start, and before the first listing).
    // Phones only: a desktop has no previous app.
    #[cfg_attr(not(mobile), allow(dead_code))]
    taking_over: tokio::sync::Mutex<()>,
}

impl LegacyImports {
    pub fn load(app: &AppHandle) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = app.path().app_data_dir()?;
        Ok(Self {
            queue: ImportQueue::new(PendingImports::load(dir.join("legacy-import.json"))),
            taking_over: tokio::sync::Mutex::new(()),
        })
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
    /// Plain `http://` the user has not agreed to yet: not contacted until
    /// then.
    pub needs_consent: bool,
    /// Why it will not be added (an error code); none while it is tried.
    pub failed: Option<String>,
    /// What the last try ran into, when it is tried again.
    pub last_error: Option<String>,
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
        .queue
        .imports()
        .pending()
        .iter()
        .map(|p| PendingView {
            id: p.id.clone(),
            name: p.name.clone(),
            address: p.address.clone(),
            plaintext: p.is_plaintext(),
            needs_consent: p.needs_consent(),
            failed: p.failed.clone(),
            last_error: p.last_error.clone(),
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
        if imports.queue.imports().is_settled() {
            return;
        }
        let app = app.clone();
        let result = tauri::async_runtime::spawn_blocking(move || {
            let state = app.state::<MobileState>();
            let imports = app.state::<LegacyImports>();
            let old = crate::native_store::NativeLegacyApp(app.codeg_secrets().clone());
            let taken = imports.queue.imports().take_over(&old, state.secrets());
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

/// Adds one pending server: pairs (plain http only if the user agreed to
/// it), then keeps the computer like one added by address and token.
async fn import_one(state: &MobileState, server: PendingServer, token: String) -> Attempt {
    if let Ok(base) = direct::normalize_base_url(&server.address) {
        let base = direct::base_string(&base);
        if state.with_hosts(|hosts| hosts.find_by_direct(&base).is_some()) {
            return Attempt::Listed;
        }
    }
    let paired = match pair_pending(state.api(), &server, &token, state.device_name()).await {
        Ok(paired) => paired,
        Err(err) => {
            log::info!("{} is not imported yet: {err}", server.address);
            return Attempt::after(&err);
        }
    };
    let name = if server.name.trim().is_empty() {
        default_name(&direct::base_string(&paired.base))
    } else {
        server.name.clone()
    };
    match keep_direct(state, paired, name).await {
        Ok(_) => Attempt::Added,
        Err(err) => {
            log::warn!("could not keep {}: {}", server.address, err.detail);
            Attempt::Retry("storage")
        }
    }
}

/// Adds the pending servers that can be added now (or `only` that one).
async fn import_all(
    state: &MobileState,
    imports: &LegacyImports,
    only: Option<&str>,
) -> ImportView {
    let addresses: Vec<String> = imports
        .queue
        .imports()
        .to_try()
        .into_iter()
        .filter(|server| only.is_none_or(|id| server.id == id))
        .filter_map(|server| direct::normalize_base_url(&server.address).ok())
        .map(String::from)
        .collect();
    local_network::prepare(state.app(), &addresses, true).await;
    let imported = imports
        .queue
        .import(state.secrets(), only, move |server, token| {
            import_one(state, server, token)
        })
        .await;
    ImportView {
        imported,
        pending: pending_views(imports),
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
    take_over(&app).await;
    Ok(import_all(state.inner(), &imports, None).await)
}

/// The user agreed to reach a plain `http://` server of the previous app:
/// it is added now if it answers (it alone: the launcher shows only it as
/// being added; the others are left to [`legacy_import`]).
#[tauri::command]
pub async fn legacy_allow_plaintext(
    state: State<'_, MobileState>,
    imports: State<'_, LegacyImports>,
    id: String,
) -> Result<ImportView, CommandError> {
    imports
        .queue
        .imports()
        .allow_plaintext(&id)
        .map_err(|err| CommandError::new("storage", err.to_string()))?;
    Ok(import_all(state.inner(), &imports, Some(&id)).await)
}

/// Drops a server of the previous app the user does not want added. Waits
/// for an import under way; when that import added it, fails with
/// `already_added`: it is among the computers now, to be removed there.
#[tauri::command]
pub async fn legacy_forget(
    state: State<'_, MobileState>,
    imports: State<'_, LegacyImports>,
    id: String,
) -> Result<Vec<PendingView>, CommandError> {
    let was_pending = imports
        .queue
        .forget(&id, state.secrets())
        .await
        .map_err(|err| CommandError::new("storage", err.to_string()))?;
    if !was_pending {
        return Err(CommandError::new("already_added", String::new()));
    }
    Ok(pending_views(&imports))
}
