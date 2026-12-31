//! The extension system in the root crate (extensions plan §2, §5–§8,
//! §11.4.1): one [`ExtensionHost`] per process that builds every component,
//! wires them to each other through the `codeg-extension` traits, starts them
//! when "Experimental: Extensions" is on, and stops them on every exit path.
//!
//! # Components and who owns them after wave 0
//!
//! | Module | Component | Implements | Owner |
//! |---|---|---|---|
//! | [`runtime`] | processes, logs, dev folder watching, the lifecycle coordinator, the stdio transport | `ExtensionLifecycle`, `ActivationSource`, `TransportLifecycle`, `RuntimeHandle` | R1, R2 |
//! | [`gateway`] | the host API gateway and its method handlers | `InboundDispatcher` | G0, M1–M3 |
//! | [`hooks`] | the hook chain | `ExtensionHooks` | H |
//! | [`events`] | the event projection | `BackendEventSink` | EV |
//! | [`contributions`] | the contribution snapshot and delta stream | `RuntimeObserver` | U2 |
//! | [`settings_form`] | the settings form's backend | — | U4 |
//! | [`mcp_relay`] | extension MCP servers: launch descriptors and the relay | `McpLaunchIssuer` | P1 |
//! | [`frame`] | iframe panels: entry documents and the bridge | — | FR |
//! | [`tools`] | extension methods as model tools | `ExtensionToolProvider` | P2 |
//! | [`agent_launch`] | preparing extension agents | `PreparedAgentLaunch` | P3 |
//! | [`agent_catalog`] | the agents of active extensions | `ExtensionAgentCatalog` | integrator |
//! | [`git_credentials`] | GitHub credentials from Codeg's forge accounts | `GitCredentialProvider` | integrator |
//! | this file, [`late`] | assembly, startup and shutdown | — | integrator |
//!
//! The installer (`codeg_harness::harness::extensions::ExtensionInstaller`,
//! I0) is built here too: it drives the coordinator through
//! `ExtensionLifecycle`, and serves the settings through `SettingsAccess`.
//!
//! # Wiring
//!
//! Components reach each other only through the trait objects or `Arc`s
//! handed to their constructors here; nothing is global except the two
//! process-wide injection points the lower crates read
//! (`codeg_acp::acp::ext_bridge` and
//! `codeg_extension::events::install_backend_event_sink`), whose contents
//! [`ExtensionHost::bridge`] and [`ExtensionHost::backend_event_sink`] hand
//! out. Two edges would close a cycle at construction time (transport →
//! gateway → installer → coordinator → transport, and the dev folder watcher
//! → installer); they go through the late-bound relays in [`late`], bound at
//! the end of [`ExtensionHost::new`]. The relays hold their targets weakly,
//! so dropping the last `ExtensionHost` frees every component (and the
//! database pool and managers they share with `AppState`).
//!
//! # The experimental switch
//!
//! While "Experimental: Extensions" is off nothing starts: no process, no
//! background task, every hook says `enabled() == false`, every
//! `extensions_*` command answers "not enabled". Turning it on at run time
//! starts the host as at startup; turning it off stops every activation
//! (records and settings are kept).

pub mod agent_catalog;
pub mod agent_launch;
pub mod contrib_request;
pub mod contributions;
pub mod events;
pub mod frame;
pub mod gateway;
pub mod git_credentials;
pub mod hooks;
pub mod late;
pub mod mcp_relay;
pub mod runtime;
pub mod settings_form;
pub mod timeline;
pub mod tools;
pub mod usage_sources;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codeg_extension::events::BackendEventSink;
use codeg_extension::gate::RevocationGate;
use codeg_extension::install::{GitCredentialProvider, SourceOverrides, SourceRegistry};
use codeg_extension::layout::ExtensionsLayout;
use codeg_extension::manifest::HostCompat;
use codeg_extension::runtime::{
    ActivationSource, DevLinkReload, ExtensionLifecycle, InboundDispatcher, RevokeReason,
};
use codeg_extension::settings::SettingsAccess;
use codeg_extension::ExtError;
use codeg_harness::harness::extensions::{
    harness_from_env, ExtensionInstaller, InstallerDeps, Sources, StandardSources,
};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::acp::ext_bridge::{ExplicitPermissionPolicy, ExtensionBridge};
use crate::acp::manager::ConnectionManager;
use crate::acp::InternalEventBus;
use crate::chat_channel::manager::ChatChannelManager;
use crate::commands::experimental::ExtensionsSwitch;
use crate::db::AppDatabase;
use crate::terminal::manager::TerminalManager;
use crate::web::event_bridge::EventEmitter;

use self::agent_catalog::ActiveAgentCatalog;
use self::agent_launch::AgentLauncher;
use self::contributions::{ContributionDeps, ContributionStore};
use self::events::{EventDeps, EventProjection};
use self::frame::{FrameDeps, FrameRegistry};
use self::gateway::{Gateway, GatewayDeps};
use self::git_credentials::ForgeGitCredentials;
use self::hooks::{
    AutoAnswerLookup, Boot, BootPlan, HandlerLookup, HookChain, HookChainDeps, PlannedStart,
    StartFailedLookup, StartingLookup, SwitchCameBackLookup, SwitchFailedLookup, SwitchingLookup,
};
use self::late::{LateDevLinkReload, LateDispatcher, LateKeepPages};
use self::mcp_relay::{McpRelay, McpRelayDeps};
use self::runtime::coordinator::{ActivationBoard, Coordinator, CoordinatorDeps};
use self::runtime::dev_watch::DevWatcher;
use self::runtime::process::{ExtensionLogs, LogSink, ProcessDeps, ProcessSupervisor};
use self::runtime::rpc::RpcLimits;
use self::runtime::transport::{Transport, TransportDeps};
use self::settings_form::SettingsForm;
use self::tools::ToolProvider;

/// How long [`ExtensionHost::shutdown`] gives extension processes, MCP
/// servers and agent processes to end on their own before it kills them
/// (plan §5 "停止流程").
pub const SHUTDOWN_BUDGET: Duration = codeg_extension::protocol::STOP_BUDGET;

/// The name of the extensions root directory in the data directory, and of
/// the one a debug desktop build uses (plan deltas D25: it shares the
/// installed app's data directory, like its database does).
pub const EXTENSIONS_DIR_NAME: &str = "extensions";

/// The extensions root of a debug desktop build.
pub const DEV_EXTENSIONS_DIR_NAME: &str = "extensions-dev";

/// The extensions root under `data_dir`: `<data_dir>/extensions`, or
/// `<data_dir>/extensions-dev` for a debug desktop build (the same switch as
/// the database's name, `crate::db::DEV_DATA`; plan deltas D25). The lock
/// file and the secret key index sit beside it (`ExtensionsLayout::new`).
pub fn extensions_root(data_dir: &Path) -> PathBuf {
    if crate::db::DEV_DATA {
        data_dir.join(DEV_EXTENSIONS_DIR_NAME)
    } else {
        data_dir.join(EXTENSIONS_DIR_NAME)
    }
}

// ---------------------------------------------------------------------------
// What the host needs from Codeg
// ---------------------------------------------------------------------------

/// Codeg's services the extension system uses: the gateway's methods, the
/// event projection, the transport's `initialize`. Built by both startup
/// points before `AppState` (the host is one of its fields, so it cannot
/// take the `AppState` itself); every field is a cheap handle onto the same
/// shared state `AppState` holds.
pub struct HostServices {
    /// The database.
    pub db: AppDatabase,
    /// Where events for clients go.
    pub emitter: EventEmitter,
    /// The process-wide ACP event bus (session, turn, tool and permission
    /// events for the projection).
    pub event_bus: Arc<InternalEventBus>,
    /// Agent connections (conversations, prompts, permissions).
    pub connections: ConnectionManager,
    /// IM channels (`notify/channel`).
    pub chat_channels: ChatChannelManager,
    /// Terminals (the server's shutdown path ends them).
    pub terminals: TerminalManager,
    /// Codeg's data directory.
    pub data_dir: PathBuf,
    /// The extensions root and its files ([`extensions_root`]).
    pub layout: ExtensionsLayout,
    /// The interface language last read by [`HostServices::interface_locale`]
    /// (`en` until then), for readers that cannot await. A leaf lock, held
    /// only to copy or replace the value.
    locale: Mutex<String>,
    /// The language the interface last said it shows
    /// ([`HostServices::set_shown_locale`]): what "follow the system" comes
    /// to, which only the interface knows. `None` until one says. A leaf
    /// lock.
    shown_locale: Mutex<Option<String>>,
    /// Held across [`HostServices::interface_locale`]'s read and its store
    /// into `locale`, so an older read never replaces a newer one.
    locale_read: tokio::sync::Mutex<()>,
}

impl HostServices {
    /// Services sharing the state of the given handles (each is cloned with
    /// its own `clone_ref`, so they all see the same connections, channels,
    /// terminals and database pool). The extensions root is
    /// [`extensions_root`]`(data_dir)`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: &AppDatabase,
        emitter: EventEmitter,
        event_bus: Arc<InternalEventBus>,
        connections: &ConnectionManager,
        chat_channels: &ChatChannelManager,
        terminals: &TerminalManager,
        data_dir: PathBuf,
    ) -> Self {
        let layout = ExtensionsLayout::new(extensions_root(&data_dir));
        Self {
            db: AppDatabase {
                conn: db.conn.clone(),
            },
            emitter,
            event_bus,
            connections: connections.clone_ref(),
            chat_channels: chat_channels.clone_ref(),
            terminals: terminals.clone_ref(),
            data_dir,
            layout,
            locale: Mutex::new("en".to_owned()),
            shown_locale: Mutex::new(None),
            locale_read: tokio::sync::Mutex::new(()),
        }
    }

    /// Records the language the interface shows (an entry of
    /// `codeg_extension::text::APP_LOCALES`; anything else is ignored), for
    /// the "follow the system" setting, which the backend cannot resolve on
    /// its own. With several clients (the server), the last one to say wins.
    /// Whether it differs from what was recorded before.
    pub fn set_shown_locale(&self, locale: &str) -> bool {
        if !codeg_extension::text::APP_LOCALES.contains(&locale) {
            return false;
        }
        let mut shown = self
            .shown_locale
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if shown.as_deref() == Some(locale) {
            return false;
        }
        *shown = Some(locale.to_owned());
        true
    }

    /// The interface language as last read by
    /// [`HostServices::interface_locale`] (which every activation's start,
    /// the host's start and every language change through the settings
    /// do), `en` before the first read. Synchronous and cheap: for the model
    /// tool descriptions, built where nothing may await.
    pub fn cached_interface_locale(&self) -> String {
        self.locale
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The interface language for `initialize.locale` (BCP 47, as the
    /// message files name it: `en`, `zh-CN`, …; plan deltas D42), read from
    /// the stored language settings; `en` when they cannot be read. In
    /// "follow the system" mode the backend has no system language of its
    /// own: the language the interface last said it shows
    /// ([`HostServices::set_shown_locale`]), `en` before it said. Also keeps
    /// the answer for [`HostServices::cached_interface_locale`].
    pub async fn interface_locale(&self) -> String {
        let _serial = self.locale_read.lock().await;
        let locale = self.read_interface_locale().await;
        *self.locale.lock().unwrap_or_else(PoisonError::into_inner) = locale.clone();
        locale
    }

    async fn read_interface_locale(&self) -> String {
        use crate::commands::system_settings_store::load_system_language_settings;
        use crate::models::system::{AppLocale, LanguageMode};

        let settings = match load_system_language_settings(&self.db.conn).await {
            Ok(settings) => settings,
            Err(error) => {
                tracing::debug!(
                    target: "codeg_lib::extensions::runtime",
                    "[extensions] could not read the language settings, using en: {error}"
                );
                return "en".to_owned();
            }
        };
        if settings.mode != LanguageMode::Manual {
            return self
                .shown_locale
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .unwrap_or_else(|| "en".to_owned());
        }
        // The message files' names (`codeg_extension::text::APP_LOCALES`),
        // not the settings values (`zh_cn`): plan deltas D42.
        let locale = match settings.language {
            AppLocale::En => "en",
            AppLocale::ZhCn => "zh-CN",
            AppLocale::ZhTw => "zh-TW",
            AppLocale::Ja => "ja",
            AppLocale::Ko => "ko",
            AppLocale::Es => "es",
            AppLocale::De => "de",
            AppLocale::Fr => "fr",
            AppLocale::Pt => "pt",
            AppLocale::Ar => "ar",
            AppLocale::Ru => "ru",
        };
        locale.to_owned()
    }
}

// ---------------------------------------------------------------------------
// The host
// ---------------------------------------------------------------------------

/// Why [`ExtensionHost::start`] could not finish. Startup failures never
/// stop Codeg: the caller logs them; the host stays usable (commands answer,
/// a later switch toggle retries).
#[derive(Debug, thiserror::Error)]
pub enum HostError {
    /// The host is shutting down.
    #[error("Codeg is shutting down")]
    ShuttingDown,
    /// The installer's startup sequence failed (cleanup replay, stop intents,
    /// eligibility); what could not be activated stays stopped.
    #[error("extension startup failed: {0}")]
    Startup(String),
    /// An extension-boundary error.
    #[error(transparent)]
    Ext(#[from] ExtError),
}

/// The extension system of this process. Built once by each startup point,
/// held in `AppState.extensions` (and, on the desktop, `manage`d as
/// `Arc<ExtensionHost>` for Tauri commands).
///
/// Construction starts nothing; [`ExtensionHost::start`] does (and does
/// nothing while the switch is off), [`ExtensionHost::shutdown`] stops
/// everything. All methods are safe to call from any task.
pub struct ExtensionHost {
    switch: ExtensionsSwitch,
    services: Arc<HostServices>,
    gate: Arc<RevocationGate>,
    logs: Arc<ExtensionLogs>,
    processes: Arc<ProcessSupervisor>,
    dev_watch: Arc<DevWatcher>,
    transport: Arc<Transport>,
    coordinator: Arc<Coordinator>,
    installer: Arc<ExtensionInstaller>,
    settings: Arc<dyn SettingsAccess>,
    contributions: Arc<ContributionStore>,
    gateway: Arc<Gateway>,
    hooks: Arc<HookChain>,
    auto_answer: AutoAnswerLookup,
    events: Arc<EventProjection>,
    mcp_relay: Arc<McpRelay>,
    frames: Arc<FrameRegistry>,
    settings_form: Arc<SettingsForm>,
    tools: Arc<ToolProvider>,
    agent_launch: Arc<AgentLauncher>,
    agent_catalog: Arc<ActiveAgentCatalog>,
    git_credentials: Arc<ForgeGitCredentials>,
    lifecycle_state: Mutex<LifecycleState>,
    /// [`Boot::Running`] while Codeg's own start of the enabled extensions
    /// may still be ahead or running (from construction with the switch on,
    /// and during every run's startup sequence), with what it starts once
    /// known: the hook chain waits for those (plan §7.1). [`Boot::Done`]
    /// when that sequence ended, either way, when the switch is off at
    /// `start`, and at shutdown.
    booting: watch::Sender<Boot>,
    /// Serializes `start`, the switch watcher's reactions and `shutdown`
    /// (held across their awaits on purpose: two of them interleaving could
    /// start what the other is stopping).
    transition: tokio::sync::Mutex<()>,
}

/// What runs, and whether the host is going away.
#[derive(Default)]
struct LifecycleState {
    /// Cancels the background tasks of the current run (coordinator,
    /// contributions, events).
    run: Option<CancellationToken>,
    /// Their handles, awaited when the run stops.
    tasks: Vec<JoinHandle<()>>,
    /// Ends the switch watcher (at shutdown).
    watcher: Option<CancellationToken>,
    watcher_task: Option<JoinHandle<()>>,
    /// `shutdown` was called: nothing starts any more.
    shutting_down: bool,
    /// A run was started at some point (the installer's startup ran, the
    /// coordinator, the installer or the dev folder watcher may hold
    /// something to drain). While it is false `shutdown` returns at once.
    ran: bool,
}

impl ExtensionHost {
    /// Builds every component and wires them together. Starts nothing, spawns
    /// nothing, touches no file: safe to call before the Tokio runtime runs
    /// (the desktop `setup`).
    ///
    /// `switch` is the same "Experimental: Extensions" switch `AppState`
    /// holds (plan `contract-draft/switch.md`).
    pub fn new(services: HostServices, switch: ExtensionsSwitch) -> Arc<Self> {
        let services = Arc::new(services);
        let gate = Arc::new(RevocationGate::new());
        let logs = ExtensionLogs::new();
        let log_sink: Arc<dyn LogSink> = logs.clone();
        let board = ActivationBoard::new();
        let activations: Arc<dyn ActivationSource> = board.clone();

        // Late-bound edges, bound below once their targets exist.
        let late_dispatcher = LateDispatcher::new();
        let late_reload = LateDevLinkReload::new();
        let late_keep_pages = LateKeepPages::new();

        let contributions = ContributionStore::new(ContributionDeps {
            gate: Arc::clone(&gate),
            activations: Arc::clone(&activations),
            emitter: services.emitter.clone(),
            logs: Arc::clone(&log_sink),
            keep_pages: {
                let choices = Arc::clone(&late_keep_pages);
                Arc::new(move |instance: &codeg_extension::InstanceId| choices.choice(instance))
            },
        });
        let processes = ProcessSupervisor::new(ProcessDeps {
            gate: Arc::clone(&gate),
            logs: Arc::clone(&log_sink),
        });
        let dev_watch = DevWatcher::new(late_reload.clone());
        let transport = Transport::new(TransportDeps {
            gate: Arc::clone(&gate),
            dispatcher: late_dispatcher.clone(),
            logs: Arc::clone(&log_sink),
            services: Arc::clone(&services),
            limits: RpcLimits::default(),
        });
        let coordinator = Coordinator::new(CoordinatorDeps {
            gate: Arc::clone(&gate),
            board: Arc::clone(&board),
            transport: transport.clone(),
            processes: Arc::clone(&processes),
            dev_watch: Arc::clone(&dev_watch),
            observer: contributions.clone(),
            logs: Arc::clone(&log_sink),
            emitter: services.emitter.clone(),
            switch: switch.clone(),
        });
        let lifecycle: Arc<dyn ExtensionLifecycle> = coordinator.clone();

        let git_credentials = ForgeGitCredentials::new(services.db.conn.clone());
        let installer = build_installer(&services, Arc::clone(&lifecycle), git_credentials.clone());
        let settings: Arc<dyn SettingsAccess> = installer.settings_access();

        let auto_answer: AutoAnswerLookup = {
            let installer = Arc::clone(&installer);
            Arc::new(move |instance: &codeg_extension::InstanceId| {
                installer.auto_answer_permissions(instance)
            })
        };
        let handlers: HandlerLookup = {
            let coordinator = Arc::clone(&coordinator);
            Arc::new(move |activation: &codeg_extension::ActivationRef| {
                coordinator.handlers(activation)
            })
        };
        let starting: StartingLookup = {
            let coordinator = Arc::clone(&coordinator);
            Arc::new(move || coordinator.starting())
        };
        let start_failed: StartFailedLookup = {
            let coordinator = Arc::clone(&coordinator);
            Arc::new(move |activation: &codeg_extension::ActivationRef| {
                coordinator.start_failed(activation)
            })
        };
        let stopped: StartFailedLookup = {
            let coordinator = Arc::clone(&coordinator);
            Arc::new(move |activation: &codeg_extension::ActivationRef| {
                coordinator.stopped(activation)
            })
        };
        let switching: SwitchingLookup = {
            let coordinator = Arc::clone(&coordinator);
            Arc::new(move || coordinator.switching())
        };
        let switch_failed: SwitchFailedLookup = {
            let coordinator = Arc::clone(&coordinator);
            Arc::new(move |instance: &codeg_extension::InstanceId, serial: u64| {
                coordinator.switch_failed(instance, serial)
            })
        };
        let switch_came_back: SwitchCameBackLookup = {
            let coordinator = Arc::clone(&coordinator);
            Arc::new(
                move |instance: &codeg_extension::InstanceId, serial: u64, after: u64| {
                    coordinator.switch_came_back(instance, serial, after)
                },
            )
        };
        // With the switch on, the extensions start right after construction
        // (`start`): until then nobody knows who will take part.
        let (booting, booting_now) = watch::channel(if switch.is_on() {
            Boot::Running(None)
        } else {
            Boot::Done
        });
        let hooks = HookChain::new(HookChainDeps {
            switch: switch.clone(),
            gate: Arc::clone(&gate),
            activations: Arc::clone(&activations),
            lifecycle: Arc::clone(&lifecycle),
            handlers,
            starting,
            start_failed,
            stopped,
            switching,
            switch_failed,
            switch_came_back,
            booting: booting_now,
            auto_answer: Arc::clone(&auto_answer),
            logs: Arc::clone(&log_sink),
        });
        let events = EventProjection::new(EventDeps {
            switch: switch.clone(),
            gate: Arc::clone(&gate),
            activations: Arc::clone(&activations),
            lifecycle: Arc::clone(&lifecycle),
            services: Arc::clone(&services),
            logs: Arc::clone(&log_sink),
        });
        let gateway = Gateway::new(GatewayDeps {
            switch: switch.clone(),
            services: Arc::clone(&services),
            gate: Arc::clone(&gate),
            activations: Arc::clone(&activations),
            lifecycle: Arc::clone(&lifecycle),
            settings: Arc::clone(&settings),
            contributions: Arc::clone(&contributions),
            auto_answer: Arc::clone(&auto_answer),
            logs: Arc::clone(&log_sink),
            installer: Arc::clone(&installer),
        });
        let mcp_relay = McpRelay::new(McpRelayDeps {
            switch: switch.clone(),
            gate: Arc::clone(&gate),
            activations: Arc::clone(&activations),
            settings: Arc::clone(&settings),
            logs: Arc::clone(&log_sink),
        });
        // A revoked activation's MCP launch credentials go with it (P1).
        // Weakly: the relay reaches the coordinator through the settings.
        {
            let relay = Arc::downgrade(&mcp_relay);
            coordinator.set_revoked_hook(Arc::new(
                move |activation: &codeg_extension::ActivationRef| {
                    if let Some(relay) = relay.upgrade() {
                        relay.forget_activation(activation);
                    }
                },
            ));
        }
        let frames = FrameRegistry::new(FrameDeps {
            gate: Arc::clone(&gate),
            activations: Arc::clone(&activations),
            lifecycle: Arc::clone(&lifecycle),
            dispatcher: gateway.clone(),
        });
        let settings_form = SettingsForm::new(Arc::clone(&settings));
        let tools = ToolProvider::new(
            switch.clone(),
            Arc::clone(&gate),
            Arc::clone(&activations),
            Arc::clone(&lifecycle),
            {
                let services = Arc::clone(&services);
                Arc::new(move || services.cached_interface_locale())
            },
        );
        let agent_launch = AgentLauncher::new(Arc::clone(&gate), services.layout.clone());
        let agent_catalog = ActiveAgentCatalog::new(switch.clone(), Arc::clone(&activations));

        // Bound weakly (see `late`): `Self` holds the gateway and the
        // installer, the relays only reach them while it lives.
        let dispatcher: Arc<dyn InboundDispatcher> = gateway.clone();
        late_dispatcher.bind(&dispatcher);
        let reload: Arc<dyn DevLinkReload> = installer.clone();
        late_reload.bind(&reload);
        late_keep_pages.bind(&installer);

        Arc::new(Self {
            switch,
            services,
            gate,
            logs,
            processes,
            dev_watch,
            transport,
            coordinator,
            installer,
            settings,
            contributions,
            gateway,
            hooks,
            auto_answer,
            events,
            mcp_relay,
            frames,
            settings_form,
            tools,
            agent_launch,
            agent_catalog,
            git_credentials,
            lifecycle_state: Mutex::new(LifecycleState::default()),
            booting,
            transition: tokio::sync::Mutex::new(()),
        })
    }

    // -- the switch -----------------------------------------------------------

    /// Whether "Experimental: Extensions" is on right now. Cheap and
    /// synchronous; read it every time (it can change at any moment).
    pub fn is_enabled(&self) -> bool {
        self.switch.is_on()
    }

    /// The experimental switch the host follows.
    pub fn switch(&self) -> &ExtensionsSwitch {
        &self.switch
    }

    // -- what the startup points install --------------------------------------

    /// The bridge to install with `codeg_acp::acp::ext_bridge::install`
    /// at both startup points, before any agent launches. `explicit_policy`
    /// is the IM channels' permission policy probe (plan deltas D11), `None`
    /// until the integrator provides one.
    pub fn bridge(
        &self,
        explicit_policy: Option<Arc<dyn ExplicitPermissionPolicy>>,
    ) -> ExtensionBridge {
        ExtensionBridge {
            hooks: self.hooks.clone(),
            tools: self.tools.clone(),
            agents: self.agent_catalog.clone(),
            agent_launch: self.agent_launch.clone(),
            mcp_launch: self.mcp_relay.clone(),
            gate: Arc::clone(&self.gate),
            explicit_policy,
        }
    }

    /// The sink to install with
    /// `codeg_extension::events::install_backend_event_sink` at both startup
    /// points.
    pub fn backend_event_sink(&self) -> Arc<dyn BackendEventSink> {
        self.events.clone()
    }

    /// Installs [`ExtensionHost::bridge`] and
    /// [`ExtensionHost::backend_event_sink`] into the two process-wide
    /// injection points. Call once per process, before any agent launches;
    /// a second install is refused by both points and logged.
    pub fn install_process_bridges(
        &self,
        explicit_policy: Option<Arc<dyn ExplicitPermissionPolicy>>,
    ) {
        if crate::acp::ext_bridge::install(self.bridge(explicit_policy)).is_err() {
            tracing::warn!(
                target: "codeg_lib::extensions",
                "[extensions] the ACP extension bridge was already installed; keeping the first"
            );
        }
        codeg_extension::events::install_backend_event_sink(self.backend_event_sink());
        // Phase two (plan §7.6, §8.5): the workspace hooks for the seams
        // below `codeg-acp`, on the same gate as the ACP bridge.
        let workspace = codeg_extension::hooks::workspace::WorkspaceHookBridge {
            hooks: hooks::workspace::WorkspaceHookChain::new(Arc::clone(&self.hooks)),
            gate: Arc::clone(&self.gate),
        };
        if codeg_extension::hooks::workspace::install_workspace_hook_bridge(workspace).is_err() {
            tracing::warn!(
                target: "codeg_lib::extensions",
                "[extensions] the workspace hook bridge was already installed; keeping the first"
            );
        }
    }

    // -- startup and shutdown -------------------------------------------------

    /// Starts the extension system (plan §11.4.1 "备份接口", last paragraph):
    /// the caller has already applied a pending backup restore (before the
    /// database opened); this then replays the uninstall cleanup log, plays
    /// back stop intents, re-checks eligibility and activates what is
    /// enabled (the installer's startup sequence), after starting the
    /// background tasks the activations need.
    ///
    /// Also starts the switch watcher, so turning the switch on later starts
    /// the same way and turning it off stops every activation. While the
    /// switch is off it starts nothing else. Idempotent. Failures are
    /// returned for the caller to log; Codeg keeps running either way.
    pub async fn start(self: &Arc<Self>) -> Result<(), HostError> {
        // Phase two (plan §8.5): the usage limits service asks the
        // extensions' usage sources through this. It holds the host weakly;
        // the first host of the process wins.
        let _ = codeg_extension::mounts::install_usage_sources(
            usage_sources::ExtensionUsageReports::new(self),
        );
        self.spawn_switch_watcher();
        let _transition = self.transition.lock().await;
        if self.is_shutting_down() {
            self.booting.send_replace(Boot::Done);
            return Err(HostError::ShuttingDown);
        }
        if !self.is_enabled() {
            self.booting.send_replace(Boot::Done);
            tracing::info!(
                target: "codeg_lib::extensions",
                "[extensions] Experimental: Extensions is off; nothing to start"
            );
            return Ok(());
        }
        self.start_run().await
    }

    /// Stops everything (plan §5 "停止流程"): no new starts; every
    /// activation is revoked and drained within [`SHUTDOWN_BUDGET`], what is
    /// left is killed; the background tasks and the switch watcher end; the
    /// dev folder watchers stop. Idempotent. The desktop's synchronous exit
    /// path drives it with `tauri::async_runtime::block_on`.
    ///
    /// When no run was ever started and the switch is off it awaits
    /// nothing: it marks the host as shutting down, cancels the switch
    /// watcher without waiting for it and returns, so the exit paths take
    /// no longer than without extensions.
    pub async fn shutdown(&self) {
        let (watcher, watcher_task, ran) = {
            let mut state = self.state();
            state.shutting_down = true;
            (state.watcher.take(), state.watcher_task.take(), state.ran)
        };
        // Nothing starts any more: no chain waits for it.
        self.booting.send_replace(Boot::Done);
        // First thing on every exit path, synchronously: nothing new starts.
        self.coordinator.begin_shutdown();
        if let Some(token) = &watcher {
            token.cancel();
        }
        if !ran && !self.is_enabled() {
            // Nothing was ever started, and with the switch off no command
            // staged anything. `start_run` refuses once `shutting_down` is
            // set (checked under the same lock that read `ran`), so nothing
            // can start behind this. The watcher sees the cancellation, or
            // `shutting_down` after taking `transition`, and ends on its own.
            return;
        }
        if let Some(task) = watcher_task {
            let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
        }
        let _transition = self.transition.lock().await;
        self.stop_run(RevokeReason::Shutdown).await;
        let report = self.coordinator.shutdown(SHUTDOWN_BUDGET).await;
        // Every activation is revoked and its budget is spent: an MCP server
        // that ignored the terminate signal would otherwise outlive Codeg
        // until its relay's own grace ends (Unix leaves it running).
        let mcp_killed = self.mcp_relay.kill_all();
        if mcp_killed > 0 {
            tracing::warn!(
                target: "codeg_lib::extensions",
                count = mcp_killed,
                "[extensions] extension MCP servers still running at shutdown were killed"
            );
        }
        self.installer.shutdown().await;
        self.dev_watch.stop_all();
        self.transport.close_all("Codeg is shutting down");
        // The desktop's iframe resource listener (P7b).
        self.frames.shutdown().await;
        if report.forced > 0 || report.timed_out {
            tracing::warn!(
                target: "codeg_lib::extensions",
                revoked = report.revoked,
                forced = report.forced,
                timed_out = report.timed_out,
                "[extensions] some extension processes had to be killed at shutdown"
            );
        }
    }

    /// Whether [`ExtensionHost::shutdown`] has been called.
    pub fn is_shutting_down(&self) -> bool {
        self.state().shutting_down
    }

    // -- components, for the command shells, the CLI routes and tests -----------

    /// Codeg's services as the host sees them.
    pub fn services(&self) -> &Arc<HostServices> {
        &self.services
    }

    /// Reads the interface language again (after a change of the language
    /// settings, or of the language the interface shows) and tells every
    /// running process that was told another one (`locale/changed`). The
    /// model tool descriptions read the new one from here on.
    pub async fn refresh_interface_locale(&self) {
        self.services.interface_locale().await;
        self.transport.announce_locale();
    }

    /// The extensions root and its files.
    pub fn layout(&self) -> &ExtensionsLayout {
        &self.services.layout
    }

    /// The revocation gate.
    pub fn gate(&self) -> &Arc<RevocationGate> {
        &self.gate
    }

    /// The installer (install, update, enable, settings, dev links, sources).
    pub fn installer(&self) -> &Arc<ExtensionInstaller> {
        &self.installer
    }

    /// The settings of every instance, generation-checked (the installer's).
    pub fn settings(&self) -> &Arc<dyn SettingsAccess> {
        &self.settings
    }

    /// The lifecycle coordinator (also the activation source).
    /// Kills every extension process and extension MCP server now, without
    /// the orderly stop: what an exit path does when
    /// [`ExtensionHost::shutdown`] did not finish in time (Unix process
    /// groups would otherwise outlive Codeg). Returns how many were killed.
    pub fn kill_now(&self) -> usize {
        self.coordinator.kill_now() + self.mcp_relay.kill_all()
    }

    pub fn coordinator(&self) -> &Arc<Coordinator> {
        &self.coordinator
    }

    /// The coordinator as `ExtensionLifecycle`.
    pub fn lifecycle(&self) -> Arc<dyn ExtensionLifecycle> {
        self.coordinator.clone()
    }

    /// The current activations.
    pub fn activations(&self) -> Arc<dyn ActivationSource> {
        self.coordinator.clone()
    }

    /// Every instance's log ring.
    pub fn logs(&self) -> &Arc<ExtensionLogs> {
        &self.logs
    }

    /// The process registry.
    pub fn processes(&self) -> &Arc<ProcessSupervisor> {
        &self.processes
    }

    /// The development folder watchers.
    pub fn dev_watch(&self) -> &Arc<DevWatcher> {
        &self.dev_watch
    }

    /// The stdio transport.
    pub fn transport(&self) -> &Arc<Transport> {
        &self.transport
    }

    /// The contribution snapshot and delta stream.
    pub fn contributions(&self) -> &Arc<ContributionStore> {
        &self.contributions
    }

    /// The host API gateway.
    pub fn gateway(&self) -> &Arc<Gateway> {
        &self.gateway
    }

    /// The hook chain.
    pub fn hooks(&self) -> &Arc<HookChain> {
        &self.hooks
    }

    /// Whether an instance's "answer permissions automatically" switch is
    /// on, as the hook chain and `permissions/respond` read it (the
    /// installer's).
    pub fn auto_answer_permissions(&self, instance: &codeg_extension::InstanceId) -> bool {
        (self.auto_answer)(instance)
    }

    /// The event projection.
    pub fn events(&self) -> &Arc<EventProjection> {
        &self.events
    }

    /// The MCP relay; the loopback listener serves
    /// [`mcp_relay::relay_routes`] for it.
    pub fn mcp_relay(&self) -> &Arc<McpRelay> {
        &self.mcp_relay
    }

    /// The iframe panel registry.
    pub fn frames(&self) -> &Arc<FrameRegistry> {
        &self.frames
    }

    /// The settings form's backend.
    pub fn settings_form(&self) -> &Arc<SettingsForm> {
        &self.settings_form
    }

    /// The model tool provider.
    pub fn tools(&self) -> &Arc<ToolProvider> {
        &self.tools
    }

    /// The extension agent launcher.
    pub fn agent_launch(&self) -> &Arc<AgentLauncher> {
        &self.agent_launch
    }

    /// The active extensions' agents.
    pub fn agent_catalog(&self) -> &Arc<ActiveAgentCatalog> {
        &self.agent_catalog
    }

    /// GitHub credentials from Codeg's forge accounts.
    pub fn git_credentials(&self) -> &Arc<ForgeGitCredentials> {
        &self.git_credentials
    }

    // -- internals --------------------------------------------------------------

    fn state(&self) -> std::sync::MutexGuard<'_, LifecycleState> {
        self.lifecycle_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the background tasks and runs the installer's startup sequence.
    /// Called with `transition` held and the switch on. A no-op when a run
    /// is already going; refused once `shutdown` was called (checked under
    /// the state lock, which `shutdown` reads `ran` under).
    async fn start_run(&self) -> Result<(), HostError> {
        {
            let mut state = self.state();
            if state.shutting_down {
                self.booting.send_replace(Boot::Done);
                return Err(HostError::ShuttingDown);
            }
            if state.run.is_some() {
                return Ok(());
            }
            state.ran = true;
            let run = CancellationToken::new();
            let mut tasks = self.coordinator.spawn_background(run.clone());
            tasks.extend(self.contributions.spawn_background(run.clone()));
            tasks.extend(self.events.spawn_background(run.clone()));
            state.run = Some(run);
            state.tasks = tasks;
        }
        // Until the startup sequence below ended, either way (also when this
        // future is dropped): hook chains wait for it (plan §7.1).
        self.booting.send_replace(Boot::Running(None));
        let _booted = BootEnd(&self.booting);
        self.publish_boot_plan().await;
        // The interface language for what is built where nothing may await
        // (model tool descriptions), before anything is activated.
        self.services.interface_locale().await;
        match self.installer.startup().await {
            Ok(report) => {
                tracing::info!(
                    target: "codeg_lib::extensions",
                    "[extensions] started: {report:?}"
                );
                // Plan deltas D30: from now on the Harness update check asks
                // about the official extensions with the other categories and
                // runs the self-installed ones' checks. Only the first call
                // counts (a later run's start changes nothing).
                let updates: Arc<dyn crate::harness::updates::ExtensionUpdates> =
                    Arc::new(SwitchedExtensionUpdates {
                        inner: self.installer.clone(),
                        switch: self.switch.clone(),
                    });
                crate::harness::updates::install_extension_updates(updates);
                Ok(())
            }
            Err(error) => Err(HostError::Startup(error.to_string())),
        }
    }

    /// Tells the hook chain which extensions this run's startup is about to
    /// start ([`BootPlan`]), so that a hook none of them may take part in
    /// does not wait for the startup (plan §7.1). Read from the records
    /// before the startup's own read: its recovery only tidies directories
    /// and its replayed stop intents only stop, so what it starts is among
    /// these. One enabled, installed or updated meanwhile notes its switch,
    /// which the chain waits for anyway (E2Efix5). Records that cannot be
    /// read leave the plan unknown: every hook waits, as before. Only while
    /// the startup is still on (a shutdown may have ended it).
    async fn publish_boot_plan(&self) {
        let records = match self.installer.records().await {
            Ok(records) => records,
            Err(error) => {
                tracing::debug!(
                    target: "codeg_lib::extensions",
                    "[extensions] the records could not be read ahead of the startup: {error}"
                );
                return;
            }
        };
        let plan: BootPlan = records
            .extensions
            .iter()
            // A pending disable or uninstall is carried out by the startup
            // before anything starts: those never take part.
            .filter(|(_, record)| {
                record.enabled
                    && !matches!(
                        record.stop_intent,
                        Some(
                            codeg_extension::install::StopIntent::Disable { .. }
                                | codeg_extension::install::StopIntent::Uninstall { .. }
                        )
                    )
            })
            .map(|(id, record)| {
                (
                    codeg_extension::InstanceId::installed(id.clone()),
                    PlannedStart {
                        granted: record.grants.capabilities.clone(),
                        // The grant set lists the revision's declarations.
                        joins_sessions: !record.grants.mcp.is_empty()
                            || !record.grants.tools.is_empty(),
                    },
                )
            })
            .collect();
        let plan = Arc::new(plan);
        self.booting.send_if_modified(|boot| match boot {
            Boot::Running(known) => {
                *known = Some(plan);
                true
            }
            Boot::Done => false,
        });
    }

    /// Revokes every activation with `reason` within [`SHUTDOWN_BUDGET`] and
    /// ends the background tasks of the current run. Called with
    /// `transition` held. A no-op when nothing runs.
    async fn stop_run(&self, reason: RevokeReason) {
        let (run, tasks) = {
            let mut state = self.state();
            (state.run.take(), std::mem::take(&mut state.tasks))
        };
        // The switch is off or Codeg is closing: nothing starts.
        self.booting.send_replace(Boot::Done);
        let Some(run) = run else {
            return;
        };
        self.coordinator.stop_all(reason, SHUTDOWN_BUDGET).await;
        self.dev_watch.stop_all();
        run.cancel();
        for task in tasks {
            if tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .is_err()
            {
                tracing::warn!(
                    target: "codeg_lib::extensions",
                    "[extensions] a background task did not end within 2 s"
                );
            }
        }
    }

    /// Starts the task that follows the switch: on → [`Self::start_run`],
    /// off → [`Self::stop_run`]. Once per host; ends at shutdown.
    fn spawn_switch_watcher(self: &Arc<Self>) {
        let token = {
            let mut state = self.state();
            if state.watcher.is_some() || state.shutting_down {
                return;
            }
            let token = CancellationToken::new();
            state.watcher = Some(token.clone());
            token
        };
        let mut changes = self.switch.subscribe();
        let host = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    changed = changes.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                }
                let on = *changes.borrow_and_update();
                let Some(host) = host.upgrade() else {
                    break;
                };
                let _transition = host.transition.lock().await;
                if host.is_shutting_down() {
                    break;
                }
                if on {
                    if let Err(error) = host.start_run().await {
                        tracing::warn!(
                            target: "codeg_lib::extensions",
                            "[extensions] starting after the switch turned on: {error}"
                        );
                    }
                } else {
                    // Records, settings and stop intents are kept: turning
                    // the switch back on brings back what was enabled.
                    host.stop_run(RevokeReason::Disabled).await;
                }
            }
        });
        self.state().watcher_task = Some(task);
    }
}

/// Clears the host's `booting` flag when dropped: the run's startup
/// sequence ended (or its future was dropped).
struct BootEnd<'a>(&'a watch::Sender<Boot>);

impl Drop for BootEnd<'_> {
    fn drop(&mut self) {
        self.0.send_replace(Boot::Done);
    }
}

impl std::fmt::Debug for ExtensionHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionHost")
            .field("enabled", &self.is_enabled())
            .field("root", &self.services.layout.root())
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// The installer
// ---------------------------------------------------------------------------

/// The installer over the host's layout, coordinator and credentials, with
/// the production sources, secret backend, SRN client and overrides.
fn build_installer(
    services: &HostServices,
    lifecycle: Arc<dyn ExtensionLifecycle>,
    credentials: Arc<ForgeGitCredentials>,
) -> Arc<ExtensionInstaller> {
    let git_credentials: Arc<dyn GitCredentialProvider> = credentials;
    let overrides = SourceOverrides::from_env();
    let harness = harness_from_env(services.data_dir.clone());
    let sources: Arc<dyn SourceRegistry> = Sources::standard(StandardSources {
        db: services.db.conn.clone(),
        harness: Arc::clone(&harness),
        git_credentials: Arc::clone(&git_credentials),
        overrides: overrides.clone(),
    });
    ExtensionInstaller::new(InstallerDeps {
        layout: services.layout.clone(),
        data_dir: services.data_dir.clone(),
        db: services.db.conn.clone(),
        emitter: services.emitter.clone(),
        harness,
        lifecycle,
        sources,
        git_credentials,
        // Tests never reach the system keyring: the server backend over the
        // test's temporary data directory (CCR M3-1).
        #[cfg(test)]
        secrets: Arc::new(
            codeg_harness::harness::extensions::secrets_index::FileSecrets::new(
                services.layout.clone(),
            ),
        ),
        #[cfg(not(test))]
        secrets: codeg_harness::harness::extensions::default_secret_backend(&services.layout),
        overrides,
        host: HostCompat::current(),
    })
}

/// The extension side of the Harness update check (D30), following the
/// experimental switch: the hook stays installed for the process once a run
/// started, so with "Experimental: Extensions" switched off later the
/// scheduler's looks ask no registry about self-installed extensions. (The
/// official installs are still asked about with SRN, as before.)
struct SwitchedExtensionUpdates {
    inner: Arc<dyn crate::harness::updates::ExtensionUpdates>,
    switch: ExtensionsSwitch,
}

#[async_trait::async_trait]
impl crate::harness::updates::ExtensionUpdates for SwitchedExtensionUpdates {
    async fn official_installs(&self) -> Vec<codeg_harness::harness::types::Installed> {
        self.inner.official_installs().await
    }

    async fn apply_answers(&self, answers: Vec<codeg_harness::harness::extensions::SrnAnswer>) {
        self.inner.apply_answers(answers).await;
    }

    async fn check_self_installed(&self) {
        if self.switch.is_on() {
            self.inner.check_self_installed().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use futures::FutureExt;

    use super::HostError;
    use crate::app_state::AppState;
    use crate::db::test_helpers::fresh_in_memory_db;

    /// The late-bound relays hold the gateway and the installer weakly, so
    /// dropping the `AppState` frees the host and every component (and the
    /// database pool and managers they share with it).
    #[tokio::test]
    async fn extensions_host_is_freed_with_its_app_state() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::new_for_test(db, dir.path().to_path_buf());
        let host = Arc::downgrade(&state.extensions);
        let gateway = Arc::downgrade(state.extensions.gateway());
        let installer = Arc::downgrade(state.extensions.installer());
        let coordinator = Arc::downgrade(state.extensions.coordinator());
        let transport = Arc::downgrade(state.extensions.transport());
        let dev_watch = Arc::downgrade(state.extensions.dev_watch());
        drop(state);
        assert!(host.upgrade().is_none(), "host");
        assert!(gateway.upgrade().is_none(), "gateway");
        assert!(installer.upgrade().is_none(), "installer");
        assert!(coordinator.upgrade().is_none(), "coordinator");
        assert!(transport.upgrade().is_none(), "transport");
        assert!(dev_watch.upgrade().is_none(), "dev folder watcher");
    }

    /// With the switch off and nothing ever started, `shutdown` completes on
    /// its first poll: it cancels the switch watcher `start` spawned without
    /// waiting for it, and nothing starts afterwards.
    #[tokio::test(flavor = "current_thread")]
    async fn extensions_shutdown_with_the_switch_off_awaits_nothing() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let state = AppState::new_for_test(db, dir.path().to_path_buf());
        let host = Arc::clone(&state.extensions);
        assert!(!host.is_enabled());
        host.start().await.expect("start with the switch off");

        assert!(
            host.shutdown().now_or_never().is_some(),
            "shutdown waited for something"
        );
        assert!(host.is_shutting_down());
        assert!(matches!(host.start().await, Err(HostError::ShuttingDown)));

        // The switch watcher holds the host weakly: still freed.
        let weak = Arc::downgrade(&host);
        drop(host);
        drop(state);
        assert!(weak.upgrade().is_none());
    }

    /// The scheduler's self-installed checks follow the experimental switch.
    #[tokio::test]
    async fn extensions_update_hook_follows_the_switch() {
        use std::sync::Mutex;

        use crate::harness::updates::ExtensionUpdates;

        #[derive(Default)]
        struct Counting {
            self_checks: Mutex<usize>,
        }

        #[async_trait::async_trait]
        impl ExtensionUpdates for Counting {
            async fn official_installs(&self) -> Vec<codeg_harness::harness::types::Installed> {
                Vec::new()
            }

            async fn apply_answers(
                &self,
                _answers: Vec<codeg_harness::harness::extensions::SrnAnswer>,
            ) {
            }

            async fn check_self_installed(&self) {
                *self.self_checks.lock().unwrap() += 1;
            }
        }

        let counting = Arc::new(Counting::default());
        let switch = crate::commands::experimental::ExtensionsSwitch::new(true);
        let hook = super::SwitchedExtensionUpdates {
            inner: counting.clone(),
            switch: switch.clone(),
        };
        hook.check_self_installed().await;
        assert_eq!(*counting.self_checks.lock().unwrap(), 1);
        assert!(switch.set(false));
        hook.check_self_installed().await;
        assert_eq!(*counting.self_checks.lock().unwrap(), 1, "switched off");
    }
}
