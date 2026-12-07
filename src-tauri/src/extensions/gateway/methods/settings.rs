//! The extension's settings (plan §6.2 `settings/get`, §3.2).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::storage::{SettingsGetParams, SettingsValues};
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `settings/get`. The caller's settings through `SettingsAccess::resolve`: with secret values in normal mode, without in migrate mode.
pub async fn get(cx: &MethodContext<'_>, params: SettingsGetParams) -> ExtResult<SettingsValues> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_settings_get_resolves_with_secrets_in_normal_mode() {
        // A FakeSettingsAccess: get returns values over defaults with secret values.
    }

    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_settings_get_in_migrate_mode_has_no_secrets() {
        // mode Migrate: the resolve call asks SecretInclusion::Exclude.
    }
}
