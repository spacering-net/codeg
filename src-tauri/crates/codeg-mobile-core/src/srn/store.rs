//! What the app keeps of SpaceRing besides the access token (which goes to
//! the secure store, [`TOKEN_KEY`]): `srn.json` in its data directory, with
//! the installation ID and the last valid relay region configuration.
//!
//! The installation ID is made once and kept, so SpaceRing lists this
//! phone's sign-ins as one installation. The region configuration is
//! fetched with the computer list and kept when it is valid and not older
//! than the one kept; pairing uses it when SpaceRing's copy cannot be had.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use codeg_relay_proto::{validate_regions, RegionRules, RegionsConfig};
use rand::RngCore;
use serde::{Deserialize, Serialize};

use super::SrnError;

/// The secure store's key of the SpaceRing access token.
pub const TOKEN_KEY: &str = "srn/access-token";

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SrnFile {
    #[serde(default)]
    installation_id: Option<String>,
    #[serde(default)]
    regions: Option<RegionsConfig>,
}

pub struct SrnStore {
    path: PathBuf,
    file: Mutex<SrnFile>,
}

impl std::fmt::Debug for SrnStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SrnStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// What SpaceRing takes as an installation ID: 16–128 URL-safe characters.
fn is_installation_id(id: &str) -> bool {
    (16..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl SrnStore {
    /// Reads `path`; a missing or unreadable file starts empty. A kept
    /// region configuration that no longer passes `rules` is dropped.
    pub fn load(path: impl Into<PathBuf>, rules: &RegionRules) -> Self {
        let path = path.into();
        let mut file: SrnFile = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if file
            .regions
            .as_ref()
            .is_some_and(|config| validate_regions(config, rules).is_err())
        {
            file.regions = None;
        }
        if file
            .installation_id
            .as_deref()
            .is_some_and(|id| !is_installation_id(id))
        {
            file.installation_id = None;
        }
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// This installation's ID, made and kept the first time it is asked for.
    pub fn installation_id(&self) -> Result<String, SrnError> {
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = &file.installation_id {
            return Ok(id.clone());
        }
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        let id = URL_SAFE_NO_PAD.encode(bytes);
        file.installation_id = Some(id.clone());
        self.save(&file)?;
        Ok(id)
    }

    /// The region configuration kept.
    pub fn regions(&self) -> Option<RegionsConfig> {
        self.file
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .regions
            .clone()
    }

    /// Keeps `config` (already validated) unless the one kept is newer.
    /// Returns the configuration in effect afterwards.
    pub fn keep_regions(&self, config: RegionsConfig) -> RegionsConfig {
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(kept) = &file.regions {
            if kept.rev > config.rev {
                return kept.clone();
            }
            if *kept == config {
                return config;
            }
        }
        file.regions = Some(config.clone());
        if let Err(err) = self.save(&file) {
            // Still used for this run; fetched again next time.
            tracing::warn!(
                target: "codeg_mobile::srn",
                "could not keep the region configuration: {err}"
            );
        }
        config
    }

    fn save(&self, file: &SrnFile) -> Result<(), SrnError> {
        let bytes = serde_json::to_vec(file).map_err(|err| SrnError::Storage(err.to_string()))?;
        crate::secrets::write_private_atomically(&self.path, &bytes)
            .map_err(|err| SrnError::Storage(format!("{}: {err}", self.path.display())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_relay_proto::{Region, RegionNode};

    fn config(rev: u64) -> RegionsConfig {
        RegionsConfig {
            v: 1,
            rev,
            regions: vec![Region {
                id: "kr".into(),
                name: "Korea".into(),
                names: Default::default(),
                api: "https://spacering.net".into(),
                shell_domain: "kr.relay.codeg.app".into(),
                nodes: vec![RegionNode {
                    id: "kr-1".into(),
                    url: "https://kr-1.relay.codeg.app".into(),
                    weight: 1,
                }],
                retired: false,
            }],
        }
    }

    #[test]
    fn the_installation_id_is_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("srn.json");
        let rules = RegionRules::production();
        let store = SrnStore::load(&path, &rules);
        let id = store.installation_id().unwrap();
        assert!(is_installation_id(&id));
        assert_eq!(store.installation_id().unwrap(), id);
        assert_eq!(SrnStore::load(&path, &rules).installation_id().unwrap(), id);
    }

    #[test]
    fn a_newer_region_configuration_replaces_the_kept_one_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("srn.json");
        let rules = RegionRules::production();
        let store = SrnStore::load(&path, &rules);
        assert_eq!(store.keep_regions(config(3)).rev, 3);
        assert_eq!(store.keep_regions(config(2)).rev, 3);
        assert_eq!(store.keep_regions(config(4)).rev, 4);
        assert_eq!(SrnStore::load(&path, &rules).regions().unwrap().rev, 4);
    }

    #[test]
    fn a_kept_configuration_that_fails_the_rules_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("srn.json");
        let mut bad = config(5);
        bad.regions[0].nodes[0].url = "https://evil.example".into();
        let json = serde_json::json!({ "installationId": "short", "regions": bad });
        std::fs::write(&path, json.to_string()).unwrap();
        let store = SrnStore::load(&path, &RegionRules::production());
        assert!(store.regions().is_none());
        // A malformed installation ID is made anew.
        assert_ne!(store.installation_id().unwrap(), "short");
    }
}
