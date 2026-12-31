// The ACP connection driver (`acp::connection`) wraps the enormous
// `run_connection` future in a `block_on(async move { … })` frame whose type
// layout nests deep enough to blow rustc's default query depth of 128 (it
// overflowed by ~130 when computing the async block's layout). This is a
// compile-time type-recursion knob, unrelated to any runtime limit — bump it
// so the giant future's layout resolves. See the big-stack thread in
// `acp/connection.rs` for the sibling *runtime* mitigation of the same frame.
#![recursion_limit = "256"]
// The unoptimized lib test binary trips the same harmless macOS
// "__eh_frame section too large" linker warning as the `codeg` binary; see the
// note at the top of `main.rs`. Only under `cfg(test)`: elsewhere the crate is
// built as an rlib only, which is not the root of any link, so rustc flags the
// allow there as an unused attribute (an error under clippy's -D warnings).
#![cfg_attr(all(test, debug_assertions), allow(linker_messages))]

pub use codeg_acp::acp;
pub use codeg_history::acp_transcript;
pub use codeg_acp::agent_turn_files;
pub use codeg_acp::agent_auth;
pub use codeg_acp::agents;
pub use codeg_acp::conversation_search;
pub use codeg_acp::driver;
pub use codeg_acp::drivers;
pub use codeg_acp::moves;
pub use codeg_acp::native_cutover;
pub use codeg_acp::readiness;
pub use codeg_acp::runtime_store;
pub use codeg_acp::source_conversion;
pub use codeg_acp::trust;
pub use acp::{
    idle_sweep_task, idle_timeout_from_env, lifecycle_subscriber_task, SWEEP_INTERVAL_SECS,
};
pub use acp::scratch_dir::scratch_sweep_task;
pub use network::proxy::init_proxy_from_db;
pub use codeg_core::app_error;
#[cfg(all(feature = "tauri-runtime", target_os = "macos"))]
mod app_menu;
pub mod app_state;
pub use codeg_base::appimage_env;
pub mod automation;
pub mod backgrounds;
/// Built-in browser. Only its wire types and its grant rules compile in server
/// mode — see `browser/mod.rs` for why those two, and only those two.
pub mod browser;
pub mod chat_channel;
pub mod cli_run;
pub mod commands;
pub use codeg_work::commit_message;
pub use codeg_acp::computer;
pub mod db;
pub mod deep_link;
/// The extension system (both runtimes): `extensions::ExtensionHost` and what
/// it assembles — runtime, gateway, hook chain, event projection,
/// contributions, MCP relay. Built at both startup points; dormant while
/// "Experimental: Extensions" is off.
pub mod extensions;
pub use codeg_core::folder_links;
pub use codeg_work::forge;
pub use codeg_core::git_credential;
pub use codeg_core::git_repo;
/// The SpaceRing Harness catalog: the one client, cache and set of rules
/// every request to it goes through (both runtimes).
pub use codeg_harness::harness;
pub use codeg_protocol::intern;
#[cfg(feature = "tauri-runtime")]
mod invoke_handler;
pub use codeg_core::keyring_store;
pub use codeg_core::logging;
pub use codeg_core::models;
pub use codeg_core::network;
pub use codeg_core::voice;
pub use codeg_work::voice_polish;
pub use codeg_core::office_watch;
pub use codeg_acp::parsers;
pub use codeg_base::paths;
pub use codeg_personal_agent::personal_agent;
pub mod inbox_sessions;
pub mod pet_sessions;
pub mod pet_state_mapper;
pub mod pets;
#[cfg(feature = "tauri-runtime")]
pub mod preferences;
pub use codeg_base::process;
pub use codeg_core::process_tree;
#[cfg(all(feature = "tauri-runtime", target_os = "macos"))]
mod relaunch;
pub mod relay;
pub use codeg_core::runtime_lock;
pub use codeg_core::runtimes;
#[cfg(feature = "tauri-runtime")]
mod secure_input;
/// The skills engine: every skill link, copy, status and store write
/// (both runtimes).
pub use codeg_harness::skills;
/// Signing in to SpaceRing (SRN): the account API client (both runtimes)
/// and the desktop's account (desktop only).
pub mod srn;
#[cfg(feature = "tauri-runtime")]
mod startup_error;
pub mod supervise;
pub use codeg_acp::text_generation;
pub use codeg_acp::terminal;
pub use codeg_history::turn_timings;
pub mod update;
pub use codeg_acp::usage_limits;
pub mod web;
#[cfg(feature = "tauri-runtime")]
mod webview_focus;
#[cfg(feature = "tauri-runtime")]
mod webview_visibility;
pub use codeg_work::work_task;
pub mod workspace_state;
pub use codeg_core::workspace_transfer;

/// Sweep stale ACP binary cache trash created by the rename-aside fallback in
/// `acp::binary_cache::clear_agent_cache`. Safe to call any time; intended to
/// be invoked once at startup from a detached OS thread. Does not block, does
/// not panic, errors are silently dropped.
pub fn sweep_acp_binary_trash() {
    crate::acp::binary_cache::sweep_trash();
}

/// Reclaim per-launch ACP scratch directories, and Claude's launch files with
/// the keys in them, left by a previous run — the crash/force-quit backstop
/// for the in-session sweep. Same contract as [`sweep_acp_binary_trash`]: safe
/// any time, intended for a detached startup thread, never panics.
///
/// Deletes only directories whose recorded owner is positively confirmed dead
/// (or is this process and not live — see `acp::scratch_dir`), and never leaves
/// codeg's own `codeg-acp/` and `claude-launch/` subtrees, so a peer codeg
/// instance's work and any other application's temp files are both out of
/// reach by construction.
pub fn sweep_acp_scratch_dirs() {
    crate::acp::scratch_dir::sweep_foreign_orphans();
    crate::acp::scratch_dir::sweep_own_orphans();
    crate::drivers::claude::sweep_launch_files();
}

#[cfg(feature = "tauri-runtime")]
mod tauri_app {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::acp::manager::ConnectionManager;
    use crate::chat_channel::manager::ChatChannelManager;
    use crate::commands::{
        browser as browser_commands, delegation as delegation_commands, notification, windows,
        workspace_windows,
    };
    use crate::terminal::manager::TerminalManager;
    use crate::{db, git_credential, network, paths, process, web};
    use tauri::Manager;

    static APP_QUITTING: AtomicBool = AtomicBool::new(false);

    /// Everything a quit does before the process goes.
    ///
    /// Runs from both `RunEvent::ExitRequested` and `RunEvent::Exit`, because
    /// neither sees every quit. Tray Quit, the close button's exit and a
    /// relaunch ask first, while the event loop is still running. ⌘Q, the
    /// Dock's Quit and logging out on macOS, and logging off on Windows, do
    /// not: the app hears `Exit` alone, from inside the platform's own
    /// teardown, with the loop no longer delivering anything. Whichever
    /// arrives first does the work, and `APP_QUITTING` turns the other into a
    /// no-op. An update on Windows hears neither — the updater ends the process
    /// as soon as the installer is running — so `commands::app_update` calls
    /// this itself just before.
    ///
    /// The process ends soon after this returns, so everything here finishes
    /// before it does: nothing may be left to a spawned task, or to a window
    /// event that `Exit` would never see delivered.
    pub(crate) fn shut_down(app: &tauri::AppHandle) {
        if APP_QUITTING.swap(true, Ordering::Relaxed) {
            return;
        }
        // First, while every window is still standing: remember which
        // workspace windows are open, and stop recording before the shutdown
        // tears them down.
        workspace_windows::remember_on_quit(app);
        // The pet goes down with the process instead of being closed, so its
        // close handler never writes this. Its live origin goes with it: the
        // renderer only records a drop ~220 ms after a drag settles, and a
        // quit inside that window would otherwise bring the pet back where it
        // was before the drag.
        if let Some(pet) = app.get_webview_window(windows::PET_WINDOW_LABEL) {
            let origin = windows::pet_window_live_origin(&pet);
            if let Some(db) = app.try_state::<db::AppDatabase>() {
                tauri::async_runtime::block_on(persist_pet_closed(&db.conn, origin));
            }
        }
        // Unpublished first: from here on no CLI may pick this process.
        if let Some(access) = app.try_state::<std::sync::Arc<crate::cli_run::listener::CliAccess>>() {
            access.unpublish_now();
        }
        // Extensions next, while the agents, terminals and web service they
        // may be using still stand (extensions plan §5: nothing new starts,
        // up to 5 s to end, then killed). At once when none ran; never more
        // than `EXIT_SHUTDOWN_TIMEOUT` in all.
        if let Some(host) = app.try_state::<std::sync::Arc<crate::extensions::ExtensionHost>>() {
            tauri::async_runtime::block_on(
                crate::extensions::runtime::process::shut_down_extensions_on_exit(&host),
            );
        }
        // Relay tunnels told and closed, the relays left, before the web
        // service their requests run on goes down.
        crate::relay::shut_down();
        if let Some(ws) = app.try_state::<web::WebServerState>() {
            tauri::async_runtime::block_on(web::do_stop_web_server(&ws));
        }
        if let Some(tm) = app.try_state::<TerminalManager>() {
            tm.kill_all();
        }
        crate::office_watch::stop_all_office_watches();
        if let Some(voice) = app.try_state::<std::sync::Arc<crate::voice::VoiceService>>() {
            voice.shut_down();
        }
        if let Some(cm) = app.try_state::<ConnectionManager>() {
            tauri::async_runtime::block_on(cm.disconnect_all());
        }
    }

    /// `--open` on the desktop: the conversation opens in THIS process, by the
    /// same in-process path a deep link takes — never through the OS, which
    /// would hand `codeg://session/<id>` to whichever desktop registered the
    /// scheme (a debug build's id means another conversation in release).
    struct DesktopSessionOpener(tauri::AppHandle);

    impl crate::cli_run::service::SessionOpener for DesktopSessionOpener {
        fn open_conversation(&self, conversation_id: i32) {
            crate::deep_link::handle_raw_urls(
                &self.0,
                &[crate::cli_run::wire::session_link(conversation_id)],
            );
        }
    }

    /// Persist the pet as closed, so the next launch doesn't race-open it
    /// before the user asks for it. `active_pet_id` is deliberately kept: the
    /// user chose that pet, and they want it back the next time they open the
    /// window.
    ///
    /// `origin` is the pet's live `(x, y, scale factor)` when the caller could
    /// read it; `None` leaves the saved position alone.
    async fn persist_pet_closed(
        conn: &sea_orm::DatabaseConnection,
        origin: Option<(f64, f64, Option<f64>)>,
    ) {
        let _ = crate::commands::pet::pet_save_window_state_core(
            conn,
            crate::models::pet::PetWindowStatePatch {
                x: origin.map(|o| o.0),
                y: origin.map(|o| o.1),
                position_scale_factor: origin.and_then(|o| o.2),
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await;
    }

    /// Routes one close-button press to hide, exit, or a prompt.
    ///
    /// Called with the close already prevented; every branch is responsible
    /// for what happens instead. The prompt branches must never be able to
    /// swallow the press: if no dialog can answer it, each falls back to
    /// acting on its own.
    ///
    /// Two things stand behind that, because nothing here can observe whether a
    /// dialog actually appeared. `main` is built visible and the dialog only
    /// starts listening once React has mounted in it, so
    /// [`system_settings::close_prompt_listener_ready`] holds the press back
    /// until there is something to answer it; and
    /// [`system_settings::ClosePromptClaim::Expired`] hands the press back if a
    /// prompt that WAS sent goes unanswered, which is the only defence against
    /// everything readiness cannot see.
    ///
    /// The two branches that actually dismiss the window go through
    /// [`windows::with_macos_fullscreen_drained`], because hiding or exiting
    /// while the window still owns a macOS native-fullscreen Space leaves a
    /// black blank plus leftover toolbar chrome (issue #507). Only those
    /// branches: draining ahead of the prompt would cost the user their
    /// fullscreen even when they answer "cancel". The dialog is a webview
    /// overlay, so it is perfectly readable inside the Space.
    fn handle_main_close_request(window: &tauri::Window, label: &str) {
        use crate::commands::system_settings;
        use crate::models::CloseWindowBehavior;
        use tauri::Emitter;

        let app = window.app_handle().clone();
        let behavior = if windows::can_hide_to_tray() {
            system_settings::cached_close_behavior()
        } else {
            CloseWindowBehavior::Exit
        };

        // Only asked for once a prompt is actually going to be shown — it
        // reaps exited children, and the hide path has no business doing that.
        let running_terminals = |app: &tauri::AppHandle| {
            app.try_state::<TerminalManager>()
                .map(|tm| {
                    let emitter = web::event_bridge::EventEmitter::from_app(app);
                    tm.count_live_by_owner_window(label, Some(&emitter))
                })
                .unwrap_or(0)
        };

        let prompt = |mode: &'static str, count: usize| -> bool {
            if !system_settings::close_prompt_listener_ready() {
                // Nothing in the main webview is listening yet — it is still
                // booting, or its JS never came up at all. Emitting anyway
                // would claim the prompt flag, show no dialog, and leave the
                // press unanswered: the window would simply not react, and
                // every later press would be suppressed as a duplicate until
                // the dialog mounts and clears the flag. Report "could not
                // prompt" so the caller acts on the preference instead.
                return false;
            }
            match system_settings::try_open_close_prompt() {
                // A dialog is already up; this press is a duplicate.
                system_settings::ClosePromptClaim::AlreadyOpen => return true,
                // The last prompt was never answered, so it never arrived —
                // readiness said a listener existed and it turned out not to
                // reach one. Act on the preference instead of sending a second
                // prompt down the same silent path.
                system_settings::ClosePromptClaim::Expired => return false,
                system_settings::ClosePromptClaim::Granted => {}
            }
            let payload = system_settings::CloseRequestPayload {
                mode,
                running_terminals: count,
            };
            // Addressed to `main`, which is where the only listener lives.
            // Note this is intent, not enforcement: `TauriTransport.subscribe`
            // registers with `EventTarget::Any`, and Tauri delivers to those
            // listeners whatever the emit targets. What actually keeps the
            // prompt out of the pet / settings / pet-panel webviews — which
            // share the root layout the dialog is mounted in — is the window
            // label gate inside `CloseRequestDialog`.
            match window.emit_to(label, system_settings::CLOSE_REQUEST_EVENT, payload) {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!("[close] failed to deliver close prompt: {err}");
                    system_settings::release_close_prompt();
                    false
                }
            }
        };

        let hide = || {
            let window = window.clone();
            let handle = app.clone();
            windows::with_macos_fullscreen_drained(&app, move || {
                let label = window.label().to_string();
                crate::secure_input::release_window_focus(&window);
                let _ = window.hide();
                crate::secure_input::schedule_drain_if_no_key_window(&handle);
                // Hiding sends no resize, so nothing else would tell WebView2
                // this window is off screen. `window` here is the plain
                // `Window`; the webview's handle is the other type.
                if let Some(webview) = tauri::Manager::get_webview_window(&handle, &label) {
                    crate::webview_visibility::sync(&webview);
                }
                // Closed as far as the next launch is concerned.
                crate::commands::workspace_windows::note_hidden(&handle, &label);
            });
        };

        match behavior {
            CloseWindowBehavior::Minimize => hide(),
            CloseWindowBehavior::Exit => {
                let count = running_terminals(&app);
                // Nothing to lose, or the confirmation could not be shown —
                // either way the pinned choice stands.
                if count == 0 || !prompt("confirm_terminals", count) {
                    let quit = app.clone();
                    windows::with_macos_fullscreen_drained(&app, move || quit.exit(0));
                }
            }
            CloseWindowBehavior::Ask => {
                let count = running_terminals(&app);
                if !prompt("ask", count) {
                    // Fall back to the behavior codeg has always had. Exiting
                    // on a press the user never got to answer would discard
                    // work; hiding discards nothing.
                    hide();
                }
            }
        }
    }

    fn summarize_web_auto_start_error(err: &crate::app_error::AppCommandError) -> String {
        match err
            .detail
            .as_deref()
            .filter(|detail| !detail.trim().is_empty())
        {
            Some(detail) if detail != err.message.as_str() => {
                format!("{}: {}", err.message, detail)
            }
            _ => err.message.clone(),
        }
    }

    /// This window's share of its data directory (`runtime_lock`), held for
    /// as long as the app runs: managed state lives until it exits.
    struct HeldRuntimeLock(#[allow(dead_code)] crate::runtime_lock::RuntimeLock);

    fn notify_web_auto_start_failed(
        app: &tauri::AppHandle,
        port: u16,
        err: &crate::app_error::AppCommandError,
    ) {
        let app = app.clone();
        let body = format!(
            "Could not start the Web service on port {}: {}",
            port,
            summarize_web_auto_start_error(err)
        );
        tauri::async_runtime::spawn(async move {
            let _ =
                notification::send_notification(app, "Codeg Web service".to_string(), body).await;
        });
    }

    /// Chromium command line WebView2 appends to its own when launching.
    #[cfg(target_os = "windows")]
    const WEBVIEW2_ARGS_ENV: &str = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";

    /// Matches the dominant pattern across the Tauri 2 ecosystem (Dorion,
    /// Seelen-UI, and most production Tauri 2 apps that ship a "disable
    /// hardware acceleration" toggle all use `--disable-gpu`).
    #[cfg(target_os = "windows")]
    const WEBVIEW2_DISABLE_GPU_ARGS: [&str; 1] = ["--disable-gpu"];

    /// WebKitGTK has no command line — it reads one boolean env var per
    /// rendering path, and the two that matter fail independently:
    ///
    /// - `WEBKIT_DISABLE_DMABUF_RENDERER` drops the DMA-BUF buffer sharing
    ///   between the web and UI processes (the default since WebKitGTK 2.42).
    ///   This is the fix for the blank/black window under the proprietary
    ///   NVIDIA driver.
    /// - `WEBKIT_DISABLE_COMPOSITING_MODE` turns off accelerated compositing
    ///   outright, which is what breaks under software GL (llvmpipe) and inside
    ///   VMs / remote desktops.
    ///
    /// Both are set: the user reaching for this toggle has a black screen and
    /// no way to tell which path is at fault. An unknown variable is inert on
    /// WebKitGTK builds that no longer read it.
    #[cfg(target_os = "linux")]
    const WEBKITGTK_DISABLE_ENVS: [&str; 2] = [
        "WEBKIT_DISABLE_DMABUF_RENDERER",
        "WEBKIT_DISABLE_COMPOSITING_MODE",
    ];

    /// Comma-separated list of the env vars *this* process injected below.
    ///
    /// "Restart now" in the settings UI goes through `tauri::process::restart`,
    /// which spawns the replacement with `Command::new(exe).spawn()` — no
    /// `env_clear`, so the child inherits everything we set. Without this
    /// marker an injected override is indistinguishable from one the user
    /// exported in their shell, and turning the toggle back **off** would never
    /// take effect: the next launch would read `false`, do nothing, and still
    /// hand WebKitGTK/WebView2 the inherited flags.
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    const RENDERING_OVERRIDE_OWNED_ENV: &str = "CODEG_WEBVIEW_RENDERING_OVERRIDE";

    /// Opt-out users can disable webview hardware acceleration to work around
    /// GPU driver bugs that produce a black-screen or glitching webview. The
    /// flag is stored in a tiny sidecar file at `~/.codeg/preferences.json` so
    /// it can be read **before** anything else in `run()` — `set_var` is only
    /// sound while the process is single-threaded, and the logging init alone
    /// spawns a `tracing_appender` worker.
    ///
    /// Each webview has its own knob: Windows/WebView2 takes a Chromium command
    /// line, Linux/WebKitGTK reads boolean env vars. macOS/WKWebView exposes
    /// neither, so the toggle is hidden there and this function is not compiled.
    ///
    /// # Safety
    ///
    /// Must be called before any thread is spawned — see
    /// [`RENDERING_OVERRIDE_OWNED_ENV`] for why it also runs when the toggle is
    /// off.
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    unsafe fn apply_webview_rendering_override() {
        let owned_raw = std::env::var(RENDERING_OVERRIDE_OWNED_ENV).unwrap_or_default();
        // What a previous launch of *ours* injected. Anything not listed here
        // that is already set came from the user and stays untouched.
        let inherited: Vec<&str> = owned_raw.split(',').filter(|s| !s.is_empty()).collect();

        if !crate::preferences::load().disable_hardware_acceleration {
            // SAFETY: forwarded from this function's own contract.
            unsafe { withdraw_webview_rendering_override(&inherited) };
            return;
        }

        // Keys this process now owns: the ones inherited from our own previous
        // launch plus the ones we set here. Re-published so ownership survives
        // an arbitrary number of restarts with the toggle left on.
        let mut owned: Vec<&str> = Vec::new();

        #[cfg(target_os = "windows")]
        {
            let ours = inherited.contains(&WEBVIEW2_ARGS_ENV);
            // Append rather than replace: the variable is a whole command line
            // the user may already have exported for unrelated reasons.
            let mut tokens: Vec<String> = match std::env::var(WEBVIEW2_ARGS_ENV) {
                Ok(prev) => prev.split_whitespace().map(str::to_string).collect(),
                Err(_) => Vec::new(),
            };
            let mut added = false;
            for arg in WEBVIEW2_DISABLE_GPU_ARGS {
                if !tokens.iter().any(|t| t == arg) {
                    tokens.push(arg.to_string());
                    added = true;
                }
            }
            if added {
                // SAFETY: forwarded from this function's own contract.
                unsafe { std::env::set_var(WEBVIEW2_ARGS_ENV, tokens.join(" ")) };
            }
            // Claim the variable only if the flag is there because of us. A
            // user who put `--disable-gpu` in their own command line keeps it
            // when the toggle goes off.
            if added || ours {
                owned.push(WEBVIEW2_ARGS_ENV);
            }
        }

        #[cfg(target_os = "linux")]
        {
            for key in WEBKITGTK_DISABLE_ENVS {
                // A value the user exported themselves wins — they may have set
                // it to `0` deliberately on a build where the fallback is worse.
                if !inherited.contains(&key) && std::env::var_os(key).is_some() {
                    continue;
                }
                // SAFETY: forwarded from this function's own contract.
                unsafe { std::env::set_var(key, "1") };
                owned.push(key);
            }
        }

        // SAFETY: forwarded from this function's own contract.
        unsafe {
            if owned.is_empty() {
                std::env::remove_var(RENDERING_OVERRIDE_OWNED_ENV);
            } else {
                std::env::set_var(RENDERING_OVERRIDE_OWNED_ENV, owned.join(","));
            }
        }
    }

    /// Undo the overrides listed in `inherited` — the ones a previous launch of
    /// ours injected and this process inherited across a restart. Variables the
    /// user exported are not listed and so are left alone.
    ///
    /// # Safety
    ///
    /// Same as [`apply_webview_rendering_override`]: single-threaded only.
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    unsafe fn withdraw_webview_rendering_override(inherited: &[&str]) {
        if inherited.is_empty() {
            return;
        }

        #[cfg(target_os = "windows")]
        if inherited.contains(&WEBVIEW2_ARGS_ENV) {
            // Drop only our own flags; the rest of the command line is the
            // user's and must survive.
            let remaining: Vec<String> = std::env::var(WEBVIEW2_ARGS_ENV)
                .unwrap_or_default()
                .split_whitespace()
                .filter(|t| !WEBVIEW2_DISABLE_GPU_ARGS.contains(t))
                .map(str::to_string)
                .collect();
            // SAFETY: forwarded from this function's own contract.
            unsafe {
                if remaining.is_empty() {
                    std::env::remove_var(WEBVIEW2_ARGS_ENV);
                } else {
                    std::env::set_var(WEBVIEW2_ARGS_ENV, remaining.join(" "));
                }
            }
        }

        #[cfg(target_os = "linux")]
        for key in WEBKITGTK_DISABLE_ENVS {
            if inherited.contains(&key) {
                // SAFETY: forwarded from this function's own contract.
                unsafe { std::env::remove_var(key) };
            }
        }

        // SAFETY: forwarded from this function's own contract.
        unsafe { std::env::remove_var(RENDERING_OVERRIDE_OWNED_ENV) };
    }

    pub fn run() {
        // Ahead of the logging init, which is otherwise the first statement
        // here: `init_desktop` builds a `tracing_appender::non_blocking` file
        // writer, and that spawns a worker thread. `set_var` is UB once any
        // other thread exists, so the rendering override has to run while the
        // process is still single-threaded — `main()` calls straight into
        // `run()`, making this the first thing the GUI path does. The cost is
        // that a `preferences.json` read error here has no subscriber to log
        // to; it degrades to defaults either way.
        //
        // SAFETY: single-threaded as argued above.
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        unsafe {
            apply_webview_rendering_override()
        };

        // The data directory next, for the same reason, and before the logging
        // init resolves the log directory from it — the order `codeg-server`
        // keeps. When `setup` exported it, the logs of a launch from the Start
        // menu or the Dock went to `~/.codeg/logs`, while an instance codeg
        // restarted inherited the variable and wrote beside the database (see
        // `paths::desktop_data_dir`). Written back absolutized even when
        // preset, so subprocesses inherit an absolute path (a relative one
        // would re-resolve against their own working directory) and every
        // reader of the variable sees the value the in-process resolver
        // returns.
        let context = tauri::generate_context!();
        let desktop_data_dir = paths::desktop_data_dir(
            std::env::var_os("CODEG_DATA_DIR").as_deref(),
            dirs::data_dir().as_deref(),
            &context.config().identifier,
        );
        if let Some(data_dir) = &desktop_data_dir {
            // SAFETY: single-threaded as argued above.
            unsafe { std::env::set_var("CODEG_DATA_DIR", data_dir) };
            // This process's `codeg-cli` discovery file, for everything it
            // starts, so a CLI run from one of its terminals or agents
            // connects back here — not to the debug or release desktop, or
            // the server, that shares the directory. Replaces a value
            // inherited from a runtime this one was started from.
            // SAFETY: single-threaded as argued above.
            unsafe {
                std::env::set_var(
                    crate::cli_run::discovery::ENDPOINT_FILE_ENV,
                    crate::cli_run::discovery::file_for(data_dir, std::process::id()),
                )
            };
        }

        // Install the logging subscriber next so it captures everything from
        // here on. The file appender's logs dir is resolved from env (no DB
        // needed); hold the guard for the whole process so buffered file lines
        // flush on a graceful exit.
        let _log_guard = crate::logging::init::init_desktop();

        // The upper layers' hooks into the lower ones: the personal agent's
        // for the ACP layer and the board, and the tray the personal agent's
        // menu bar draws on. Process-wide and stateless until the agent's
        // host is built, so first, before anything could call through them.
        crate::personal_agent::bridge::install_hooks();
        crate::commands::windows::install_tray_sink();

        // macOS must not pause the process every agent session runs through
        // when memory runs out (see the function).
        #[cfg(target_os = "macos")]
        process::opt_out_of_low_swap_suspension();

        // What a terminal would have: the user's PATH, and the addresses and
        // keys the agents' CLIs read from the environment.
        codeg_base::login_shell::init(&codeg_acp::sources::own::shell_names());
        process::ensure_node_in_path();
        process::ensure_user_npm_prefix_in_path();
        // This release's own `codeg-cli`, first on the PATH of everything it
        // starts and named in CODEG_CLI (`cli_run::shim`); written in setup.
        // After the PATH fixes above, which rewrite PATH.
        if let (Some(data_dir), Ok(exe)) = (&desktop_data_dir, std::env::current_exe()) {
            let local = dirs::data_local_dir().map(|d| d.join(&context.config().identifier));
            if let Some(layout) = crate::cli_run::shim::plan_desktop(data_dir, local.as_deref(), &exe)
            {
                layout.export();
                layout.remember();
            }
        }

        let builder = tauri::Builder::default();

        // The default menu minus its ⌘W "Close Window", which closed the
        // workspace whenever ⌘W was pressed inside a page (see `app_menu`).
        #[cfg(target_os = "macos")]
        let builder = builder.menu(crate::app_menu::build);

        // Must be the first plugin: it short-circuits second launches by
        // signalling the running instance and exiting before any other
        // initialization. The callback runs in the *original* process.
        //
        // Skipped in debug builds so a locally-built `cargo run` instance
        // can run alongside an installed release build of codeg during
        // development. Debug desktop builds use an isolated SQLite file, but
        // they still share other `app.codeg` data-dir artifacts with release.
        // (A debug build still names the crate, or Cargo reports the
        // dependency unused.)
        #[cfg(debug_assertions)]
        use tauri_plugin_single_instance as _;
        #[cfg(not(debug_assertions))]
        let builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            // Second launches on Windows/Linux carry `codeg://…` on argv.
            // macOS delivers the same URL via the deep-link plugin instead.
            crate::deep_link::handle_argv(app, &argv);
        }));

        builder
            // Persist every window flag EXCEPT decorations. Decorations are a
            // per-platform decision made by `apply_platform_window_style`
            // (undecorated on Windows/Linux so the app draws its own chrome),
            // not a user preference. Restoring a stale `decorated: true` saved
            // by an older build would call `set_decorations(true)` after the
            // window is built and re-add the native title bar on top of the
            // app's own toolbar — the Linux "double title bar".
            //
            // Computer use's strip and action marker are placed by codeg each
            // time they are made and must never come back where (or as
            // visible as) a previous run left them.
            //
            // The desktop pet and its session panel also own their own
            // geometry: `pet` derives its logical size strictly from
            // `pet.config.scale` (192×208 × scale) and persists its own
            // position in SQLite; `pet-panel` anchors to `pet` and resizes to
            // its live content. Letting `tauri-plugin-window-state` restore
            // saved physical pixels onto a window built on a different-DPI
            // primary display halves or doubles `pet` (e.g. 144×157 saved on a
            // 1× external display becomes 72×79 logical on a 2× Retina primary)
            // and overrides scale changes.
            .plugin(
                tauri_plugin_window_state::Builder::new()
                    .with_state_flags(
                        tauri_plugin_window_state::StateFlags::all()
                            & !tauri_plugin_window_state::StateFlags::DECORATIONS,
                    )
                    .with_denylist(&[
                        crate::computer::indicator::INDICATOR_LABEL,
                        crate::computer::marker::MARKER_LABEL,
                        windows::PET_WINDOW_LABEL,
                        windows::PET_PANEL_LABEL,
                    ])
                    .build(),
            )
            .plugin(tauri_plugin_deep_link::init())
            .plugin(tauri_plugin_opener::init())
            .plugin(tauri_plugin_dialog::init())
            .plugin(tauri_plugin_updater::Builder::new().build())
            .plugin(tauri_plugin_process::init())
            .plugin(tauri_plugin_notification::init())
            // Computer use's stop shortcut. Registered from Rust alone; no
            // webview is granted the plugin's commands.
            .plugin(tauri_plugin_global_shortcut::Builder::new().build())
            // No webview navigates to the iframe panels' resource listener
            // (extensions plan §8.4 "导航守卫").
            .plugin(crate::extensions::frame::listener::navigation_guard())
            // "Launch at login". LaunchAgent rather than AppleScript on macOS:
            // writing `~/Library/LaunchAgents/codeg.plist` needs no Automation
            // consent prompt, where scripting System Events does. No extra
            // startup args — an auto-started codeg is the same app the user
            // would have launched by hand.
            //
            // With one difference on macOS: a codeg started at login is the
            // LaunchAgent job's own process, so when it exits, launchd kills
            // whatever is still in its process group. Anything that has to
            // outlive it must leave the group first; see `relaunch` for the
            // relauncher behind every restart.
            //
            // Nothing rewrites the registration at startup, deliberately. The
            // entry records an absolute path that no backend re-validates, so a
            // refresh would repair a moved app — but `is_enabled()` only knows
            // whether the *file* is there, and the desktop environments disable
            // an entry in place: GNOME sets `X-GNOME-Autostart-enabled=false`
            // inside the .desktop file the plugin would overwrite from a fixed
            // template. Refreshing would therefore silently undo a disable the
            // user made outside codeg. Re-toggling the setting rewrites the
            // path, which is the same repair with consent attached.
            //
            // Two accepted defects live in `auto-launch`, which this plugin
            // wraps, and are still there in 0.6.0 — the line the plugin has
            // required since 2.7 — so there is no version to upgrade to:
            //   * Windows writes the Run value as `{app_path} {args}` with the
            //     path unquoted. Per-user installs land under
            //     `C:\Users\<name>\AppData\Local\codeg\`, so a username with a
            //     space produces the classic unquoted-path value. Windows'
            //     successive-prefix parsing still resolves it; the residual
            //     risk is the usual hijack, which already requires the attacker
            //     to be able to write `C:\Users\<first>.exe`.
            //   * macOS builds the plist with a bare `<string>{path}</string>`
            //     and no XML escaping, so an install path containing `&`, `<`
            //     or `>` yields a malformed plist and autostart silently fails.
            .plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                None,
            ))
            .manage(ConnectionManager::new())
            .manage(crate::browser::BrowserRegistry::default())
            .manage(crate::browser::egress::EgressRegistry::default())
            .manage(crate::browser::BrowserDownloads::default())
            .manage(crate::browser::DocGuests::default())
            .manage(crate::browser::confirm::EvalConsent::new())
            .manage(crate::browser::open_request::OpenRequests::new())
            .manage(crate::browser::policy::BrowserPolicy::load())
            .manage(TerminalManager::new())
            .manage(ChatChannelManager::new())
            .manage(windows::SettingsWindowState::new())
            .manage(windows::CommitWindowState::new())
            .manage(windows::MergeWindowState::new())
            .manage(windows::AuxWindowState::new())
            .manage(workspace_windows::WorkspaceWindowSession::new())
            .manage(web::WebServerState::new())
            // Remote-workspace IPC proxy. Routes HTTP / WS for windows
            // opened against a remote codeg-server through Rust so we
            // bypass webview mixed-content blocking and can centrally
            // manage per-window subscriptions.
            .manage(std::sync::Arc::new(
                crate::commands::remote_proxy::RemoteProxyState::new(),
            ))
            .manage(std::sync::Arc::new(
                crate::workspace_transfer::WorkspaceTransferManager::new_from_env(),
            ))
            .manage(std::sync::Arc::new(
                web::event_bridge::WebEventBroadcaster::new(),
            ))
            // In-process ACP event bus — typed `Arc<EventEnvelope>` delivery
            // to lifecycle / pet / chat-channel subscribers. Distinct from
            // the JSON-shape `WebEventBroadcaster` above. The metrics handle
            // lives inside the bus so the `/debug/event_metrics` endpoint
            // and shutdown logs can read it.
            .manage({
                let metrics =
                    std::sync::Arc::new(crate::acp::EventBusMetrics::default());
                std::sync::Arc::new(crate::acp::InternalEventBus::new(metrics))
            })
            .manage(crate::pet_state_mapper::new_pet_state_handle())
            // Source of truth for an in-flight app self-update. Shared with the
            // embedded web server's AppState so HTTP and webview clients see the
            // same download progress; lets the upgrade UI survive navigation.
            .manage(crate::update::new_update_state_handle())
            .setup(|app| {
                // Retain the one `AppHandle` this process will ever clone for
                // event emission, right here on the main thread, before any
                // worker that emits is spawned. Every `EventEmitter::Tauri`
                // afterwards just clones an atomic `Arc`.
                //
                // This is a correctness requirement, not an optimisation:
                // `AppHandle::clone`/`drop` reach `tao`'s non-atomic
                // `Rc<EventLoopRunner>`, so letting the ACP connection threads
                // do it races the event loop and aborts the process with
                // `0xC0000374`. See `web::event_bridge::EventEmitter`.
                web::event_bridge::install_tauri_app_handle(app.handle());

                let app_data_dir = app.path().app_data_dir()?;

                // Unify the data root across every consumer:
                //   * SQLite database (initialised below)
                //   * `paths::codeg_uploads_root` / `codeg_pets_root`
                //   * `AppState.data_dir` and every desktop command
                //     that injects a git credential helper / askpass
                //     into a subprocess (terminal, ACP, folder ops)
                //
                // The contract is "one effective root, end of story."
                // `paths::resolve_effective_data_dir` is the single
                // source of truth; every desktop call site that
                // historically read `app.path().app_data_dir()` and
                // passed it to a credential helper has been migrated
                // to the same helper so a pre-set `CODEG_DATA_DIR` is
                // honored end-to-end.
                //
                // `run()` exported the effective root as `CODEG_DATA_DIR`
                // before the logging init (see `paths::desktop_data_dir`),
                // so this resolves to it; nothing writes the variable after
                // that. The derivation `run()` falls back to is Tauri's own
                // — the platform data directory joined with the identifier —
                // checked here on the raw values, since the exported root
                // would only echo itself back: were the two ever to part, a
                // plain launch would open a database Tauri's directory does
                // not hold.
                let effective_data_dir = paths::resolve_effective_data_dir(&app_data_dir);
                let derived_data_dir = paths::desktop_data_dir(
                    None,
                    dirs::data_dir().as_deref(),
                    &app.config().identifier,
                );
                if derived_data_dir.as_deref()
                    != Some(git_credential::absolutize(&app_data_dir).as_path())
                {
                    tracing::warn!(
                        "[paths][WARN] the data directory derived at startup ({:?}) differs from Tauri's app_data_dir ({}); the database follows {}",
                        derived_data_dir,
                        app_data_dir.display(),
                        effective_data_dir.display()
                    );
                }

                // `CODEG_HOME` overrides `CODEG_DATA_DIR` inside
                // `paths::codeg_uploads_root` / `codeg_pets_root` for
                // backwards-compatibility with the legacy `~/.codeg/`
                // layout. If both are set and point at different roots,
                // uploads/pets land on `CODEG_HOME` while the database
                // lands on `CODEG_DATA_DIR` — a silent split. The
                // backup story here is "loud warning, no automatic
                // override": the operator likely meant one of them, but
                // we don't know which.
                if let Some(home) = std::env::var_os("CODEG_HOME").filter(|s| !s.is_empty()) {
                    let home_path = git_credential::absolutize(std::path::Path::new(&home));
                    if home_path != effective_data_dir {
                        tracing::warn!(
                            "[paths][WARN] CODEG_HOME ({}) and CODEG_DATA_DIR ({}) point at different roots. \
                             Uploads/pets follow CODEG_HOME; the database follows CODEG_DATA_DIR. \
                             Unset one or align them to avoid split state.",
                            home_path.display(),
                            effective_data_dir.display()
                        );
                    }
                }

                // Before the database (see `runtime_lock`): shared with any
                // other runtime of this data directory, never with a private
                // `codeg-cli --standalone` server that has it alone. The
                // window does not wait for that one: it says so and leaves.
                // First, whether anyone is there at all (used further down).
                let alone_since = crate::runtime_lock::alone_since(&effective_data_dir);
                let refused = match crate::runtime_lock::shared_for_window(&effective_data_dir) {
                    Ok(Some(lock)) => {
                        app.manage(HeldRuntimeLock(lock));
                        None
                    }
                    Ok(None) => Some(format!(
                        "{} is in use by a `codeg-cli --standalone` server. Open Codeg again \
                         once that command has finished.",
                        effective_data_dir.display()
                    )),
                    Err(e) if crate::runtime_lock::locking_unsupported(&e) => {
                        tracing::warn!(
                            "[startup] {} cannot lock files ({e}); going on without, so a \
                             `codeg-cli --standalone` there would not see this window",
                            effective_data_dir.display()
                        );
                        None
                    }
                    // Not run unlocked: a private server could be using it.
                    Err(e) => Some(format!(
                        "Codeg cannot lock its data directory {}: {e}",
                        effective_data_dir.display()
                    )),
                };
                if let Some(message) = refused {
                    crate::startup_error::show_and_quit(app.handle(), message);
                    return Ok(());
                }

                // Which of the runtimes here this is: what one runs, the others
                // leave to it (mirrored in `bin/codeg_server.rs`).
                if let Err(e) = crate::runtimes::start(&effective_data_dir) {
                    tracing::warn!("[startup] this runtime has no lock of its own: {e}");
                }

                let app_version = env!("CARGO_PKG_VERSION");
                let database = match tauri::async_runtime::block_on(db::init_database(
                    &effective_data_dir,
                    app_version,
                )) {
                    Ok(database) => database,
                    // Said, not returned: an error out of setup ends the
                    // process with nothing on screen.
                    Err(e) => {
                        let db_path = effective_data_dir.join(db::database_file_name());
                        tracing::error!(
                            "[startup] cannot open the database {}: {e}",
                            db_path.display()
                        );
                        crate::startup_error::show_and_quit(
                            app.handle(),
                            crate::startup_error::database_message(
                                &e,
                                &db_path,
                                crate::logging::panic_hook::log_file_dir(),
                            ),
                        );
                        return Ok(());
                    }
                };
                tauri::async_runtime::block_on(async {
                    crate::native_cutover::run(&database.conn).await;
                    crate::source_conversion::run(&database.conn, &effective_data_dir).await;
                });
                app.manage(database);

                // Where each account keeps its history (mirrored in
                // `bin/codeg_server.rs`): before anything reads a conversation.
                crate::commands::conversations::install_history_source(std::sync::Arc::new(
                    crate::commands::history_transcript::StoredSegments::new(
                        effective_data_dir.clone(),
                    ),
                ));

                // Broadcast every turn's end, so each client sees the
                // conversation turn unread. As soon as there is a database:
                // before anything that can end a turn starts (the chat
                // channels, the relay, the extension host, the web service).
                crate::commands::conversations::install_turn_end_broadcast(
                    web::event_bridge::EventEmitter::from_app(app.handle()),
                    app.state::<db::AppDatabase>().conn.clone(),
                );
                // A switch to another agent that a crash cut off, before the
                // turns it cut off: the conversation's agent is told by it
                // (mirrored in `bin/codeg_server.rs`).
                tauri::async_runtime::block_on(crate::moves::recover_agent_switches(
                    &app.state::<db::AppDatabase>().conn,
                    alone_since,
                ));
                // What a crash left running, isn't (mirrored in
                // `bin/codeg_server.rs`).
                tauri::async_runtime::block_on(crate::commands::conversations::repair_left_running(
                    &web::event_bridge::EventEmitter::from_app(app.handle()),
                    &app.state::<db::AppDatabase>().conn,
                    alone_since,
                ));
                // What the run before says of it is read next (mirrored in
                // `bin/codeg_server.rs`).
                tauri::async_runtime::block_on(codeg_acp::sources::after_restart::begin(
                    &app.state::<ConnectionManager>(),
                    &app.state::<db::AppDatabase>().conn,
                    alone_since,
                ));

                // "Experimental: Extensions", read once (mirrored in
                // `bin/codeg_server.rs`): before anything that asks it — the
                // web service and the extension host below — and moved only by
                // `set_experimental_feature` from here on.
                let extensions_switch = tauri::async_runtime::block_on(
                    crate::commands::experimental::ExtensionsSwitch::load(
                        &app.state::<db::AppDatabase>().conn,
                    ),
                );
                app.manage(extensions_switch.clone());

                // The extension system (mirrored in `bin/codeg_server.rs`),
                // dormant while the switch is off. Built before anything that
                // could launch an agent or answer a command, so its bridges into
                // the lower crates are in place first; started further down,
                // once the rest is up. Construction starts nothing.
                let extension_host = crate::extensions::ExtensionHost::new(
                    crate::extensions::HostServices::new(
                        &app.state::<db::AppDatabase>(),
                        crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                        app.state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                            .inner()
                            .clone(),
                        &app.state::<ConnectionManager>(),
                        &app.state::<ChatChannelManager>(),
                        &app.state::<TerminalManager>(),
                        effective_data_dir.clone(),
                    ),
                    extensions_switch.clone(),
                );
                // IM channel sessions are under the channel's own permission
                // policy (plan deltas D11).
                extension_host.install_process_bridges(Some(
                    app.state::<ChatChannelManager>().explicit_permission_policy(),
                ));
                app.manage(extension_host.clone());

                // Agent sign-in flows (task B8), shared by the webview's
                // commands and the web service (`web::runtime`).
                app.manage(std::sync::Arc::new(crate::agent_auth::SignInService::new(
                    db::AppDatabase {
                        conn: app.state::<db::AppDatabase>().conn.clone(),
                    },
                    effective_data_dir.clone(),
                    app.state::<TerminalManager>().clone_ref(),
                    web::event_bridge::EventEmitter::from_app(app.handle()),
                )));

                // The `codeg-cli` startup put first on PATH (`cli_run::shim`),
                // written off the way of the window.
                if let Some(layout) = crate::cli_run::shim::layout() {
                    std::thread::spawn(move || {
                        if let Err(e) = layout.write() {
                            tracing::warn!("[cli] this app's own codeg-cli: {e}");
                        }
                    });
                }

                // Restore and apply saved system proxy settings before any network operation.
                let db = app.state::<db::AppDatabase>();
                tauri::async_runtime::block_on(network::proxy::init_proxy_from_db(&db.conn));
                // The usage-limit switches hold from the first session on.
                tauri::async_runtime::block_on(crate::usage_limits::service::init(&db.conn));

                // Agent readiness (mirrored in `bin/codeg_server.rs`): the
                // compatibility manifest is read from its cache once and
                // fetched again in the background; the first readiness pass
                // runs in the background too. Inside the runtime: both spawn.
                let compat_manifest = crate::readiness::load_compat_manifest(&effective_data_dir);
                let runtime_store = crate::drivers::runtime::open_store(&effective_data_dir);
                let readiness = crate::readiness::ReadinessService::production(
                    &db,
                    &effective_data_dir,
                    crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                    app.state::<TerminalManager>().clone_ref(),
                    &compat_manifest,
                    runtime_store.clone(),
                );
                tauri::async_runtime::block_on(async {
                    // The agents with a native driver run on it.
                    crate::drivers::startup::install(crate::drivers::startup::Startup {
                        db: &db,
                        data_dir: effective_data_dir.clone(),
                        emitter: crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                        store: runtime_store,
                        manifest: &compat_manifest,
                        readiness: &readiness,
                        sign_in: &app.state::<std::sync::Arc<crate::agent_auth::SignInService>>(),
                        manager: app.state::<ConnectionManager>().clone_ref(),
                    });
                    crate::readiness::start(&readiness, &compat_manifest, || {
                        crate::update::version::manifest_client().unwrap_or_default()
                    });
                });
                app.manage(readiness);
                app.manage(compat_manifest);

                // Logging phase 2/3: override the default level from the
                // persisted `logging.level` now that the DB is open, then wire
                // the emitter so the Logs viewer's live tail (`logs://appended`)
                // starts flowing.
                tauri::async_runtime::block_on(crate::logging::init::apply_persisted_level(
                    &db.conn,
                ));
                crate::logging::attach_event_emitter(
                    crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                );

                // Load saved appearance settings before any window is created.
                tauri::async_runtime::block_on(windows::load_saved_zoom(&db.conn));
                tauri::async_runtime::block_on(windows::load_saved_appearance_mode(&db.conn));

                // System tray: required for the WeChat-style hide-on-close
                // flow on Windows/Linux (no built-in dock to bring the
                // workspace back). Locale comes from the persisted language
                // settings; system mode falls back to English here, which
                // the user can fix by switching to manual mode.
                let tray_locale = tauri::async_runtime::block_on(
                    crate::commands::system_settings::load_system_language_settings(&db.conn),
                )
                .map(|settings| settings.language)
                .unwrap_or_default();
                if let Err(err) = windows::install_tray_icon(app.handle(), tray_locale) {
                    tracing::error!("[Tray] failed to install tray icon: {err}");
                }

                // Sweep stale ACP binary cache trash (rename-aside fallback
                // artifacts). Detached OS thread: cannot block startup, panics
                // are caught and dropped, errors are silenced, no subprocesses
                // spawned. Anything still locked is left for next startup.
                std::thread::spawn(|| {
                    let _ = std::panic::catch_unwind(|| {
                        crate::acp::binary_cache::migrate_legacy_root();
                        crate::sweep_acp_binary_trash();
                        crate::sweep_acp_scratch_dirs();
                    });
                });

                // Reclaim scratch directories this process loses track of
                // mid-session. Its own timer on purpose: the ACP idle sweep is
                // not spawned at all when `CODEG_ACP_IDLE_TIMEOUT_SECS=0`, and
                // turning off idle disconnects must not also turn off disk
                // reclamation on a machine leaking gigabytes per launch.
                tauri::async_runtime::spawn(crate::scratch_sweep_task());

                // The skills engine's startup work in the central store
                // (`~/.codeg/skills/`): finish what a crash left half-moved,
                // move older backups aside, extract the bundled Experts and
                // Science skills, reconcile the link record — each step under
                // the skills lock. Runs in the background and does not block
                // startup; failures are logged but non-fatal.
                {
                    let emitter =
                        crate::web::event_bridge::EventEmitter::from_app(app.handle());
                    tauri::async_runtime::spawn(crate::skills::startup::run(emitter));
                }

                // Push the persisted terminal settings into their live
                // runtimes BEFORE any background task that can spawn an agent
                // (the chat-channel dispatcher below is one). For the shell
                // handle a late seed would only ever be a narrow race, since
                // it is read at terminal-create time; the command-color flag
                // is read while BUILDING a launch's env, so a late seed there
                // would silently hand the first agent of the run the wrong
                // one. "Seeded before anything can connect" covers both, and
                // matches server startup, which seeds before it binds.
                {
                    let db_for_shell = app.state::<db::AppDatabase>().conn.clone();
                    let shell_config = app.state::<ConnectionManager>().terminal_shell_config();
                    tauri::async_runtime::block_on(async move {
                        crate::commands::system_settings::apply_persisted_terminal_settings(
                            &db_for_shell,
                            &shell_config,
                        )
                        .await;
                    });
                }

                // Seed the close-behavior atomic. `CloseRequested` is a
                // synchronous callback that reads the cache, not the database,
                // so an unseeded cache would serve "ask" to a user who pinned
                // a choice months ago. Blocking here keeps that impossible
                // even for a close in the first moments after launch.
                {
                    let db_for_close = app.state::<db::AppDatabase>().conn.clone();
                    tauri::async_runtime::block_on(async move {
                        crate::commands::system_settings::apply_persisted_close_behavior(
                            &db_for_close,
                        )
                        .await;
                    });
                }

                // Start the config-sync uploader. Background and detached:
                // it sleeps a minute before its first hash compare, reads its
                // settings every tick (so toggling sync in the UI takes effect
                // without a restart), and does nothing at all until the user
                // configures a WebDAV endpoint.
                {
                    let db_for_sync = app.state::<db::AppDatabase>().conn.clone();
                    let emitter = std::sync::Arc::new(web::event_bridge::EventEmitter::from_app(
                        app.handle(),
                    ));
                    tauri::async_runtime::spawn(async move {
                        crate::commands::config_sync::auto_sync::run_auto_sync_loop(
                            db_for_sync,
                            emitter,
                            env!("CARGO_PKG_VERSION").to_string(),
                        )
                        .await;
                    });
                }

                // Keeps the Codex model lists codeg published current (a provider
                // list past its age, a codex upgraded outside codeg) and clears
                // what a release left behind. One per process; mirrored in
                // `bin/codeg_server.rs`.
                if let Some(scheduler) = crate::acp::codex_catalog_refresh::build(
                    web::event_bridge::EventEmitter::from_app(app.handle()),
                    db::AppDatabase {
                        conn: app.state::<db::AppDatabase>().conn.clone(),
                    },
                    effective_data_dir.clone(),
                ) {
                    tauri::async_runtime::spawn(crate::acp::codex_catalog_refresh::run(scheduler));
                }

                // The Harness update check: asks SpaceRing daily what became of
                // the items installed from Harness, keeps the answer in the
                // cache and announces changes; it only tells, except that it
                // switches off a plugin's autorun parts SRN no longer vouches
                // for. Under CODEG_HARNESS=off it asks SRN nothing and only
                // runs the self-installed extensions' checks. One per process;
                // mirrored in `bin/codeg_server.rs`.
                if let Some(checker) = crate::harness::updates::build(
                    &effective_data_dir,
                    web::event_bridge::EventEmitter::from_app(app.handle()),
                    &app.state::<db::AppDatabase>(),
                ) {
                    tauri::async_runtime::spawn(crate::harness::updates::run(checker));
                }

                // The SRN account: read the sign-in from the keychain, then
                // check it online. Background, non-blocking; desktop only.
                crate::srn::desktop::start(app.handle());

                // Relay access: connects to the relays when it is switched on.
                // After the SRN account above, whose changes it follows.
                crate::relay::start_desktop(app.handle());

                // Label worktree folders registered before aliases were seeded at
                // creation with the branch they have checked out, so the sidebar
                // names them by branch rather than by their (long, derived)
                // directory. Background, non-blocking; changed folders are
                // broadcast, so a client that already fetched its folder list
                // still picks them up.
                {
                    let db = db::AppDatabase {
                        conn: app.state::<db::AppDatabase>().conn.clone(),
                    };
                    let emitter = web::event_bridge::EventEmitter::from_app(app.handle());
                    tauri::async_runtime::spawn(async move {
                        let n =
                            crate::commands::folders::backfill_worktree_folder_aliases(&emitter, &db)
                                .await;
                        if n > 0 {
                            tracing::info!("[folders] labeled {n} worktree folder(s) by branch");
                        }
                    });
                }

                // Hand the chat-channel manager to the connection manager
                // BEFORE the chat background tasks below start accepting
                // messages: a `/new` that lands first would write its live ACP
                // title against an `install_chat_channel` that hasn't happened
                // yet, and skip the topic rename for good (the later
                // reconciliation passes only sync titles their own conditional
                // UPDATE wrote, and this one already converged).
                {
                    let cm = app.state::<ConnectionManager>();
                    let ccm = app.state::<ChatChannelManager>();
                    cm.install_chat_channel(ccm.clone_ref());
                }

                // Start chat channel background tasks
                {
                    let ccm = app.state::<ChatChannelManager>();
                    let broadcaster =
                        app.state::<std::sync::Arc<web::event_bridge::WebEventBroadcaster>>();
                    let db_conn = app.state::<db::AppDatabase>().conn.clone();
                    let data_dir = effective_data_dir.clone();
                    let ccm_ref = ccm.clone_ref();
                    let br = broadcaster.inner().clone();
                    let bus = app
                        .state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                        .inner()
                        .clone();
                    let cm = app.state::<ConnectionManager>().clone_ref();
                    let emitter = web::event_bridge::EventEmitter::from_app(app.handle());
                    tauri::async_runtime::spawn(async move {
                        ccm_ref
                            .start_background(br, bus, db_conn, data_dir, cm, emitter)
                            .await;
                    });
                }

                // Spawn the desktop pet state mapper: subscribes to ACP events
                // (typed envelopes via the in-process bus) AND folder/app
                // side-channel notifications (JSON via the broadcaster), and
                // emits `pet://state` whenever the aggregated pet state
                // changes. The renderer in the floating pet window listens
                // for these events to drive its sprite animation row.
                {
                    let bus = app
                        .state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                        .inner()
                        .clone();
                    let broadcaster = app
                        .state::<std::sync::Arc<web::event_bridge::WebEventBroadcaster>>()
                        .inner()
                        .clone();
                    let emitter = web::event_bridge::EventEmitter::from_app(app.handle());
                    let pet_state_handle = app
                        .state::<crate::pet_state_mapper::PetStateHandle>()
                        .inner()
                        .clone();
                    tauri::async_runtime::spawn(
                        crate::pet_state_mapper::pet_state_subscriber_task(
                            bus,
                            broadcaster,
                            emitter,
                            pet_state_handle,
                        ),
                    );
                }

                // Spawn the pet panel active-session aggregator: rebuilds the
                // `PetSessionsPayload` (running/waiting/error counts + per-
                // session rows with titles and pending permissions) on ACP
                // lifecycle events and emits `pet://sessions` for the sprite
                // badge + panel window. Shares the same buses as the ambient
                // mapper but is kept separate so the DB-free ambient task stays
                // simple; desktop-only (server mode has no pet window).
                {
                    let bus = app
                        .state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                        .inner()
                        .clone();
                    let broadcaster = app
                        .state::<std::sync::Arc<web::event_bridge::WebEventBroadcaster>>()
                        .inner()
                        .clone();
                    let emitter = web::event_bridge::EventEmitter::from_app(app.handle());
                    let manager = app.state::<ConnectionManager>().inner().clone_ref();
                    let db_conn = app.state::<db::AppDatabase>().conn.clone();
                    tauri::async_runtime::spawn(
                        crate::pet_sessions::pet_sessions_subscriber_task(
                            bus,
                            broadcaster,
                            emitter,
                            manager,
                            db_conn,
                        ),
                    );
                }

                // The inbox's aggregator (`inbox://changed`), for every
                // client's phone UI — a browser on the desktop's web service
                // too.
                {
                    let bus = app
                        .state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                        .inner()
                        .clone();
                    let broadcaster = app
                        .state::<std::sync::Arc<web::event_bridge::WebEventBroadcaster>>()
                        .inner()
                        .clone();
                    let emitter = web::event_bridge::EventEmitter::from_app(app.handle());
                    let manager = app.state::<ConnectionManager>().inner().clone_ref();
                    let db_conn = app.state::<db::AppDatabase>().conn.clone();
                    tauri::async_runtime::spawn(crate::inbox_sessions::inbox_subscriber_task(
                        bus,
                        broadcaster,
                        emitter,
                        manager,
                        db_conn,
                    ));
                }

                // The agents that agents start (`acp::collab`), and the listener
                // codeg-mcp's calls come in by. Built from the managed
                // ConnectionManager + DB, and managed alongside the existing
                // per-resource states so commands (Tauri + web) can resolve
                // them by type. MUST run before the LifecycleSubscriber spawn
                // below, which tells the engine how each turn ended.
                {
                    let cm_state = app.state::<ConnectionManager>();
                    let db_conn = app.state::<db::AppDatabase>().conn.clone();
                    crate::personal_agent::host::pin_data_dir(effective_data_dir.clone());
                    let crate::app_state::CollabStack {
                        collab,
                        assistants,
                        tokens,
                        socket_path,
                        feedback: feedback_config,
                        question: question_config,
                        session_info: session_info_config,
                        chat_authoring: chat_authoring_config,
                        browser_tools: browser_tools_config,
                        computer_tools: computer_tools_config,
                    } = crate::app_state::build_collab_stack(
                        &cm_state,
                        db_conn.clone(),
                        effective_data_dir.clone(),
                        crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                    );
                    app.manage(collab.clone());
                    app.manage(tokens.clone());
                    app.manage(feedback_config.clone());
                    app.manage(question_config.clone());
                    app.manage(session_info_config.clone());
                    app.manage(chat_authoring_config.clone());
                    app.manage(browser_tools_config.clone());
                    // The desktop app always serves computer use (its service
                    // starts below): said now, before any session could be
                    // started and ask whether to offer the tools.
                    computer_tools_config.mark_served();
                    app.manage(computer_tools_config.clone());
                    app.manage(crate::commands::delegation::DelegationSocketPath(
                        socket_path.clone(),
                    ));

                    // Push persisted settings into the engine + feedback + question
                    // + session-info config before listener accept.
                    let collab_for_init = collab.clone();
                    let db_for_init = db_conn.clone();
                    let feedback_for_init = feedback_config.clone();
                    let question_for_init = question_config.clone();
                    let session_info_for_init = session_info_config.clone();
                    let chat_authoring_for_init = chat_authoring_config.clone();
                    let browser_tools_for_init = browser_tools_config.clone();
                    let computer_tools_for_init = computer_tools_config.clone();
                    tauri::async_runtime::block_on(async move {
                        delegation_commands::apply_persisted_config(
                            &db_for_init,
                            &collab_for_init,
                        )
                        .await;
                        crate::commands::feedback::apply_persisted_feedback_config(
                            &db_for_init,
                            &feedback_for_init,
                        )
                        .await;
                        crate::commands::question::apply_persisted_question_config(
                            &db_for_init,
                            &question_for_init,
                        )
                        .await;
                        crate::commands::session_info::apply_persisted_session_info_config(
                            &db_for_init,
                            &session_info_for_init,
                        )
                        .await;
                        crate::commands::chat_authoring::apply_persisted_chat_authoring_config(
                            &db_for_init,
                            &chat_authoring_for_init,
                        )
                        .await;
                        crate::commands::browser_tools::apply_persisted_browser_tools_config(
                            &db_for_init,
                            &browser_tools_for_init,
                        )
                        .await;
                        crate::commands::computer_tools::apply_persisted_computer_tools_config(
                            &db_for_init,
                            &computer_tools_for_init,
                        )
                        .await;
                        // The generative-UI skill's central copy, and the move
                        // from 0.35.0's `json-render`: here, before any command
                        // runs, so the move can never undo a change made on
                        // the settings page.
                        crate::commands::generative_ui::install_generative_ui_skill(
                            &db_for_init,
                        )
                        .await;
                    });

                    // Computer use: the helper, the window table, and the two
                    // background duties (end every grant when the group is
                    // switched off; end grants that go unused). Started after
                    // the persisted settings are applied, so the watcher's
                    // first view of the switch is the stored one.
                    let computer_service = crate::commands::computer::ComputerService::start(
                        crate::commands::computer::ComputerHost::Desktop(app.handle().clone()),
                        computer_tools_config.clone(),
                    );
                    app.manage(computer_service.clone());

                    let listener = crate::acp::delegation::listener::DelegationListener::new(
                        collab,
                        assistants,
                        tokens,
                        std::sync::Arc::new(
                            crate::acp::manager::ConnectionManagerParentLookup {
                                manager: std::sync::Arc::new(cm_state.clone_ref()),
                            },
                        ),
                        std::sync::Arc::new(
                            crate::acp::manager::ConnectionManagerFeedbackLookup {
                                manager: std::sync::Arc::new(cm_state.clone_ref()),
                            },
                        ),
                        std::sync::Arc::new(
                            crate::acp::manager::ConnectionManagerQuestionLookup {
                                manager: std::sync::Arc::new(cm_state.clone_ref()),
                            },
                        ),
                        std::sync::Arc::new(
                            crate::commands::session_info::DbSessionInfoLookup::new(
                                std::sync::Arc::new(db::AppDatabase {
                                    conn: db_conn.clone(),
                                }),
                            ),
                        ),
                        std::sync::Arc::new(crate::work_task::EngineWorkTaskTools),
                        std::sync::Arc::new(
                            crate::commands::chat_authoring::DbChatAuthoring::new(
                                std::sync::Arc::new(db::AppDatabase {
                                    conn: db_conn.clone(),
                                }),
                                crate::web::event_bridge::EventEmitter::from_app(
                                    app.handle(),
                                ),
                                chat_authoring_config.clone(),
                            ),
                        ),
                        std::sync::Arc::new(
                            crate::commands::browser::McpBrowserTools::new(
                                app.handle().clone(),
                                browser_tools_config.clone(),
                            ),
                        ),
                        std::sync::Arc::new(crate::commands::computer::McpComputerTools::new(
                            computer_service,
                        )),
                        std::sync::Arc::new(
                            crate::acp::result_tool::ConnectionManagerResultLookup {
                                manager: std::sync::Arc::new(cm_state.clone_ref()),
                            },
                        ),
                    );
                    // Bind through the service handle rather than a bare
                    // `listener.run` spawn: it keeps the bind error and the
                    // accept-loop handle around, which is what lets the
                    // workspace status indicator report why the broker socket
                    // is down and rebind it without an app restart.
                    let service = crate::acp::delegation::service::DelegationService::new(
                        listener,
                        socket_path,
                    );
                    crate::acp::delegation::service::install(service.clone());
                    tauri::async_runtime::spawn(async move {
                        if let Err(e) = service.start().await {
                            tracing::error!("[delegation] listener failed to start: {e}");
                        }
                    });
                }

                // Spawn the LifecycleSubscriber: persists cross-connection DB state
                // (currently `external_id` on conversation rows when SessionStarted fires)
                // off the emit hot path. `subscribe()` runs synchronously inside
                // `lifecycle_subscriber_task` before the future is returned, so the
                // subscribe-before-spawn invariant holds. The setup callback runs
                // outside any tokio runtime, so we use `tauri::async_runtime::spawn`.
                {
                    let db_conn = app.state::<db::AppDatabase>().conn.clone();
                    let cm = app.state::<ConnectionManager>().clone_ref();
                    let bus = app
                        .state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                        .inner()
                        .clone();
                    tauri::async_runtime::spawn(crate::acp::lifecycle_subscriber_task(
                        db_conn,
                        cm,
                        bus,
                    ));
                }

                // Voice input, for the windows' commands and the web service
                // started below alike.
                {
                    let voice = crate::voice::VoiceService::new(
                        app.state::<db::AppDatabase>().conn.clone(),
                        crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                    );
                    if let Ok(dir) = app.path().resource_dir() {
                        voice.set_resource_dir(dir);
                    }
                    app.manage(voice);
                }

                // Headless `codeg-cli` runs: the service and its loopback
                // access. Managed before the web service may start below,
                // which serves the same routes from this state.
                {
                    let service = crate::cli_run::service::CliRunService::new(
                        &app.state::<db::AppDatabase>(),
                        &app.state::<ConnectionManager>(),
                        crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                        app.state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                            .inner()
                            .clone(),
                        effective_data_dir.clone(),
                        crate::cli_run::wire::RuntimeKind::Desktop,
                    );
                    service.set_opener(std::sync::Arc::new(DesktopSessionOpener(
                        app.handle().clone(),
                    )));
                    let access =
                        crate::cli_run::listener::CliAccess::new(service.clone(), effective_data_dir.clone());
                    access.attach_extensions(extension_host.clone());
                    app.manage(service.clone());
                    app.manage(access.clone());
                    let db_conn = app.state::<db::AppDatabase>().conn.clone();
                    tauri::async_runtime::spawn(async move {
                        service.spawn_background();
                        access.start_if_enabled(&db_conn).await;
                    });
                }

                // Extensions start (a pending backup restore was applied before
                // the database opened): replay the cleanup log, play back stop
                // intents, activate what is enabled — nothing while the switch
                // is off. Off the way of the window; never fatal.
                {
                    let host = extension_host.clone();
                    tauri::async_runtime::spawn(async move {
                        if let Err(error) = host.start().await {
                            tracing::warn!("[extensions] startup: {error}");
                        }
                    });
                }

                match tauri::async_runtime::block_on(web::load_web_service_config(&db.conn)) {
                    Ok(config) if config.auto_start => {
                        let port = config.port.unwrap_or(web::DEFAULT_WEB_SERVICE_PORT);
                        let ws = app.state::<web::WebServerState>();
                        if let Err(err) =
                            tauri::async_runtime::block_on(web::do_start_web_server_tauri(
                                app.handle().clone(),
                                &ws,
                                config.port,
                                None,
                                config.token,
                            ))
                        {
                            tracing::error!("[WEB] auto-start failed: {err}");
                            notify_web_auto_start_failed(app.handle(), port, &err);
                        }
                    }
                    Ok(_) => {}
                    Err(err) => tracing::error!("[WEB] failed to load auto-start config: {err}"),
                }

                // Spawn the idle sweep so connections abandoned without an
                // explicit disconnect (e.g. window/tab closed without
                // teardown, panic survivors) are reaped. Override the
                // 60-second default via `CODEG_ACP_IDLE_TIMEOUT_SECS`
                // (set to `0` to disable).
                if let Some(idle_timeout) = crate::acp::idle_timeout_from_env() {
                    let cm = app.state::<ConnectionManager>().clone_ref();
                    tauri::async_runtime::spawn(crate::acp::idle_sweep_task(
                        cm,
                        idle_timeout,
                        std::time::Duration::from_secs(crate::acp::SWEEP_INTERVAL_SECS),
                    ));
                }

                // Office watch preview servers: reap dead children + ref0
                // stragglers (live previews are never swept). Override via
                // `CODEG_OFFICE_WATCH_IDLE_TIMEOUT_SECS` (`0` disables).
                if let Some(idle_timeout) = crate::office_watch::idle_timeout_from_env() {
                    tauri::async_runtime::spawn(crate::office_watch::office_watch_idle_sweep_task(
                        idle_timeout,
                        std::time::Duration::from_secs(crate::office_watch::SWEEP_INTERVAL_SECS),
                    ));
                }

                // Automation engine: drives manual + scheduled fires, settles
                // runs off the event bus, reconciles, and recovers on boot. One
                // per process; mirrored in `bin/codeg_server.rs`.
                let automations = crate::automation::build_engine(
                    crate::db::AppDatabase {
                        conn: app.state::<crate::db::AppDatabase>().conn.clone(),
                    },
                    app.state::<ConnectionManager>().clone_ref(),
                    crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                    app.state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                        .inner()
                        .clone(),
                    effective_data_dir.clone(),
                );
                if let Some(engine) = &automations {
                    codeg_acp::sources::stops::install_owners(engine.clone());
                    tauri::async_runtime::spawn(crate::automation::run_automation_engine(
                        engine.clone(),
                    ));
                }

                // Keeps the search over conversations in step with what they
                // say. In every process, unlike the engines below: each reads
                // the turns that end in it. Mirrored in `bin/codeg_server.rs`.
                tauri::async_runtime::spawn(crate::conversation_search::run(
                    crate::conversation_search::Indexer {
                        db: crate::db::AppDatabase {
                            conn: app.state::<crate::db::AppDatabase>().conn.clone(),
                        },
                        manager: app.state::<ConnectionManager>().clone_ref(),
                        emitter: crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                        bus: app
                            .state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                            .inner()
                            .clone(),
                        data_dir: effective_data_dir.clone(),
                    },
                ));

                // Work-task engine: drives the todo→…→done pipeline, settles
                // runs off the event bus, recovers merges from git truth on
                // boot. One per process; mirrored in `bin/codeg_server.rs`.
                let tasks = crate::work_task::build_task_engine(
                    crate::db::AppDatabase {
                        conn: app.state::<crate::db::AppDatabase>().conn.clone(),
                    },
                    app.state::<ConnectionManager>().clone_ref(),
                    crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                    app.state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                        .inner()
                        .clone(),
                    effective_data_dir.clone(),
                );
                let mut assistants = None;
                if let Some(engine) = &tasks {
                    codeg_acp::sources::stops::install_owners(engine.clone());
                    tauri::async_runtime::spawn(crate::work_task::run_task_engine(engine.clone()));
                    // The personal agent dispatches kanban tasks and lives
                    // next to the engine that runs them: the one process
                    // holding this data directory's task lock.
                    if let Some(host) = crate::personal_agent::host::build(
                        crate::db::AppDatabase {
                            conn: app.state::<crate::db::AppDatabase>().conn.clone(),
                        },
                        app.state::<ConnectionManager>().clone_ref(),
                        crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                        app.state::<std::sync::Arc<crate::acp::InternalEventBus>>()
                            .inner()
                            .clone(),
                        effective_data_dir.clone(),
                    ) {
                        assistants = Some(host.clone());
                        tauri::async_runtime::spawn(crate::personal_agent::host::run(host));
                    }
                    // The repository panel's auto-processing mints tasks
                    // unattended, so it runs only where the task engine does —
                    // the one process holding this data directory's task lock.
                    if let Some(processor) = crate::forge::auto::build(
                        crate::db::AppDatabase {
                            conn: app.state::<crate::db::AppDatabase>().conn.clone(),
                        },
                        crate::web::event_bridge::EventEmitter::from_app(app.handle()),
                    ) {
                        tauri::async_runtime::spawn(crate::forge::auto::run(processor));
                    }
                }

                // Conversations that wait for their connection go on, once
                // the work a restart interrupted is settled: one that goes on
                // before would be taken for part of it. Then those the restart
                // cut off, if the user wants that.
                let connections = app.state::<ConnectionManager>().clone_ref();
                let runs_tasks = tasks.is_some();
                tauri::async_runtime::spawn(async move {
                    if let Some(engine) = automations {
                        engine.booted().await;
                    }
                    if runs_tasks {
                        let within = std::time::Duration::from_secs(60);
                        crate::work_task::wait_boot_reconciled(within).await;
                    }
                    if let Some(host) = assistants {
                        host.booted().await;
                    }
                    // The runs of `codeg-cli` are over: none of their agents goes on.
                    if let Some(collab) = connections.collab() {
                        collab.end_cli_runs().await;
                    }
                    codeg_acp::sources::stops::start().await;
                    codeg_acp::sources::after_restart::start(&connections).await;
                    // And the agents that agents started, for as long as this runs.
                    if let Some(collab) = connections.collab().cloned() {
                        crate::acp::collab::live::run(collab).await;
                    }
                });

                // OS `codeg://` URLs. Register the listener after the DB is
                // live so a warm-start click can look the conversation up.
                // Cold-start URLs are also read here and baked into the main
                // window path — an event emitted before the webview subscribes
                // would be dropped, but `DeepLinkBootstrap` reads the query.
                // macOS delivers its launch URL only after this hook returns,
                // so that path lands on the listener below and is parked for
                // `take_pending_deep_link` instead.
                {
                    use tauri_plugin_deep_link::DeepLinkExt;
                    let handle = app.handle().clone();
                    let _ = app.deep_link().on_open_url(move |event| {
                        let urls: Vec<String> =
                            event.urls().iter().map(|url| url.to_string()).collect();
                        crate::deep_link::handle_raw_urls(&handle, &urls);
                    });
                    // The Linux bundler writes a `.desktop` whose `Exec` has no
                    // `%u` field code (tauri#16014), so an installed deb/rpm/
                    // AppImage is advertised as the `x-scheme-handler/codeg`
                    // owner but is launched with no argument at all. The
                    // plugin's own registration writes a handler entry that
                    // does pass `%u`; on Windows it adds the HKCU class key a
                    // portable/zip copy never gets from the installer. Debug
                    // builds are skipped so a dev run cannot steal the scheme
                    // from the installed app (same reason single-instance is
                    // release-only above).
                    #[cfg(all(not(debug_assertions), any(windows, target_os = "linux")))]
                    if let Err(e) = app.deep_link().register_all() {
                        tracing::warn!("[deep-link] scheme registration failed: {e}");
                    }
                }
                let startup_urls: Vec<String> = {
                    use tauri_plugin_deep_link::DeepLinkExt;
                    app.deep_link()
                        .get_current()
                        .ok()
                        .flatten()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|url| url.to_string())
                        .collect()
                };
                let workspace_path = tauri::async_runtime::block_on(
                    crate::deep_link::startup_workspace_path(
                        &db::AppDatabase {
                            conn: app.state::<db::AppDatabase>().conn.clone(),
                        },
                        &startup_urls,
                    ),
                );

                // Before any inspectable webview exists: web inspectors in
                // this app open in a window of their own instead of docking
                // into the window they are inspecting, which for a browser
                // tab would be the whole workspace. Here rather than at the
                // menu item that opens one, because a page can be
                // right-clicked into "Inspect Element" without going through
                // any of our code.
                #[cfg(target_os = "macos")]
                crate::browser::shim::macos::prefer_detached_inspector();

                // The workspace windows open at the last quit come back: the
                // local one (`main`) and every remote workspace window (see
                // `workspace_windows`). A `codeg://` link on the command line
                // asks for the local workspace, which then opens in front
                // whatever the last session left.
                let restore = tauri::async_runtime::block_on(workspace_windows::load_restore(
                    &db.conn,
                    startup_urls
                        .iter()
                        .any(|url| crate::deep_link::parse_deep_link(url).is_some()),
                    windows::can_hide_to_tray(),
                ));

                // `main` is always built. Workspace state (open folders, opened
                // tabs, active tab) is restored by the frontend via
                // `list_open_folder_details` / `list_opened_tabs` inside it. It
                // starts hidden only when it was hidden to the tray at quit and
                // other workspace windows are coming back in its place; the
                // tray, a `codeg://` link and the other explicit local-workspace
                // actions still bring it up, and so do the Dock and a second
                // launch once no other workspace is open or on its way back.
                if app.get_webview_window("main").is_none() {
                    let url = tauri::WebviewUrl::App(workspace_path.into());
                    let builder = tauri::WebviewWindowBuilder::new(app, "main", url)
                        .title("Codeg")
                        .inner_size(1260.0, 860.0)
                        .min_inner_size(400.0, 600.0)
                        .visible(restore.show_local());
                    let builder = windows::apply_platform_window_style(builder);
                    // The workspace title bar is taller than the shared default
                    // (it hosts the tab strips), so nudge the native macOS
                    // traffic lights down to stay vertically centred.
                    #[cfg(target_os = "macos")]
                    let builder = builder.traffic_light_position(
                        windows::workspace_window_traffic_light_position(),
                    );
                    if let Ok(w) = builder.build() {
                        windows::post_window_setup(&w);
                        // The window-state plugin shows a window it remembers as
                        // visible while the window is being built, whatever the
                        // builder asked for. That memory can be older than the
                        // list `restore` came from (it is only saved at exit).
                        if !restore.show_local() && w.is_visible().unwrap_or(false) {
                            let _ = w.hide();
                            crate::webview_visibility::sync(&w);
                        }
                    }
                }
                workspace_windows::begin_restore(app.handle(), restore);

                #[cfg(all(
                    feature = "browser-child",
                    any(target_os = "macos", target_os = "windows", target_os = "linux")
                ))]
                crate::browser::surface_child::init_main_thread();
                crate::browser::surface_window::init_main_thread();
                crate::secure_input::install_app_observer(app.handle());

                #[cfg(feature = "browser-smoke")]
                crate::browser::smoke::spawn_if_enabled(app.handle().clone());

                Ok(())
            })
            .on_menu_event(|app, event| {
                let id = event.id().as_ref().to_string();

                #[cfg(target_os = "macos")]
                if crate::app_menu::handle_event(app, &id) {
                    return;
                }

                // Tray menu items act in Rust directly: showing the
                // workspace and quitting are both pure runtime concerns
                // with no UI state to coordinate.
                if id.starts_with(windows::TRAY_MENU_ID_PREFIX) {
                    match id.as_str() {
                        windows::TRAY_MENU_ID_SHOW => windows::show_main_window(app),
                        windows::TRAY_MENU_ID_QUIT => app.exit(0),
                        windows::TRAY_MENU_ID_SETTINGS => windows::tray_open_settings(app),
                        other => {
                            if let Some(bot) = other
                                .strip_prefix(windows::TRAY_MENU_ID_BOT_PREFIX)
                                .and_then(|n| n.parse::<i32>().ok())
                            {
                                windows::tray_open_bot(app, bot);
                            }
                        }
                    }
                    return;
                }

                // Dispatch native pet context-menu actions. Items live under
                // the `pet:` id namespace; everything else (future app
                // menus) flows past untouched. We re-emit a webview event
                // rather than acting in Rust so the existing frontend
                // commands (pet_save_window_state, open_settings_window,
                // close_pet_window) stay the single source of truth — the
                // native menu is just a different *trigger*.
                if !id.starts_with(windows::PET_MENU_ID_PREFIX) {
                    return;
                }
                let payload: serde_json::Value =
                    if let Some(scale) = windows::pet_menu_scale_from_id(&id) {
                        serde_json::json!({ "type": "scale", "value": scale })
                    } else if id == windows::PET_MENU_ID_OPEN_MANAGER {
                        serde_json::json!({ "type": "open_manager" })
                    } else if id == windows::PET_MENU_ID_CLOSE {
                        serde_json::json!({ "type": "close" })
                    } else {
                        // Header / unknown — nothing to do.
                        return;
                    };
                use tauri::Emitter;
                let _ = app.emit_to("pet", "pet://menu-action", payload);
            })
            .on_window_event(|window, event| {
                let label = window.label().to_string();

                // Guard against macOS WKWebView leaking Carbon secure event
                // input on blur/close/destroy. Skip `CloseRequested` on `main`
                // while `!APP_QUITTING` because `main` intercepts close via
                // `api.prevent_close()` (hiding paths release focus right
                // before `window.hide()`, while the ask/confirm dialog must
                // keep keyboard focus).
                crate::secure_input::on_window_event(window, event);
                if matches!(event, tauri::WindowEvent::CloseRequested { .. })
                    && (label != "main" || APP_QUITTING.load(Ordering::Relaxed))
                {
                    crate::secure_input::release_window_focus(window);
                }

                // Which workspace windows are open, for the next launch to
                // reopen.
                workspace_windows::on_window_event(window, event);

                // The app back in front: the SRN account's online check, if
                // one is due (at most hourly), and what the agents were set up
                // with in a terminal meanwhile.
                if matches!(event, tauri::WindowEvent::Focused(true)) {
                    crate::srn::desktop::window_focused(window.app_handle());
                    codeg_acp::sources::own::window_focused(window.app_handle());
                }

                // A window's browser tabs die with it: child webviews are
                // destroyed by the platform, owned windows are closed here.
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    browser_commands::close_all_for_owner(window.app_handle(), &label);
                }

                if (label == "settings" || label.starts_with("remote-settings-"))
                    && matches!(
                        event,
                        tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
                    )
                {
                    let app = window.app_handle();
                    if let Some(state) = app.try_state::<windows::SettingsWindowState>() {
                        windows::restore_windows_after_settings(app, &state, &label);
                    }
                }

                if (label.starts_with("commit-") || label.starts_with("remote-commit-"))
                    && matches!(
                        event,
                        tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
                    )
                {
                    let app = window.app_handle();
                    if let Some(state) = app.try_state::<windows::CommitWindowState>() {
                        windows::restore_window_after_commit(app, &state, &label);
                    }
                }

                if (label.starts_with("merge-") || label.starts_with("remote-merge-"))
                    && matches!(
                        event,
                        tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
                    )
                {
                    let app = window.app_handle();
                    if let Some(state) = app.try_state::<windows::MergeWindowState>() {
                        windows::restore_window_after_merge(app, &state, &label);
                    }
                    if label.starts_with("merge-") {
                        let app_clone = window.app_handle().clone();
                        let label_clone = label.clone();
                        tauri::async_runtime::spawn(async move {
                            windows::cleanup_dangling_merge(&app_clone, &label_clone).await;
                        });
                    }
                }

                // Stash, push, project boot, the session importer and welcome
                // share one owner map, so this arm matches on the map instead of
                // a list of label prefixes: a window that never registered an owner
                // has none to hand back, and `main` never registers one at all.
                if matches!(
                    event,
                    tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
                ) {
                    let app = window.app_handle();
                    if let Some(state) = app.try_state::<windows::AuxWindowState>() {
                        windows::restore_window_after_aux(app, &state, &label);
                    }
                }

                // A quit persists the pet as closed itself, in `shut_down`,
                // where a spawned save would not outlive the process.
                if label == "pet"
                    && !APP_QUITTING.load(Ordering::Relaxed)
                    && matches!(
                        event,
                        tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
                    )
                {
                    if let Some(db) = window.app_handle().try_state::<db::AppDatabase>() {
                        let conn = db.conn.clone();
                        tauri::async_runtime::spawn(async move {
                            persist_pet_closed(&conn, None).await
                        });
                    }
                }

                if label == windows::PET_PANEL_LABEL
                    && matches!(event, tauri::WindowEvent::Focused(false))
                {
                    // Click-away dismiss for the session panel.
                    windows::close_pet_panel_on_blur(window.app_handle());
                }

                if label == "main" {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        // What the close button does is the user's choice
                        // (`ask` / `minimize` / `exit`), with one platform
                        // override:
                        //
                        //   * tray not usable (Linux, tray install failed):
                        //     the preference cannot apply. Letting only `main`
                        //     close would orphan the desktop pet and other
                        //     aux windows in a process with no workspace and
                        //     no way to bring it back — `pet` runs with
                        //     `skip_taskbar(true)`, and the single-instance
                        //     callback's activation can only raise windows
                        //     that still exist; nothing rebuilds a destroyed
                        //     main. So the choice folds to Exit,
                        //     rather than exiting right here: folding keeps
                        //     the running-terminal confirmation below on the
                        //     path for this platform too.
                        //
                        // A close that arrives once a quit is under way (see
                        // `shut_down`) finds APP_QUITTING set — that's the
                        // only path that should fall through to the cleanup
                        // below.
                        if !APP_QUITTING.load(Ordering::Relaxed) {
                            api.prevent_close();
                            handle_main_close_request(window, &label);
                            return;
                        }
                        let app = window.app_handle();
                        if let Some(cm) = app.try_state::<ConnectionManager>() {
                            let disconnected = tauri::async_runtime::block_on(
                                cm.disconnect_by_owner_window(&label),
                            );
                            tracing::info!(
                                "[ACP] main window closing disconnected_connections={}",
                                disconnected
                            );
                        }
                        if let Some(tm) = app.try_state::<TerminalManager>() {
                            let killed = tm.kill_by_owner_window(&label);
                            tracing::info!("[TERM] main window closing killed_terminals={}", killed);
                        }
                    }
                }
            })
            .invoke_handler(crate::invoke_handler::handler())
            .build(context)
            .expect("error while building tauri application")
            .run(|app, event| match event {
                // Some quits only ever reach `Exit`; see `shut_down`.
                tauri::RunEvent::ExitRequested { code, .. } => {
                    #[cfg(target_os = "macos")]
                    crate::relaunch::note_exit_requested(code);
                    #[cfg(not(target_os = "macos"))]
                    let _ = code;
                    shut_down(app);
                }
                tauri::RunEvent::Exit => {
                    shut_down(app);
                    // A restart on macOS goes on from here and never comes
                    // back; see `relaunch`.
                    #[cfg(target_os = "macos")]
                    crate::relaunch::relaunch_after_exit(app);
                }
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Reopen { .. } => {
                    // Every Dock click, whatever `has_visible_windows` says:
                    // it is true whenever an auxiliary window (pet, settings,
                    // commit…) is up, even with every workspace hidden or
                    // minimized. Raise the last-used local/remote workspace.
                    workspace_windows::activate_workspace(app);
                }
                _ => {}
            });
    }
}

#[cfg(feature = "tauri-runtime")]
pub use tauri_app::run;
#[cfg(feature = "tauri-runtime")]
pub(crate) use tauri_app::shut_down;
