//! Late-bound relays: the two edges of the component graph that would close a
//! cycle at construction time (see the module docs of `extensions`). Each
//! relay is handed to the component that calls through it, and bound to its
//! target once, at the end of `ExtensionHost::new`.
//!
//! Owner: integrator (real implementation, not a skeleton).

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use codeg_extension::runtime::{
    CallContext, DevLinkReload, DevLinkReloadRequest, InboundDispatcher,
};
use codeg_extension::ExtError;
use serde_json::Value;

/// The gateway, as the transport sees it before the gateway exists.
pub struct LateDispatcher {
    target: OnceLock<Arc<dyn InboundDispatcher>>,
}

impl LateDispatcher {
    /// An unbound relay.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            target: OnceLock::new(),
        })
    }

    /// Binds the relay. The first call wins; later ones are ignored.
    pub fn bind(&self, target: Arc<dyn InboundDispatcher>) {
        let _ = self.target.set(target);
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
        match self.target.get() {
            Some(target) => target.dispatch(ctx, method, params).await,
            None => Err(ExtError::unavailable("Codeg is still starting")),
        }
    }

    async fn notify(&self, ctx: CallContext, method: &str, params: Value) {
        if let Some(target) = self.target.get() {
            target.notify(ctx, method, params).await;
        }
    }
}

/// The installer's reload handling, as the dev folder watcher sees it before
/// the installer exists.
pub struct LateDevLinkReload {
    target: OnceLock<Arc<dyn DevLinkReload>>,
}

impl LateDevLinkReload {
    /// An unbound relay.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            target: OnceLock::new(),
        })
    }

    /// Binds the relay. The first call wins; later ones are ignored.
    pub fn bind(&self, target: Arc<dyn DevLinkReload>) {
        let _ = self.target.set(target);
    }
}

impl DevLinkReload for LateDevLinkReload {
    fn request_reload(&self, request: DevLinkReloadRequest) {
        match self.target.get() {
            Some(target) => target.request_reload(request),
            None => tracing::debug!(
                target: "codeg_lib::extensions::runtime",
                extension = %request.extension,
                "[extensions] dropped a dev reload request before the installer was bound"
            ),
        }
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
        relay.bind(fake.clone());
        relay.request_reload(request.clone());
        assert_eq!(fake.requests(), vec![request]);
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
        relay.bind(FakeDispatcher::new());
        let _ = relay.dispatch(ctx, "storage/keys", Value::Null).await;
    }
}
