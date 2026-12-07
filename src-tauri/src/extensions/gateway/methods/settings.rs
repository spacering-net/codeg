//! The extension's settings (plan §6.2 `settings/get`, §3.2).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::storage::{SettingsGetParams, SettingsValues};
use codeg_extension::runtime::RunMode;
use codeg_extension::settings::SecretInclusion;
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `settings/get`. The caller's settings through `SettingsAccess::resolve`: with secret values in normal mode, without in migrate mode.
///
/// A migrating process's `settings/get` is served by the gateway itself
/// (it has no published activation), so this normally sees normal mode; the
/// migrate-mode branch stays as a second guard that no secret value reaches
/// a migration.
///
/// `keys` keeps only those settings (a key without a value and without a
/// default stays absent). Errors: those of `SettingsAccess::resolve`
/// (`not_found` when the instance has no settings record, `internal` when
/// the store fails). Secret values never reach an error or a log line.
pub async fn get(cx: &MethodContext<'_>, params: SettingsGetParams) -> ExtResult<SettingsValues> {
    let secrets = if cx.call.mode == RunMode::Migrate {
        SecretInclusion::Exclude
    } else {
        SecretInclusion::Include
    };
    let mut values = cx
        .deps
        .settings
        .resolve(cx.instance(), secrets)
        .await
        .map_err(ExtError::from)?;
    if let Some(keys) = params.keys.as_ref() {
        values.retain(|key, _| keys.iter().any(|wanted| wanted.as_str() == key));
    }
    Ok(SettingsValues { values })
}

#[cfg(test)]
mod tests {
    use codeg_extension::api::storage::SettingsGetParams;
    use codeg_extension::ids::RecordGeneration;
    use codeg_extension::manifest::SettingsSchema;
    use codeg_extension::runtime::RunMode;
    use codeg_extension::settings::{SecretInclusion, SettingKey, SettingsTarget};
    use codeg_extension::testing::instance;
    use codeg_extension::testing::settings::SettingsCall;
    use serde_json::json;

    use crate::extensions::gateway::testkit::{fixture, GatewayFixture};

    fn schema() -> SettingsSchema {
        serde_json::from_value(json!({
            "version": 1,
            "fields": [
                { "key": "token", "type": "string", "secret": true, "title": { "en": "Token" } },
                { "key": "team", "type": "string", "default": "a", "title": { "en": "Team" } },
                { "key": "limit", "type": "integer", "title": { "en": "Limit" } }
            ]
        }))
        .expect("schema")
    }

    /// `acme.board` with a stored `limit`, the default `team` and the
    /// secret `token`.
    fn seed(fx: &GatewayFixture) {
        let board = instance("acme.board");
        fx.settings.add_instance(
            board.clone(),
            SettingsTarget::Installed {
                record: RecordGeneration::new(1),
            },
            Some(schema()),
        );
        fx.settings.set_values(
            &board,
            json!({ "limit": 5 }).as_object().cloned().expect("object"),
        );
        fx.settings.set_secret(&board, "token", "s3cret");
    }

    fn resolves(fx: &GatewayFixture) -> Vec<SecretInclusion> {
        fx.settings
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                SettingsCall::Resolve { instance, secrets } => {
                    assert_eq!(instance, codeg_extension::testing::instance("acme.board"));
                    Some(secrets)
                }
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn methods_settings_get_resolves_with_secrets_in_normal_mode() {
        // A FakeSettingsAccess: get returns values over defaults with secret values.
        let fx = fixture().await;
        seed(&fx);
        let board = fx.activate("acme.board", &[]);
        let call = fx.call(&board);
        let cx = fx.method_cx(&call);

        let all = super::get(&cx, SettingsGetParams::default())
            .await
            .expect("settings");
        assert_eq!(all.values.get("limit"), Some(&json!(5)));
        assert_eq!(all.values.get("team"), Some(&json!("a")), "the default");
        assert_eq!(all.values.get("token"), Some(&json!("s3cret")));

        let some = super::get(
            &cx,
            SettingsGetParams {
                keys: Some(vec![
                    SettingKey::new("token").expect("key"),
                    SettingKey::new("missing").expect("key"),
                ]),
            },
        )
        .await
        .expect("settings");
        assert_eq!(some.values.len(), 1);
        assert_eq!(some.values.get("token"), Some(&json!("s3cret")));

        assert_eq!(
            resolves(&fx),
            vec![SecretInclusion::Include, SecretInclusion::Include]
        );
    }

    #[tokio::test]
    async fn methods_settings_get_in_migrate_mode_has_no_secrets() {
        // mode Migrate: the resolve call asks SecretInclusion::Exclude.
        let fx = fixture().await;
        seed(&fx);
        let board = fx.activate("acme.board", &[]);
        let mut call = fx.call(&board);
        call.mode = RunMode::Migrate;
        let cx = fx.method_cx(&call);

        let values = super::get(&cx, SettingsGetParams::default())
            .await
            .expect("settings");
        assert_eq!(
            values.values.get("token"),
            None,
            "no secret while migrating"
        );
        assert_eq!(values.values.get("limit"), Some(&json!(5)));
        assert_eq!(resolves(&fx), vec![SecretInclusion::Exclude]);
    }
}
