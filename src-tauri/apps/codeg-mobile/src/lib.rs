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
//! A computer's "Add device" link the system opens the app with goes to the
//! launcher too (`app_link`). Push notifications (`push`) are each
//! computer's own, turned on from its page; a tapped one opens its computer
//! and conversation (`push_open`).

mod app_link;
mod commands;
mod device;
mod legacy;
mod local_network;
mod native;
#[cfg(mobile)]
mod native_store;
mod push;
mod push_open;
mod routes;
mod srn;
mod state;

use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};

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
///
/// iOS asks about every frame's navigations, not only the page's, and a
/// link that opens a new window (`target=_blank`, `window.open`) as one of
/// them; Android about the page's. So the frames a page makes itself stay
/// too: empty ones and `srcdoc` (`about:`), and documents it makes
/// (`data:`, whose origin is opaque, with no IPC and no cookies, and
/// `blob:` URLs of an origin that stays).
fn stays_in_app(url: &url::Url, ports: &[u16]) -> bool {
    if is_launcher(url) {
        return true;
    }
    match (url.scheme(), url.host_str()) {
        ("http", Some("127.0.0.1")) => url.port().is_some_and(|port| ports.contains(&port)),
        ("about", _) => matches!(url.as_str(), "about:blank" | "about:srcdoc"),
        ("data", _) => true,
        ("blob", _) => url::Url::parse(url.path())
            .is_ok_and(|inner| inner.scheme() != "blob" && stays_in_app(&inner, ports)),
        _ => false,
    }
}

/// Whether `url` is the launcher (any of its pages).
pub(crate) fn is_launcher(url: &url::Url) -> bool {
    matches!(
        (url.scheme(), url.host_str()),
        ("tauri", Some("localhost")) | ("http", Some("tauri.localhost"))
    )
}

// Voice input: wry lets a page have the microphone without asking a second
// time (the system asks once), which is right here and needs no permission
// handler. The page is always the launcher or one of the listeners'
// (`stays_in_app`), and a frame of another or an opaque origin in it (an
// HTML preview, an extension's page) gets it only from an `allow` attribute,
// which none has.
fn create_main_window(app: &tauri::AppHandle, state: MobileState) -> tauri::Result<()> {
    let opener = app.clone();
    // Without a port of the app's own, the pages ask it on their computer's.
    if let Err(err) = tauri::async_runtime::block_on(state.proxy().open_app_port()) {
        log::warn!("could not open the app's own port: {err}");
    }
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .initialization_script(native_marker_script())
        .initialization_script(codeg_mobile_core::proxy::PAGE_SCRIPT)
        // The Safari / Chrome inspector in development builds only.
        .devtools(cfg!(debug_assertions))
        .on_navigation(move |url| {
            if stays_in_app(url, &state.proxy().ports()) {
                return true;
            }
            if matches!(url.scheme(), "http" | "https" | "mailto" | "tel") {
                native::open_outside(&opener, url.as_str());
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
        .plugin(tauri_plugin_haptics::init())
        .plugin(tauri_plugin_codeg_native::init())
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
            commands::host_set_route,
            srn::srn_account,
            srn::srn_sign_in,
            srn::srn_sign_out,
            srn::srn_hosts,
            srn::srn_pair,
            srn::srn_open_link_settings,
            app_link::app_link_take,
            push_open::push_open_take,
        ])
        .setup(|app| {
            let state = MobileState::init(app.handle())?;
            app.manage(state.clone());
            app.manage(legacy::LegacyImports::load(app.handle())?);
            app.manage(app_link::Inbox::default());
            app.manage(push_open::Inbox::default());
            // The previous native app's computers, read once (the launcher
            // adds them, `legacy::legacy_import`).
            tauri::async_runtime::spawn(legacy::take_over_at_start(app.handle().clone()));
            create_main_window(app.handle(), state.clone())?;
            #[cfg(mobile)]
            app_link::listen(app.handle());
            push::start(app.handle(), state.clone());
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
                tauri::async_runtime::spawn(async move {
                    state.revive().await;
                    push::on_foreground(&state).await;
                });
            }
            #[cfg(mobile)]
            RunEvent::WindowEvent {
                event: tauri::WindowEvent::Resumed,
                ..
            } => {
                tauri::async_runtime::spawn(async move {
                    state.revive().await;
                    push::on_foreground(&state).await;
                });
            }
            #[cfg(mobile)]
            RunEvent::WindowEvent {
                event: tauri::WindowEvent::Suspended,
                ..
            } => state.suspend(),
            #[cfg(target_os = "ios")]
            RunEvent::WindowEvent {
                event: tauri::WindowEvent::Focused(true),
                ..
            } => state.in_front(),
            // A Universal Link the app was opened with (a running app's
            // scene, or the app's delegate); one opening a scene that is
            // starting comes through the app's plugin (`app_link::listen`).
            #[cfg(target_os = "ios")]
            RunEvent::Opened { urls } => {
                for url in urls {
                    app_link::receive(handle, url.as_str());
                }
            }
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
            "about:srcdoc",
            "blob:http://127.0.0.1:41001/0b6c1f9e-4a4e-4c55-9a52-0f1e2d3c4b5a",
            "data:text/html,<p>hi</p>",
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
            "about:config",
            "blob:http://127.0.0.1:41003/0b6c1f9e",
            "blob:https://github.com/0b6c1f9e",
            "blob:blob:http://127.0.0.1:41001/x",
            "javascript:alert(1)",
            "file:///etc/hosts",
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
