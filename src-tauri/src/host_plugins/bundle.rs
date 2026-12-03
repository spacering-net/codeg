use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::common::{catalog_error, invalid};
use super::manifest::{Manifest, RpcContracts};
use super::runtime::{Bytecode, MAX_MODULE_BYTES};
use super::timeline;
use crate::app_error::AppCommandError;

pub(super) const MAX_CLIENT_HTML_BYTES: usize = 256 * 1024;

#[derive(Debug, Default)]
pub(super) struct BundleAssets {
    pub server_code: Option<Arc<str>>,
    pub client_html: Option<Arc<str>>,
    pub bytecode: Option<Bytecode>,
    pub rpc: RpcContracts,
    pub event_contracts: super::services::EventContracts,
    pub timeline_renderers: timeline::Renderers,
    pub review_fingerprint: String,
}

impl BundleAssets {
    pub fn prepare(
        manifest: &Manifest,
        server_code: Option<Arc<str>>,
        client_html: Option<Arc<str>>,
    ) -> Result<Self, AppCommandError> {
        let bytecode = match (&manifest.server, &server_code) {
            (Some(server), Some(code)) => Some(Bytecode::compile(&server.entry, code)?),
            (None, None) => None,
            _ => return Err(invalid("Plugin server module is missing or unexpected")),
        };
        match (&manifest.client, &client_html) {
            (Some(_), Some(html))
                if html.len() <= MAX_CLIENT_HTML_BYTES
                    && !html.trim().is_empty()
                    && !html.contains('\0') => {}
            (None, None) => {}
            _ => return Err(invalid("Plugin client module is missing or invalid")),
        }
        debug_assert!(server_code
            .as_ref()
            .is_none_or(|code| code.len() <= MAX_MODULE_BYTES));
        // Hash the parsed definition, including launch recipes, together with
        // the exact reviewed module contents. JSON frames the three fields.
        let mut reviewed = serde_json::to_value((
            manifest,
            server_code.as_deref(),
            client_html.as_deref(),
        ))
        .map_err(|error| catalog_error(&error.to_string()))?;
        reviewed.sort_all_objects();
        let review_fingerprint = format!("{:x}", Sha256::digest(reviewed.to_string().as_bytes()));
        Ok(Self {
            server_code,
            client_html,
            bytecode,
            rpc: manifest.compile_rpc()?,
            event_contracts: super::services::compile_events(manifest).map_err(invalid)?,
            timeline_renderers: manifest.compile_timeline_renderers().map_err(invalid)?,
            review_fingerprint,
        })
    }

    pub fn has_files(&self) -> bool {
        self.server_code.is_some() || self.client_html.is_some()
    }

    pub fn same_files(&self, next: &Self) -> bool {
        self.server_code == next.server_code && self.client_html == next.client_html
    }
}

#[derive(Clone, Debug)]
pub(super) struct PluginBundle {
    pub manifest: Manifest,
    pub assets: Arc<BundleAssets>,
}

impl PluginBundle {
    pub fn manifest_only(manifest: Manifest) -> Result<Self, AppCommandError> {
        if manifest.server.is_some() || manifest.client.is_some() {
            return Err(invalid("Review the plugin source to install its modules"));
        }
        Self::prepare(manifest, None, None)
    }

    pub fn prepare(
        manifest: Manifest,
        code: Option<String>,
        html: Option<String>,
    ) -> Result<Self, AppCommandError> {
        let assets = BundleAssets::prepare(&manifest, code.map(Into::into), html.map(Into::into))?;
        Ok(Self {
            manifest,
            assets: Arc::new(assets),
        })
    }
}
