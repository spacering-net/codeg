//! Codeg for iOS and Android.
//!
//! One WebView. It starts on the launcher (the app's own page, built from
//! `relay-shell/src/native/`): the list of computers, adding one, and what
//! went wrong when one cannot be opened. Opening a computer navigates the
//! WebView to that computer's own `/mobile` page through the loopback proxy
//! (`codeg_mobile_core::proxy`), so the page is always the computer's own
//! version. Only the launcher can call the app's commands: the computers'
//! pages are remote origins, which Tauri gives no IPC (no capability names
//! them); they reach the app through `/__codeg_native/` on their own origin.

mod commands;
mod legacy;
#[cfg(mobile)]
mod native_store;
mod state;

use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_opener::OpenerExt;

use state::MobileState;

/// The launcher's address in the WebView: Tauri serves the app's own pages
/// on a custom scheme, which Android and Windows reach as plain http.
#[cfg(any(target_os = "android", windows))]
pub(crate) const LAUNCHER_URL: &str = "http://tauri.localhost/";
#[cfg(not(any(target_os = "android", windows)))]
pub(crate) const LAUNCHER_URL: &str = "tauri://localhost/";

pub(crate) fn platform() -> &'static str {
    if cfg!(target_os = "ios") {
        "ios"
    } else if cfg!(target_os = "android") {
        "android"
    } else {
        std::env::consts::OS
    }
}

/// Tells every page in the WebView, before its own scripts run, that it is
/// inside the app. A computer's page checks this (`isNativeShell()`) rather
/// than Tauri's globals, which Tauri puts into every page, remote or not.
fn native_marker_script() -> String {
    let marker = serde_json::json!({
        "shell": codeg_mobile_core::NATIVE_CONTRACT,
        "platform": platform(),
        "version": env!("CARGO_PKG_VERSION"),
    });
    format!(
        "Object.defineProperty(window, '__CODEG_MOBILE__', {{ value: Object.freeze({marker}) }});"
    )
}

/// Where the WebView may go: the launcher and the computers' listeners.
/// Anything else is a link out of the app and opens in the system browser.
fn stays_in_app(url: &url::Url, ports: &[u16]) -> bool {
    match (url.scheme(), url.host_str()) {
        ("tauri", Some("localhost")) => true,
        ("http", Some("tauri.localhost")) => true,
        ("http", Some("127.0.0.1")) => url.port().is_some_and(|port| ports.contains(&port)),
        ("about", _) => url.as_str() == "about:blank",
        _ => false,
    }
}

fn create_main_window(app: &tauri::AppHandle, state: MobileState) -> tauri::Result<()> {
    let opener = app.clone();
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .initialization_script(native_marker_script())
        .on_navigation(move |url| {
            if stays_in_app(url, &state.proxy().ports()) {
                return true;
            }
            if matches!(url.scheme(), "http" | "https" | "mailto" | "tel") {
                let opener = opener.clone();
                let url = url.to_string();
                tauri::async_runtime::spawn(async move {
                    if let Err(err) = opener.opener().open_url(&url, None::<&str>) {
                        log::warn!("could not open {url}: {err}");
                    }
                });
            }
            false
        });
    #[cfg(desktop)]
    let builder = builder.title("Codeg").inner_size(430.0, 900.0);
    builder.build()?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Info)
                .build(),
        )
        .plugin(tauri_plugin_opener::init());
    #[cfg(mobile)]
    let app = app
        .plugin(tauri_plugin_barcode_scanner::init())
        .plugin(tauri_plugin_codeg_secrets::init());
    let app = app
        .invoke_handler(tauri::generate_handler![
            commands::launcher_state,
            commands::host_add_direct,
            commands::host_scan,
            commands::host_pair,
            commands::operation_cancel,
            commands::host_status,
            commands::host_open,
            commands::host_remove,
            commands::host_rename,
            legacy::legacy_pending,
            legacy::legacy_import,
            legacy::legacy_allow_plaintext,
            legacy::legacy_forget,
        ])
        .setup(|app| {
            let state = MobileState::init(app.handle())?;
            app.manage(state.clone());
            app.manage(legacy::LegacyImports::load(app.handle())?);
            // The previous native app's computers, read once (the launcher
            // adds them, `legacy::legacy_import`).
            tauri::async_runtime::spawn(legacy::take_over_at_start(app.handle().clone()));
            create_main_window(app.handle(), state.clone())?;
            tauri::async_runtime::spawn(async move { state.start_listeners().await });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("the Codeg app could not start");
    app.run(|handle, event| {
        let Some(state) = handle.try_state::<MobileState>() else {
            return;
        };
        let state = state.inner().clone();
        match event {
            // Back in the foreground: the system may have taken the
            // listening sockets away meanwhile (iOS), and the tunnel in use
            // checks it is still alive.
            RunEvent::Resumed => {
                tauri::async_runtime::spawn(async move { state.revive().await });
            }
            #[cfg(mobile)]
            RunEvent::WindowEvent {
                event: tauri::WindowEvent::Resumed,
                ..
            } => {
                tauri::async_runtime::spawn(async move { state.revive().await });
            }
            #[cfg(mobile)]
            RunEvent::WindowEvent {
                event: tauri::WindowEvent::Suspended,
                ..
            } => state.suspend(),
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_launcher_and_known_computers_in_the_app() {
        let ports = [41001, 41002];
        let inside = [
            "tauri://localhost/",
            "tauri://localhost/index.html?from=x",
            "http://tauri.localhost/",
            "http://127.0.0.1:41001/mobile",
            "about:blank",
        ];
        for url in inside {
            assert!(stays_in_app(&url.parse().unwrap(), &ports), "{url}");
        }
        let outside = [
            "https://github.com/",
            "http://127.0.0.1:41003/mobile",
            "http://127.0.0.1/",
            "http://localhost:41001/",
            "tauri://evil/",
            "mailto:a@b.c",
        ];
        for url in outside {
            assert!(!stays_in_app(&url.parse().unwrap(), &ports), "{url}");
        }
    }

    #[test]
    fn the_marker_names_the_contract() {
        let script = native_marker_script();
        assert!(script.contains("__CODEG_MOBILE__"));
        assert!(script.contains(&format!("\"shell\":{}", codeg_mobile_core::NATIVE_CONTRACT)));
    }
}
