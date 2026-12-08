//! Listener-facing access for computer use: the answers, refusals and access
//! trait are [`codeg_protocol::acp::computer_tools`], re-exported; the
//! settings the tool surface reads (and their hot-swappable handle) stay here,
//! with the stop shortcut they carry.

pub use codeg_protocol::acp::computer_tools::*;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::RwLock;

use crate::computer::types::ActDelivery;

/// The computer-use settings as the tool surface reads them, at injection and
/// again at call time — like the browser group, because switching it off
/// should stop the agent that is already running, not only the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerToolsConfig {
    pub enabled: bool,
    /// How long a shared window may go unread before its sharing ends. `None`
    /// is "until the user takes it back".
    pub grant_ttl: Option<Duration>,
    /// Applications the user added to the default blocklist.
    pub blocklist: Vec<String>,
    /// Keys of the default blocklist entries the user took off it
    /// (`computer::agent::DEFAULT_BLOCKLIST`).
    pub blocklist_removed: Vec<String>,
    /// The shortcut that stops every agent at once, from anywhere; `None`
    /// when the person switched it off.
    pub stop_shortcut: Option<crate::computer::stop_shortcut::StopShortcut>,
    /// Whether the strip above every window comes up while anything is
    /// shared. On unless the person turned it off: Stop is on it.
    pub show_indicator: bool,
    /// Whether an action may bring its window to the front
    /// ([`ActDelivery::Foreground`]). On unless the person turned it off.
    pub allow_foreground: bool,
    /// What an action gets when the agent does not ask, as the person chose
    /// it — in force only while they allow the front at all (see
    /// [`Self::default_delivery_in_force`]).
    pub default_delivery: ActDelivery,
    /// Whether an agent may start applications and move or size a shared
    /// window. Off unless the person turned it on.
    pub launch_enabled: bool,
    /// Whether an agent may read back what it put on the clipboard, and put
    /// text there. Off unless the person turned it on. (Pasting what it
    /// copied needs no switch: see `commands::computer`.)
    pub clipboard_enabled: bool,
    /// Whether the person may share the entire screen at once. Off unless
    /// they turned it on; turning it off ends the screen's share.
    pub screen_enabled: bool,
    /// How many times the group has been switched off since codeg started.
    /// Kept by [`ComputerToolsRuntimeConfig::set`], never persisted: it is
    /// what lets a watcher that only sees the latest value — a quick off and
    /// on again arrives as one change — still see that there was an off, and
    /// a read in flight see that one happened while it was.
    pub switched_off: u64,
}

impl Default for ComputerToolsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            grant_ttl: None,
            blocklist: Vec::new(),
            blocklist_removed: Vec::new(),
            stop_shortcut: None,
            show_indicator: true,
            allow_foreground: true,
            default_delivery: ActDelivery::Background,
            launch_enabled: false,
            clipboard_enabled: false,
            screen_enabled: false,
            switched_off: 0,
        }
    }
}

impl ComputerToolsConfig {
    /// What an action gets when the agent does not ask: the person's choice
    /// while they allow the front at all, the background otherwise.
    pub fn default_delivery_in_force(&self) -> ActDelivery {
        if self.allow_foreground {
            self.default_delivery
        } else {
            ActDelivery::Background
        }
    }

    /// How an action reaches a window under these settings, as every listing
    /// says it ([`InputPolicy`]).
    pub fn input_policy(&self) -> InputPolicy {
        InputPolicy {
            default: self.default_delivery_in_force(),
            foreground_allowed: self.allow_foreground,
        }
    }
}

/// Shared, hot-swappable handle to [`ComputerToolsConfig`]. Cloned into
/// `DelegationInjection` (read at injection), into the access impl (read at
/// call time) and into `AppState` (updated on save).
///
/// Unlike the browser's handle it can also be watched: switching computer use
/// off ends every grant and stops the helper, and whoever owns those — the
/// desktop's computer service — learns of the switch here, whichever of the
/// three writers (settings form, status popover, web settings) moved it.
///
/// Two ways to learn of it, for two kinds of consequence. What a change takes
/// away — grants — goes through [`on_change`](Self::on_change): run inside
/// [`set`](Self::set), once per change, with the settings before and after,
/// so it is done before the write returns and no change is ever merged into
/// the next. What can wait for a task to be scheduled — stopping and starting
/// the helper — goes through [`subscribe`](Self::subscribe), which sees only
/// the latest value (hence `switched_off`).
#[derive(Clone)]
pub struct ComputerToolsRuntimeConfig {
    inner: Arc<RwLock<ComputerToolsConfig>>,
    changes: Arc<tokio::sync::watch::Sender<ComputerToolsConfig>>,
    hook: Arc<std::sync::RwLock<Option<ChangeHook>>>,
    /// Whether this process serves computer use at all (see
    /// [`mark_served`](Self::mark_served)).
    served: Arc<std::sync::atomic::AtomicBool>,
}

/// See [`ComputerToolsRuntimeConfig::on_change`].
type ChangeHook = Box<dyn Fn(&ComputerToolsConfig, &ComputerToolsConfig) + Send + Sync>;

impl Default for ComputerToolsRuntimeConfig {
    fn default() -> Self {
        Self {
            inner: Arc::new(RwLock::new(ComputerToolsConfig::default())),
            changes: Arc::new(tokio::sync::watch::channel(ComputerToolsConfig::default()).0),
            hook: Arc::new(std::sync::RwLock::new(None)),
            served: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }
}

impl ComputerToolsRuntimeConfig {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn snapshot(&self) -> ComputerToolsConfig {
        self.inner.read().await.clone()
    }

    pub async fn set(&self, mut cfg: ComputerToolsConfig) {
        let mut inner = self.inner.write().await;
        cfg.switched_off = inner.switched_off + u64::from(inner.enabled && !cfg.enabled);
        let before = std::mem::replace(&mut *inner, cfg.clone());
        // Under the write lock: no reader sees the new settings before the
        // hook has acted on them.
        if let Some(hook) = self.hook.read().unwrap_or_else(|p| p.into_inner()).as_ref() {
            hook(&before, &cfg);
        }
        // Published under the write lock, so watchers see changes in the order
        // they were made.
        self.changes.send_replace(cfg);
    }

    /// Run `hook` on every change, inside [`set`](Self::set) and before it
    /// returns, with the settings before and after. For what a change takes
    /// away, which must not wait for a watcher to be scheduled — nor be merged
    /// away when a second change follows before it is. It runs under the
    /// settings' write lock: it must not read them back through this handle.
    /// One hook; a second replaces the first.
    pub fn on_change(
        &self,
        hook: impl Fn(&ComputerToolsConfig, &ComputerToolsConfig) + Send + Sync + 'static,
    ) {
        *self.hook.write().unwrap_or_else(|p| p.into_inner()) = Some(Box::new(hook));
    }

    pub async fn is_enabled(&self) -> bool {
        self.inner.read().await.enabled
    }

    /// Note that this process serves computer use — a computer service has
    /// started: always in the desktop app, and in codeg-server where the
    /// person who runs it lets it share the screen it runs on. Until then
    /// the tools are offered to no agent, whatever the switch says.
    pub fn mark_served(&self) {
        self.served
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// See [`mark_served`](Self::mark_served).
    pub fn is_served(&self) -> bool {
        self.served.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether starting applications and moving windows is offered: computer
    /// use on, and the person's own switch for it on.
    pub async fn is_launch_enabled(&self) -> bool {
        let config = self.inner.read().await;
        config.enabled && config.launch_enabled
    }

    /// Whether the clipboard tools are offered: computer use on, and the
    /// person's own switch for them on.
    pub async fn is_clipboard_enabled(&self) -> bool {
        let config = self.inner.read().await;
        config.enabled && config.clipboard_enabled
    }

    /// Every change from here on.
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<ComputerToolsConfig> {
        self.changes.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::types::{AgentWindowSummary, GrantLevel, VerifyRequest};

    /// Every per-window refusal names the window, carries a slug the model
    /// can branch on, and says whether trying again is worth anything.
    #[test]
    fn refusals_name_the_window_and_the_next_step() {
        let note = grant_required_note("w7");
        assert!(note.contains("w7"));
        assert!(note.contains("Share a window"));
        assert!(note.contains("no point retrying"));

        let note = no_such_target_note("w9");
        assert!(note.contains("computer_list_windows"));

        let note = blocked_note("w3", "codeg's own window: it can never be shared.");
        assert!(note.contains("cannot be done"));

        let note = permission_missing_note("Screen Recording");
        assert!(note.contains("Privacy & Security → Screen Recording"));
        assert!(note.contains("retrying will not help"));
    }

    /// The payload and the refusal are exclusive on the wire, and the absent
    /// one is absent rather than null: the companion branches on which key
    /// is there.
    #[test]
    fn the_wire_carries_one_of_the_answer_and_the_refusal() {
        let refused = serde_json::to_value(ComputerCaptureOutcome::refused(
            "w1",
            ERROR_GRANT_REQUIRED,
            grant_required_note("w1"),
        ))
        .unwrap();
        assert_eq!(refused["targetId"], "w1");
        assert_eq!(refused["error"], ERROR_GRANT_REQUIRED);
        assert!(refused.get("capture").is_none());

        let listed = serde_json::to_value(ComputerWindowsOutcome {
            windows: vec![AgentWindowSummary {
                target_id: "w2".into(),
                app: crate::computer::types::AgentAppRef {
                    key: "com.apple.TextEdit".into(),
                    name: "TextEdit".into(),
                    pid: 42,
                },
                bounds: Default::default(),
                on_screen: true,
                minimized: None,
                hidden: None,
                whole_app: false,
                whole_screen: false,
                level: GrantLevel::None,
                title: None,
                note: None,
            }],
            screen: None,
            input: Some(ComputerToolsConfig::default().input_policy()),
            error: None,
            note: None,
        })
        .unwrap();
        assert_eq!(listed["windows"][0]["targetId"], "w2");
        assert_eq!(listed["windows"][0]["level"], "none");
        assert!(listed["windows"][0].get("title").is_none());
        assert!(listed.get("error").is_none());
        // Out of the box: the background, with the front to be had for the
        // asking.
        assert_eq!(
            listed["input"],
            serde_json::json!({"default": "background", "foregroundAllowed": true})
        );
    }

    /// The front is the default only while the person allows it at all; the
    /// choice is kept for when they allow it again. The words that end a
    /// background refusal say which way it is.
    #[test]
    fn the_front_is_the_default_only_while_it_is_allowed() {
        let chosen = ComputerToolsConfig {
            allow_foreground: false,
            default_delivery: ActDelivery::Foreground,
            ..Default::default()
        };
        assert_eq!(chosen.default_delivery_in_force(), ActDelivery::Background);
        let allowed = ComputerToolsConfig {
            allow_foreground: true,
            ..chosen.clone()
        };
        assert_eq!(allowed.default_delivery_in_force(), ActDelivery::Foreground);
        assert_eq!(
            allowed.input_policy(),
            InputPolicy {
                default: ActDelivery::Foreground,
                foreground_allowed: true,
            }
        );
        assert!(background_next_step(true).contains("delivery: \"foreground\""));
        assert!(!background_next_step(false).contains("delivery: \"foreground\""));
        assert!(background_next_step(false).contains("ask them"));
    }

    #[tokio::test]
    async fn no_desktop_answers_unavailable_everywhere() {
        let none = NoComputerDesktop;
        assert_eq!(
            none.list_apps().await.error.as_deref(),
            Some(ERROR_UNAVAILABLE)
        );
        assert_eq!(
            none.list_windows(None).await.error.as_deref(),
            Some(ERROR_UNAVAILABLE)
        );
        assert_eq!(
            none.capture("w1", None).await.error.as_deref(),
            Some(ERROR_UNAVAILABLE)
        );
        assert_eq!(
            none.snapshot("w1", SnapshotRequest::default())
                .await
                .error
                .as_deref(),
            Some(ERROR_UNAVAILABLE)
        );
        assert_eq!(
            none.verify("w1", VerifyRequest::default())
                .await
                .error
                .as_deref(),
            Some(ERROR_UNAVAILABLE)
        );
    }

    #[tokio::test]
    async fn runtime_config_round_trips_and_announces_changes() {
        let cfg = ComputerToolsRuntimeConfig::new();
        let mut watcher = cfg.subscribe();
        assert!(!cfg.is_enabled().await);
        let on = ComputerToolsConfig {
            enabled: true,
            grant_ttl: Some(Duration::from_secs(1800)),
            blocklist: vec!["com.example.vault".into()],
            blocklist_removed: vec!["1password".into()],
            stop_shortcut: None,
            show_indicator: false,
            allow_foreground: true,
            default_delivery: ActDelivery::Foreground,
            launch_enabled: true,
            clipboard_enabled: true,
            screen_enabled: true,
            switched_off: 0,
        };
        cfg.set(on.clone()).await;
        assert!(cfg.is_launch_enabled().await);
        assert!(cfg.is_clipboard_enabled().await);
        assert!(cfg.is_enabled().await);
        assert_eq!(cfg.snapshot().await, on);
        watcher.changed().await.unwrap();
        assert_eq!(*watcher.borrow_and_update(), on);
    }

    /// Off and straight back on reaches a watcher as one change — and the off
    /// in it is still visible, because the count moved.
    #[tokio::test]
    async fn a_quick_off_and_on_still_counts_as_an_off() {
        let cfg = ComputerToolsRuntimeConfig::new();
        let on = ComputerToolsConfig {
            enabled: true,
            ..Default::default()
        };
        cfg.set(on.clone()).await;
        let mut watcher = cfg.subscribe();
        let before = watcher.borrow_and_update().switched_off;
        cfg.set(ComputerToolsConfig::default()).await;
        cfg.set(on.clone()).await;
        watcher.changed().await.unwrap();
        let seen = watcher.borrow_and_update().clone();
        assert!(seen.enabled);
        assert_eq!(seen.switched_off, before + 1);
        // Setting it off again while off is not another off.
        cfg.set(ComputerToolsConfig::default()).await;
        cfg.set(ComputerToolsConfig::default()).await;
        assert_eq!(cfg.snapshot().await.switched_off, before + 2);
    }

    /// The hook sees every change, one at a time and before `set` returns —
    /// including an add-then-remove that a watcher would only see the end of.
    #[tokio::test]
    async fn the_change_hook_sees_every_change_before_set_returns() {
        let cfg = ComputerToolsRuntimeConfig::new();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        cfg.on_change(move |before, after| {
            log.lock()
                .unwrap()
                .push((before.blocklist.clone(), after.blocklist.clone()));
        });
        let with = |blocklist: Vec<String>| ComputerToolsConfig {
            enabled: true,
            blocklist,
            ..Default::default()
        };
        cfg.set(with(vec!["com.example.vault".into()])).await;
        assert_eq!(seen.lock().unwrap().len(), 1);
        cfg.set(with(vec![])).await;
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                (vec![], vec!["com.example.vault".to_string()]),
                (vec!["com.example.vault".to_string()], vec![]),
            ]
        );
    }
}
