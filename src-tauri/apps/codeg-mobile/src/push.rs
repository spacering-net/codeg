//! Native push notifications (`codeg_mobile_core::push`) in the app: the
//! phone's push service through the app's plugin, the computers through the
//! routes the app reaches them by, and the page's switch
//! (`/__codeg_native/v1/push`, `crate::native`).
//!
//! Each computer's subscription is brought in line when the app comes to
//! the foreground (the computer on screen first, and asked even when it
//! looks right), when the system hands the app a new push address, and
//! when the page turns the switch. The removed computers that were out of
//! reach are asked again to forget the phone at the same times
//! (`codeg_mobile_core::revoke`).

use std::collections::HashSet;
use std::sync::Mutex;

use codeg_mobile_core::direct::DirectError;
use codeg_mobile_core::hosts::{HostPush, HostRecord, HostStoreError};
use codeg_mobile_core::proxy::{PushRefusal, PushSwitch, Upstream};
use codeg_mobile_core::push::computer::Link;
use codeg_mobile_core::push::{BoxFuture, DeviceState, PushError, PushHosts};
#[cfg(any(mobile, test))]
use codeg_mobile_core::push::{ApnsEnv, Permission, PushToken};
use tauri::{AppHandle, Manager};

use crate::state::MobileState;

/// How long turning push on waits for the system to hand the app its push
/// address after the person allowed notifications (iOS asks APNs then).
#[cfg(mobile)]
const TOKEN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
#[cfg(mobile)]
const TOKEN_POLL: std::time::Duration = std::time::Duration::from_millis(250);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The app's computers, for the sync.
pub(crate) struct Hosts<'a> {
    state: &'a MobileState,
    /// Computers whose relay tunnel was opened for the sync alone: closed
    /// again when done, unless the computer is on screen by then.
    opened: Mutex<HashSet<String>>,
}

impl<'a> Hosts<'a> {
    pub(crate) fn new(state: &'a MobileState) -> Self {
        Self {
            state,
            opened: Mutex::new(HashSet::new()),
        }
    }
}

impl PushHosts for Hosts<'_> {
    fn records(&self) -> Vec<HostRecord> {
        self.state.with_hosts(|hosts| hosts.hosts().to_vec())
    }

    fn record(&self, id: &str) -> Option<HostRecord> {
        self.state.with_hosts(|hosts| hosts.get(id).cloned())
    }

    fn save_push(&self, id: &str, push: HostPush) -> Result<(), HostStoreError> {
        self.state
            .with_hosts(|hosts| hosts.set_push(id, push))
            .map(|_| ())
    }

    fn link<'b>(&'b self, record: &'b HostRecord) -> BoxFuture<'b, Result<Link, PushError>> {
        Box::pin(async move {
            let was_open = self
                .state
                .relay_connection(record)
                .ok()
                .and_then(|connection| connection.current())
                .is_some();
            // By the route that answers now (the LAN first, when the
            // computer has both).
            let reached = crate::routes::reach(self.state, record, false)
                .await
                .map_err(|err| {
                    PushError::Computer(DirectError::Unreachable(format!(
                        "{}: {}",
                        err.code, err.detail
                    )))
                })?;
            match reached.target.upstream {
                Upstream::Direct { base, token } => Ok(Link::Direct {
                    client: self.state.api().clone(),
                    base,
                    token,
                }),
                Upstream::Relay { connection } => {
                    let tunnel = connection.tunnel().await.map_err(|err| {
                        PushError::Computer(DirectError::Unreachable(err.to_string()))
                    })?;
                    if !was_open {
                        lock(&self.opened).insert(record.id.clone());
                    }
                    Ok(Link::Relay(tunnel))
                }
            }
        })
    }

    fn release(&self, record: &HostRecord) {
        if lock(&self.opened).remove(&record.id) && !self.state.is_active(&record.id) {
            if let Ok(connection) = self.state.relay_connection(record) {
                connection.close();
            }
        }
    }
}

/// The phone's push service as the plugin reports it (`permission`,
/// `platform`, `token`, `env`).
#[cfg(any(mobile, test))]
pub(crate) fn device_state(
    permission: &str,
    platform: &str,
    token: Option<&str>,
    env: Option<&str>,
) -> DeviceState {
    let permission = match permission {
        "granted" => Permission::Granted,
        "denied" => Permission::Denied,
        "prompt" => Permission::Prompt,
        _ => Permission::Unsupported,
    };
    if permission == Permission::Unsupported {
        return DeviceState::unsupported();
    }
    let token = token
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .and_then(|token| match platform {
            "apns" => Some(PushToken::Apns {
                // A build the plugin cannot tell about is a store build.
                env: if env == Some("sandbox") {
                    ApnsEnv::Sandbox
                } else {
                    ApnsEnv::Production
                },
                token: token.to_ascii_lowercase(),
            }),
            "fcm" => Some(PushToken::Fcm {
                token: token.to_string(),
            }),
            _ => None,
        });
    DeviceState { permission, token }
}

/// The phone's push service now.
#[cfg(mobile)]
pub(crate) async fn current_device(app: &AppHandle) -> DeviceState {
    use tauri_plugin_codeg_native::CodegNativeExt;
    match app.codeg_native().push_state().await {
        Ok(state) => device_state(
            &state.permission,
            &state.platform,
            state.token.as_deref(),
            state.env.as_deref(),
        ),
        Err(err) => {
            log::warn!("could not read the phone's push state: {err}");
            DeviceState::unsupported()
        }
    }
}

/// A desktop build has no push service.
#[cfg(not(mobile))]
pub(crate) async fn current_device(_app: &AppHandle) -> DeviceState {
    DeviceState::unsupported()
}

/// Asks the system's question about notifications, then waits a moment for
/// the push address the system asks for once they are allowed.
#[cfg(mobile)]
async fn ask_for_push(app: &AppHandle, device: DeviceState) -> DeviceState {
    use tauri_plugin_codeg_native::CodegNativeExt;
    let mut device = device;
    if device.permission == Permission::Prompt {
        device = match app.codeg_native().request_push_permission().await {
            Ok(state) => device_state(
                &state.permission,
                &state.platform,
                state.token.as_deref(),
                state.env.as_deref(),
            ),
            Err(err) => {
                log::warn!("could not ask for the notification permission: {err}");
                device
            }
        };
    }
    let deadline = tokio::time::Instant::now() + TOKEN_WAIT;
    while device.permission == Permission::Granted
        && device.token.is_none()
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(TOKEN_POLL).await;
        device = current_device(app).await;
    }
    device
}

#[cfg(not(mobile))]
async fn ask_for_push(_app: &AppHandle, device: DeviceState) -> DeviceState {
    device
}

fn app_state(app: &AppHandle) -> Option<MobileState> {
    app.try_state::<MobileState>()
        .map(|state| state.inner().clone())
}

/// The page's `GET …/v1/push`: the computer's switch and the system's
/// permission (`None`: the computer is gone).
pub(crate) async fn switch(app: &AppHandle, host_id: &str) -> Option<PushSwitch> {
    let state = app_state(app)?;
    let record = state.host(host_id).ok()?;
    let device = current_device(app).await;
    Some(PushSwitch {
        permission: device.permission,
        enabled: record.push.enabled,
    })
}

/// The page's `POST …/v1/push`: turns the computer's notifications on
/// (asking for the permission first) or off. The computer's `PushStatus`.
pub(crate) async fn set_switch(
    app: &AppHandle,
    host_id: &str,
    enabled: bool,
) -> Result<serde_json::Value, PushRefusal> {
    let state = app_state(app).ok_or(PushRefusal {
        status: 503,
        code: "starting",
    })?;
    let mut device = current_device(app).await;
    if enabled {
        device = ask_for_push(app, device).await;
    }
    let hosts = Hosts::new(&state);
    match state
        .push()
        .set_enabled(&hosts, host_id, enabled, &device)
        .await
    {
        Ok(status) => Ok(status.raw),
        Err(err) => {
            let turned = if enabled { "on" } else { "off" };
            log::warn!("could not turn {host_id}'s push notifications {turned}: {err}");
            Err(PushRefusal {
                status: err.http_status(),
                code: err.code(),
            })
        }
    }
}

/// Brings every computer's subscription in line, the one on screen first,
/// and asks the removed computers out of reach again to forget the phone.
pub(crate) async fn sync(state: &MobileState) {
    let device = current_device(state.app()).await;
    let first = state.active_host();
    let hosts = Hosts::new(state);
    state
        .push()
        .sync_all(&hosts, &device, first.as_deref())
        .await;
    let left = state.revocations().retry().await;
    if left > 0 {
        log::info!("{left} removed computer(s) still to be told to forget this phone");
    }
}

/// Foreground syncs closer together than this are one (the app hears of
/// coming back more than one way).
const FOREGROUND_SPACING: std::time::Duration = std::time::Duration::from_secs(5);

/// Back in the foreground: [`sync`], once however many ways the app hears
/// of it. The permission may have been changed in the system's settings
/// meanwhile, and iOS may have handed out a new address.
pub(crate) async fn on_foreground(state: &MobileState) {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    {
        let mut last = lock(&LAST);
        if last.is_some_and(|at| at.elapsed() < FOREGROUND_SPACING) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    sync(state).await;
}

/// At start: forgets the keys of computers no longer listed (a removal cut
/// short), listens for the push address and the notifications tapped, and
/// syncs.
pub(crate) fn start(app: &AppHandle, state: MobileState) {
    let ids: Vec<String> =
        state.with_hosts(|hosts| hosts.hosts().iter().map(|r| r.id.clone()).collect());
    if let Err(err) = state.push().retain_keys(&ids) {
        log::warn!("could not tidy the push keys: {err}");
    }
    #[cfg(mobile)]
    listen(app, state.clone());
    #[cfg(not(mobile))]
    let _ = app;
    tauri::async_runtime::spawn(async move { sync(&state).await });
}

/// The plugin's news: a new push address (sync), a notification tapped
/// (`crate::push_open`).
#[cfg(mobile)]
fn listen(app: &AppHandle, state: MobileState) {
    use tauri_plugin_codeg_native::CodegNativeExt;

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let synced = state.clone();
        let listening = app
            .codeg_native()
            .on_push_token(move || {
                let state = synced.clone();
                tauri::async_runtime::spawn(async move { sync(&state).await });
            })
            .await;
        if let Err(err) = listening {
            log::warn!("changes of the phone's push address will not be noticed: {err}");
        }
        let receiver = app.clone();
        let listening = app
            .codeg_native()
            .on_push_open(move |open| {
                crate::push_open::receive(&receiver, open.host, open.conversation_id)
            })
            .await;
        if let Err(err) = listening {
            log::warn!("tapped notifications will not open their conversation: {err}");
        }
    });
}

/// Tells the plugin which computer is on screen (its notifications that do
/// not wait for the person are not shown meanwhile).
#[cfg(mobile)]
pub(crate) fn tell_open_host(app: &AppHandle, host_id: Option<String>) {
    use tauri_plugin_codeg_native::CodegNativeExt;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(err) = app.codeg_native().set_open_host(host_id.as_deref()).await {
            log::warn!("could not tell the notifications which computer is open: {err}");
        }
    });
}

#[cfg(not(mobile))]
pub(crate) fn tell_open_host(_app: &AppHandle, _host_id: Option<String>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_plugin_reports() {
        let ios = device_state("granted", "apns", Some("ABCDEF01"), Some("sandbox"));
        assert_eq!(ios.permission, Permission::Granted);
        assert_eq!(
            ios.token,
            Some(PushToken::Apns {
                env: ApnsEnv::Sandbox,
                token: "abcdef01".into(),
            })
        );
        let store = device_state("granted", "apns", Some("ab"), None);
        assert!(matches!(
            store.token,
            Some(PushToken::Apns {
                env: ApnsEnv::Production,
                ..
            })
        ));
        let android = device_state("denied", "fcm", Some("fid-1"), None);
        assert_eq!(android.permission, Permission::Denied);
        assert_eq!(
            android.token,
            Some(PushToken::Fcm {
                token: "fid-1".into()
            })
        );
        // No address yet, an unknown platform, no push service.
        assert_eq!(device_state("prompt", "apns", Some(" "), None).token, None);
        assert_eq!(device_state("granted", "hms", Some("x"), None).token, None);
        assert_eq!(
            device_state("unsupported", "fcm", Some("fid"), None),
            DeviceState::unsupported()
        );
        assert_eq!(
            device_state("whatever", "fcm", None, None),
            DeviceState::unsupported()
        );
    }
}
