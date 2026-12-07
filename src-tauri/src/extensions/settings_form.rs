//! The settings form's backend (extensions plan §8.2 "扩展设置", "设置密钥",
//! "表单写入"): what `extensions_settings_*` call.
//!
//! Owner after wave 0: U4.
//!
//! Every read and write goes through the installer's `SettingsAccess`, which
//! holds the instance's lifecycle lock, checks the record or link generation
//! the form was read at (`SettingsTarget`), refuses ids waiting for their
//! uninstall cleanup, records new secret keys in the secret key index before
//! writing them, and tells the running process (`settings/changed`). This
//! module adds what the form needs on top: the secret value wrapper, and the
//! eligibility re-check after a repair. "Reset to defaults" is the
//! installer's own (`ExtensionInstaller::reset_settings`).

use std::sync::Arc;

use codeg_extension::ids::InstanceId;
use codeg_extension::settings::{
    SettingKey, SettingsAccess, SettingsError, SettingsTarget, SettingsView,
};
use codeg_extension::ExtError;
use serde_json::{Map, Value};

/// The settings form's backend. One per host.
pub struct SettingsForm {
    // Skeleton (U4): read once the form is implemented.
    #[allow(dead_code)]
    settings: Arc<dyn SettingsAccess>,
}

impl SettingsForm {
    /// A form over the installer's settings.
    pub fn new(settings: Arc<dyn SettingsAccess>) -> Arc<Self> {
        Arc::new(Self { settings })
    }

    /// The form (`extensions_settings_get`): schema, non-secret values, set
    /// secret keys, problems, and the generation to write against.
    ///
    /// Errors: `SettingsError::NotFound`.
    pub async fn view(&self, instance: &InstanceId) -> Result<SettingsView, SettingsError> {
        // NOT_IMPLEMENTED(U4)
        let _ = instance;
        Err(ExtError::not_implemented("U4").into())
    }

    /// Replaces the non-secret values (`extensions_settings_save`). Allowed
    /// while the extension "needs settings repair". Returns the new view.
    ///
    /// Errors: `Stale` (re-read), `Invalid`, `PendingCleanup`, `NotFound`.
    pub async fn save(
        &self,
        instance: &InstanceId,
        target: &SettingsTarget,
        values: Map<String, Value>,
    ) -> Result<SettingsView, SettingsError> {
        // NOT_IMPLEMENTED(U4)
        let _ = (instance, target, values);
        Err(ExtError::not_implemented("U4").into())
    }

    /// Sets (`Some`) or clears (`None`) one secret field
    /// (`extensions_settings_set_secret`). The value is never echoed or
    /// logged.
    ///
    /// Errors: `NotASecret`, `Stale`, `PendingCleanup`, `NotFound`,
    /// `Storage`.
    pub async fn set_secret(
        &self,
        instance: &InstanceId,
        target: &SettingsTarget,
        key: &SettingKey,
        value: Option<String>,
    ) -> Result<SettingsView, SettingsError> {
        // NOT_IMPLEMENTED(U4)
        let _ = (instance, target, key, value);
        Err(ExtError::not_implemented("U4").into())
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "U4: pending"]
    async fn settings_form_view_passes_through_the_access() {
        // A FakeSettingsAccess with a schema and values: view returns them
        // with the target.
    }

    #[tokio::test]
    #[ignore = "U4: pending"]
    async fn settings_form_save_with_stale_target_is_refused() {
        // save with an old record generation: SettingsError::Stale, nothing
        // written.
    }

    #[tokio::test]
    #[ignore = "U4: pending"]
    async fn settings_form_save_allowed_while_needing_repair() {
        // A view with issues: save with fixed values succeeds and the new
        // view has no issues.
    }

    #[tokio::test]
    #[ignore = "U4: pending"]
    async fn settings_form_set_secret_never_echoes_the_value() {
        // set_secret("token", Some("s3cr3t")): the returned view lists token
        // in set_secret_keys and its JSON contains no "s3cr3t"; clearing
        // removes it.
    }

    #[tokio::test]
    #[ignore = "U4: pending"]
    async fn settings_form_set_secret_on_non_secret_field_is_refused() {
        // set_secret on a plain string field: NotASecret.
    }

    #[tokio::test]
    #[ignore = "U4: pending"]
    async fn settings_form_dev_link_target_uses_link_generation() {
        // dev:acme.board with SettingsTarget::Dev at the current link
        // generation: written; after a relink with a new generation: Stale.
    }
}
