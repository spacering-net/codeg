//! The one SpaceRing account of this process, wherever it is needed.
//!
//! The desktop app and codeg-server each have exactly one
//! [`AccountService`]. It is made once — by the desktop at startup
//! (`srn::desktop` in the root package, through [`install_account_service`]),
//! by codeg-server at startup ([`start_server`]) — and from then on anything
//! in the process reaches it with [`account_service`]: the commands, the web
//! routes, the relay runtime. `None` means the process made none (a test, a
//! tool that is neither).
//!
//! codeg-server's account differs from the desktop's in two things only: it
//! signs in as the public client `codeg-server` with the browser coming back
//! to the page that started the sign-in ([`ReturnMode::WebPage`]), and its
//! changes go to its web clients (`srn://account-changed` on the event
//! stream). It has no browser to open and no window to bring forward.

use std::sync::{Arc, OnceLock};

use super::account::{AccountService, Config, Host, ReturnMode, SystemClock};
use super::client::SrnApi;
use super::environment::Environment;
use super::store::Keychain;
use super::types::{SrnAccountChanged, ACCOUNT_CHANGED_EVENT};
use crate::web::event_bridge::{emit_event, EventEmitter};

static SERVICE: OnceLock<Arc<AccountService>> = OnceLock::new();

/// This process's account, once it has been made.
pub fn account_service() -> Option<Arc<AccountService>> {
    SERVICE.get().cloned()
}

/// This process's account: the one made already, or `make`'s, which becomes
/// it. Whoever comes first makes it; everyone gets the same one.
pub fn install_account_service(make: impl FnOnce() -> Arc<AccountService>) -> Arc<AccountService> {
    SERVICE.get_or_init(make).clone()
}

/// codeg-server's account: this build's SpaceRing as the `codeg-server`
/// client, its token in the data directory's token store, its changes on the
/// web event stream.
pub fn server_account_service(emitter: EventEmitter) -> Arc<AccountService> {
    install_account_service(|| {
        let env = Environment::current_server();
        let api = SrnApi::new(env.origin.clone());
        AccountService::new(
            env,
            api,
            Arc::new(Keychain),
            Arc::new(ServerHost { emitter }),
            Arc::new(SystemClock),
            Config {
                return_mode: ReturnMode::WebPage,
                ..Config::default()
            },
        )
    })
}

/// At codeg-server's startup, inside its runtime: makes the account, then
/// reads the token store and checks online, in the background.
pub fn start_server(emitter: EventEmitter) {
    let account = server_account_service(emitter);
    tokio::spawn(async move { account.startup().await });
}

/// codeg-server's side of the account.
struct ServerHost {
    emitter: EventEmitter,
}

impl Host for ServerHost {
    fn announce(&self, event: &SrnAccountChanged) {
        emit_event(&self.emitter, ACCOUNT_CHANGED_EVENT, event);
    }

    /// A server has no browser of its own: its sign-in is opened by the
    /// web page that asked for it.
    fn open_url(&self, _url: &str) -> Result<(), ()> {
        Err(())
    }

    fn bring_to_front(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::event_bridge::WebEventBroadcaster;

    #[tokio::test]
    async fn the_server_s_account_changes_reach_its_web_clients() {
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let host = ServerHost {
            emitter: EventEmitter::test_web_only(broadcaster.clone()),
        };
        host.announce(&SrnAccountChanged {
            status: "signedOut",
            account: None,
        });
        let event = events.recv().await.unwrap();
        assert_eq!(event.channel, ACCOUNT_CHANGED_EVENT);
        assert!(host.open_url("https://spacering.net/authorize/").is_err());
    }
}
