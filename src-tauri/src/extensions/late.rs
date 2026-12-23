//! Late-bound relays: the edges of the component graph that would close a
//! cycle at construction time (see the module docs of `extensions`). Each
//! relay is handed to the component that calls through it, and bound to its
//! target once, at the end of `ExtensionHost::new`.
//!
//! A relay holds its target weakly: the target (the gateway, the installer)
//! reaches the coordinator, which holds the transport and the dev folder
//! watcher, which hold the relays. A strong edge would close that cycle and
//! keep the whole host, with its database pool and Codeg's managers, alive
//! after the last `ExtensionHost` is dropped. The host owns the targets; once
//! they are gone a relay answers as if it had never been bound.
//!
//! Owner: integrator (real implementation, not a skeleton).

use std::sync::{Arc, OnceLock, Weak};

use async_trait::async_trait;
use codeg_extension::runtime::{
    CallContext, DevLinkReload, DevLinkReloadRequest, InboundDispatcher,
};
use codeg_extension::{ExtError, InstanceId};
use codeg_harness::harness::extensions::ExtensionInstaller;
use serde_json::Value;

/// The gateway, as the transport sees it before the gateway exists.
pub struct LateDispatcher {
    target: OnceLock<Weak<dyn InboundDispatcher>>,
}

impl LateDispatcher {
    /// An unbound relay.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            target: OnceLock::new(),
        })
    }

    /// Binds the relay to `target`, held weakly: the caller keeps it alive.
    /// The first call wins; later ones are ignored.
    pub fn bind(&self, target: &Arc<dyn InboundDispatcher>) {
        let _ = self.target.set(Arc::downgrade(target));
    }

    fn target(&self) -> Option<Arc<dyn InboundDispatcher>> {
        self.target.get().and_then(Weak::upgrade)
    }
}

#[async_trait]
impl InboundDispatcher for LateDispatcher {
    async fn dispatch(
        &self,
        ctx: CallContext,
        method: &str,
        params: Value,
    ) -> Result<Value, ExtError> {
        match self.target() {
            Some(target) => target.dispatch(ctx, method, params).await,
            None if self.target.get().is_some() => {
                Err(ExtError::unavailable("Codeg is shutting down"))
            }
            None => Err(ExtError::unavailable("Codeg is still starting")),
        }
    }

    async fn notify(&self, ctx: CallContext, method: &str, params: Value) {
        if let Some(target) = self.target() {
            target.notify(ctx, method, params).await;
        }
    }
}

/// The installer's reload handling, as the dev folder watcher sees it before
/// the installer exists.
pub struct LateDevLinkReload {
    target: OnceLock<Weak<dyn DevLinkReload>>,
}

impl LateDevLinkReload {
    /// An unbound relay.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            target: OnceLock::new(),
        })
    }

    /// Binds the relay to `target`, held weakly: the caller keeps it alive.
    /// The first call wins; later ones are ignored.
    pub fn bind(&self, target: &Arc<dyn DevLinkReload>) {
        let _ = self.target.set(Arc::downgrade(target));
    }
}

impl DevLinkReload for LateDevLinkReload {
    fn request_reload(&self, request: DevLinkReloadRequest) {
        match self.target.get().and_then(Weak::upgrade) {
            Some(target) => target.request_reload(request),
            None => tracing::debug!(
                target: "codeg_lib::extensions::runtime",
                extension = %request.extension,
                "[extensions] dropped a dev reload request: the installer is not bound or is gone"
            ),
        }
    }
}

/// The installer's memory of whether pages stay mounted, as the contribution
/// store sees it before the installer exists.
#[derive(Default)]
pub struct LateKeepPages {
    target: OnceLock<Weak<ExtensionInstaller>>,
}

impl LateKeepPages {
    /// An unbound relay.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Binds the relay to `target`, held weakly: the caller keeps it alive.
    /// The first call wins; later ones are ignored.
    pub fn bind(&self, target: &Arc<ExtensionInstaller>) {
        let _ = self.target.set(Arc::downgrade(target));
    }

    /// What the user chose for `instance`
    /// (`ExtensionInstaller::keep_pages_alive`); `None` while unbound.
    pub fn choice(&self, instance: &InstanceId) -> Option<bool> {
        self.target.get()?.upgrade()?.keep_pages_alive(instance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_extension::testing::{activation, process_call, FakeDevLinkReload, FakeDispatcher};

    #[test]
    fn late_reload_forwards_once_bound() {
        let relay = LateDevLinkReload::new();
        let request = DevLinkReloadRequest {
            extension: "acme.board".parse().expect("valid id"),
            generation: codeg_extension::LinkGeneration::from(1),
            changed: Vec::new(),
        };
        relay.request_reload(request.clone());
        let fake = FakeDevLinkReload::new();
        let target: Arc<dyn DevLinkReload> = fake.clone();
        relay.bind(&target);
        relay.request_reload(request.clone());
        assert_eq!(fake.requests(), vec![request.clone()]);

        // Held weakly: once the target is gone the request is dropped.
        drop(target);
        let weak = Arc::downgrade(&fake);
        drop(fake);
        assert!(weak.upgrade().is_none());
        relay.request_reload(request);
    }

    #[tokio::test]
    async fn late_dispatcher_is_unavailable_until_bound() {
        let relay = LateDispatcher::new();
        let ctx = process_call(activation("acme.board", "a1"));
        let error = relay
            .dispatch(ctx.clone(), "log", Value::Null)
            .await
            .expect_err("unbound");
        assert!(error.is(codeg_extension::ExtErrorCode::Unavailable));
        let target: Arc<dyn InboundDispatcher> = FakeDispatcher::new();
        relay.bind(&target);
        let _ = relay
            .dispatch(ctx.clone(), "storage/keys", Value::Null)
            .await;

        // Held weakly: once the target is gone calls are unavailable again.
        drop(target);
        let error = relay
            .dispatch(ctx, "log", Value::Null)
            .await
            .expect_err("target dropped");
        assert!(error.is(codeg_extension::ExtErrorCode::Unavailable));
    }
}
