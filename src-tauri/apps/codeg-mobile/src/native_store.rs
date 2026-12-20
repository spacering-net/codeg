//! The phone's own stores behind the core's traits: the Keychain / Keystore
//! for secrets, and the previous native app's data for the import
//! (`tauri-plugin-codeg-secrets`).

use base64::Engine as _;
use codeg_mobile_core::legacy::{LegacyApp, LegacyError, LegacyFormat};
use codeg_mobile_core::secrets::{SecretError, SecretStore};
use tauri::Wry;
use tauri_plugin_codeg_secrets::Secrets;

/// The secret store on a phone. Each call blocks until the platform answers
/// (milliseconds): callers already treat the store as blocking I/O and use
/// it when adding, opening or removing a computer, never per request.
pub struct NativeSecrets(pub Secrets<Wry>);

fn storage(err: tauri_plugin_codeg_secrets::Error) -> SecretError {
    SecretError::Storage(err.to_string())
}

impl SecretStore for NativeSecrets {
    fn get(&self, key: &str) -> Result<Option<String>, SecretError> {
        self.0.get(key).map_err(storage)
    }

    fn set(&self, key: &str, value: &str) -> Result<(), SecretError> {
        self.0.set(key, value).map_err(storage)
    }

    fn remove(&self, key: &str) -> Result<(), SecretError> {
        self.0.remove(key).map_err(storage)
    }
}

/// The previous native app's data, as the plugin reads it.
pub struct NativeLegacyApp(pub Secrets<Wry>);

fn read(err: tauri_plugin_codeg_secrets::Error) -> LegacyError {
    LegacyError::Read(err.to_string())
}

impl LegacyApp for NativeLegacyApp {
    fn server_list(&self) -> Result<Option<(LegacyFormat, Vec<u8>)>, LegacyError> {
        let list = self.0.legacy_list().map_err(read)?;
        let format = LegacyFormat::from_name(&list.format)
            .ok_or_else(|| LegacyError::Read(format!("unknown format {}", list.format)))?;
        let Some(data) = list.data else {
            return Ok(None);
        };
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|err| LegacyError::Read(err.to_string()))?;
        Ok(Some((format, bytes)))
    }

    fn token(&self, id: &str) -> Result<Option<String>, LegacyError> {
        self.0.legacy_token(id).map_err(read)
    }

    fn erase(&self) -> Result<(), LegacyError> {
        self.0.legacy_erase().map_err(read)
    }
}
