//! Asking for Android's local network permission before a computer on the
//! LAN is contacted (`codeg_mobile_core::local_network` says why). iOS asks by
//! itself at the first connection.

use tauri::AppHandle;

/// To be called before connecting to `urls`: when any is on the phone's
/// local network and the app may not reach it (Android 17 and later), asks
/// the user (`ask`: they are adding or opening a computer, and the system
/// still lets the app ask) and waits for the answer. Refused or not, the
/// caller goes on: an address may be reached another way (a VPN), and one
/// that is not fails as `local_network`.
#[cfg(target_os = "android")]
pub(crate) async fn prepare(app: &AppHandle, urls: &[String], ask: bool) {
    use codeg_mobile_core::local_network;

    if allowed(app, false).await {
        return local_network::clear_refused();
    }
    let hosts = local_network::local_hosts(urls).await;
    if hosts.is_empty() {
        return;
    }
    if ask && ask_user(app).await {
        local_network::clear_refused();
    } else {
        local_network::set_refused(hosts);
    }
}

#[cfg(not(target_os = "android"))]
pub(crate) async fn prepare(_app: &AppHandle, _urls: &[String], _ask: bool) {}

/// [`prepare`] for the relays of a pairing link: one of the user's own may
/// be on the LAN. (Pairing says what is wrong with a link that is not one.)
pub(crate) async fn prepare_link(app: &AppHandle, link: &str) {
    if let Ok(link) = codeg_relay_proto::PairingLink::decode(link) {
        let relays: Vec<String> = link.relays.into_iter().map(|r| r.url).collect();
        prepare(app, &relays, true).await;
    }
}

/// Asks the system's question, one at a time: whoever comes while it is on
/// screen (several computers are contacted at the app's start) takes its
/// answer. In a task of its own, so that it stays so when the operation that
/// asked is cancelled: the question does not go away with it.
#[cfg(target_os = "android")]
async fn ask_user(app: &AppHandle) -> bool {
    static ASKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    /// The answer is lost when the system recreates the activity meanwhile.
    const ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

    let app = app.clone();
    let answer = tauri::async_runtime::spawn(async move {
        if let Ok(_asking) = ASKING.try_lock() {
            if let Ok(answer) = tokio::time::timeout(ANSWER_WAIT, allowed(&app, true)).await {
                return answer;
            }
        } else {
            let _asked = ASKING.lock().await;
        }
        allowed(&app, false).await
    });
    answer.await.unwrap_or(false)
}

#[cfg(target_os = "android")]
async fn allowed(app: &AppHandle, ask: bool) -> bool {
    use tauri_plugin_codeg_native::CodegNativeExt;
    match app.codeg_native().local_network(ask).await {
        Ok(allowed) => allowed,
        Err(err) => {
            log::warn!("could not check the local network permission: {err}");
            true
        }
    }
}
