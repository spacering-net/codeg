//! The settings form's backend (extensions plan §8.2 "扩展设置", "设置密钥",
//! "表单写入"): what `extensions_settings_*` call.
//!
//! Owner after wave 0: U4.
//!
//! Every read and write goes through the installer's `SettingsAccess`, which
//! holds the instance's lifecycle lock, checks the record or link generation
//! the form was read at (`SettingsTarget`), refuses ids waiting for their
//! uninstall cleanup, records new secret keys in the secret key index before
//! writing them, and tells the running process (`settings/changed`). The
//! eligibility re-check after a repair (activating an extension whose settings
//! now fit) also happens inside `SettingsAccess`'s writes (the installer's,
//! deltas D79), not here. This module adds what the form needs on top: it
//! refuses to hand a secret value to the store unless the key is a secret
//! field of the schema the form was read against, and wraps the value so it
//! cannot be printed. "Reset to defaults" is the installer's own
//! (`ExtensionInstaller::reset_settings`).

use std::sync::Arc;

use codeg_extension::ids::InstanceId;
use codeg_extension::settings::{
    SecretValue, SettingKey, SettingsAccess, SettingsError, SettingsTarget, SettingsView,
};
use serde_json::{Map, Value};

/// The settings form's backend. One per host.
pub struct SettingsForm {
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
        self.settings.view(instance).await
    }

    /// Replaces the non-secret values (`extensions_settings_save`). Allowed
    /// while the extension "needs settings repair". Returns the new view.
    ///
    /// The values are checked by `SettingsAccess::write_values`, under the
    /// instance's lifecycle lock, against the generation in `target`.
    ///
    /// Errors: `Stale` (re-read), `Invalid`, `PendingCleanup`, `NotFound`.
    pub async fn save(
        &self,
        instance: &InstanceId,
        target: &SettingsTarget,
        values: Map<String, Value>,
    ) -> Result<SettingsView, SettingsError> {
        let result = self.settings.write_values(instance, target, values).await;
        if let Err(SettingsError::Stale { .. }) = &result {
            tracing::debug!(
                target: "codeg_lib::extensions::settings_form",
                instance = %instance,
                "[extensions] refused a stale settings write; the form must re-read"
            );
        }
        result
    }

    /// Sets (`Some`) or clears (`None`) one secret field
    /// (`extensions_settings_set_secret`). The value is never echoed or
    /// logged: the returned view only lists which secret keys are set.
    ///
    /// The key must be a `secret: true` field of the schema at `target`; the
    /// form's view is re-read first so a value is never handed to the store
    /// for a plain field or for a schema the form was not showing.
    /// `SettingsAccess::write_secret` checks the generation again under the
    /// lifecycle lock.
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
        // Wrap first: from here on the value only exists behind a redacting
        // `Debug`, whatever path returns early.
        let value = value.map(SecretValue::new);
        let current = self.settings.view(instance).await?;
        if current.target != *target {
            tracing::debug!(
                target: "codeg_lib::extensions::settings_form",
                instance = %instance,
                "[extensions] refused a stale secret write; the form must re-read"
            );
            return Err(SettingsError::Stale {
                expected: *target,
                current: current.target,
            });
        }
        let is_secret = current
            .schema
            .as_ref()
            .and_then(|schema| schema.field(key.as_str()))
            .is_some_and(|field| field.secret);
        if !is_secret {
            return Err(SettingsError::NotASecret {
                key: key.as_str().to_owned(),
            });
        }
        let cleared = value.is_none();
        let view = self
            .settings
            .write_secret(instance, target, key, value)
            .await?;
        tracing::debug!(
            target: "codeg_lib::extensions::settings_form",
            instance = %instance,
            key = %key,
            cleared,
            "[extensions] wrote a settings secret"
        );
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use codeg_extension::ids::{LinkGeneration, RecordGeneration};
    use codeg_extension::manifest::SettingsSchema;
    use codeg_extension::settings::SettingsProblem;
    use codeg_extension::testing::instance;
    use codeg_extension::testing::settings::{has_issue, FakeSettingsAccess, SettingsCall};
    use serde_json::json;

    fn schema() -> SettingsSchema {
        serde_json::from_value(json!({
            "version": 1,
            "fields": [
                { "key": "token", "type": "string", "secret": true, "title": { "en": "Token" } },
                { "key": "team", "type": "string", "enum": ["a", "b"], "default": "a", "title": { "en": "Team" } },
                { "key": "limit", "type": "integer", "min": 1, "max": 10, "title": { "en": "Limit" } },
                { "key": "name", "type": "string", "required": true, "title": { "en": "Name" } }
            ]
        }))
        .expect("schema")
    }

    fn installed(generation: u64) -> SettingsTarget {
        SettingsTarget::Installed {
            record: RecordGeneration::new(generation),
        }
    }

    fn linked(generation: u64) -> SettingsTarget {
        SettingsTarget::Dev {
            link: LinkGeneration::new(generation),
        }
    }

    fn values(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("object")
    }

    fn key(name: &str) -> SettingKey {
        SettingKey::new(name).expect("key")
    }

    fn form_over(fake: &Arc<FakeSettingsAccess>) -> Arc<SettingsForm> {
        let access: Arc<dyn SettingsAccess> = fake.clone();
        SettingsForm::new(access)
    }

    #[tokio::test]
    async fn settings_form_view_passes_through_the_access() {
        let fake = Arc::new(FakeSettingsAccess::new());
        let id = instance("acme.board");
        fake.add_instance(id.clone(), installed(3), Some(schema()));
        fake.set_values(&id, values(json!({ "name": "n", "limit": 4 })));
        fake.set_secret(&id, "token", "s3cr3t");
        let form = form_over(&fake);

        let view = form.view(&id).await.expect("view");
        assert_eq!(view.instance, id);
        assert_eq!(view.target, installed(3));
        assert_eq!(view.schema, Some(schema()));
        assert_eq!(view.values, values(json!({ "name": "n", "limit": 4 })));
        assert!(view.set_secret_keys.contains("token"));
        assert!(view.issues.is_empty());
        assert_eq!(fake.calls(), vec![SettingsCall::View(id.clone())]);

        let missing = form
            .view(&instance("acme.other"))
            .await
            .expect_err("not installed");
        assert!(matches!(missing, SettingsError::NotFound { .. }));
    }

    #[tokio::test]
    async fn settings_form_save_with_stale_target_is_refused() {
        let fake = Arc::new(FakeSettingsAccess::new());
        let id = instance("acme.board");
        fake.add_instance(id.clone(), installed(1), Some(schema()));
        fake.move_target(&id, installed(2));
        let form = form_over(&fake);

        let error = form
            .save(&id, &installed(1), values(json!({ "name": "n" })))
            .await
            .expect_err("stale");
        match error {
            SettingsError::Stale { expected, current } => {
                assert_eq!(expected, installed(1));
                assert_eq!(current, installed(2));
            }
            other => panic!("expected Stale, got {other:?}"),
        }
        assert_eq!(fake.values(&id), Some(Map::new()), "nothing written");

        let saved = form
            .save(&id, &installed(2), values(json!({ "name": "n" })))
            .await
            .expect("current target");
        assert_eq!(saved.values, values(json!({ "name": "n" })));
    }

    #[tokio::test]
    async fn settings_form_save_allowed_while_needing_repair() {
        let fake = Arc::new(FakeSettingsAccess::new());
        let id = instance("acme.board");
        fake.add_instance(id.clone(), installed(1), Some(schema()));
        // As a new revision with a tighter schema would leave them.
        fake.set_values(&id, values(json!({ "limit": 11, "team": "c" })));
        let form = form_over(&fake);

        let before = form.view(&id).await.expect("view");
        assert!(before.needs_repair());
        assert!(has_issue(
            &before.issues,
            "limit",
            &SettingsProblem::AboveMax {
                max: serde_json::Number::from(10)
            }
        ));
        assert!(has_issue(
            &before.issues,
            "team",
            &SettingsProblem::NotAllowed
        ));
        assert!(has_issue(
            &before.issues,
            "name",
            &SettingsProblem::Required
        ));

        let fixed = values(json!({ "limit": 5, "team": "b", "name": "n" }));
        let after = form
            .save(&id, &before.target, fixed.clone())
            .await
            .expect("repair write");
        assert!(!after.needs_repair(), "issues left: {:?}", after.issues);
        assert_eq!(after.values, fixed);
        assert_eq!(fake.values(&id), Some(fixed));
    }

    #[tokio::test]
    async fn settings_form_set_secret_never_echoes_the_value() {
        let fake = Arc::new(FakeSettingsAccess::new());
        let id = instance("acme.board");
        fake.add_instance(id.clone(), installed(1), Some(schema()));
        let form = form_over(&fake);

        let view = form
            .set_secret(&id, &installed(1), &key("token"), Some("s3cr3t".to_owned()))
            .await
            .expect("set");
        assert!(view.set_secret_keys.contains("token"));
        assert!(!view.values.contains_key("token"));
        let wire = serde_json::to_string(&view).expect("serialize");
        assert!(
            !wire.contains("s3cr3t"),
            "the view echoed the secret: {wire}"
        );
        assert!(!format!("{view:?}").contains("s3cr3t"));
        assert!(!format!("{:?}", fake.calls()).contains("s3cr3t"));
        assert_eq!(fake.secret(&id, "token").as_deref(), Some("s3cr3t"));

        let cleared = form
            .set_secret(&id, &installed(1), &key("token"), None)
            .await
            .expect("clear");
        assert!(!cleared.set_secret_keys.contains("token"));
        assert_eq!(fake.secret(&id, "token"), None);
        assert!(fake.calls().contains(&SettingsCall::WriteSecret {
            instance: id.clone(),
            expected: installed(1),
            key: key("token"),
            cleared: true,
        }));
    }

    #[tokio::test]
    async fn settings_form_set_secret_on_non_secret_field_is_refused() {
        let fake = Arc::new(FakeSettingsAccess::new());
        let id = instance("acme.board");
        fake.add_instance(id.clone(), installed(1), Some(schema()));
        let form = form_over(&fake);

        for name in ["team", "unknown"] {
            let error = form
                .set_secret(&id, &installed(1), &key(name), Some("s3cr3t".to_owned()))
                .await
                .expect_err("not a secret");
            match error {
                SettingsError::NotASecret { key } => assert_eq!(key, name),
                other => panic!("expected NotASecret, got {other:?}"),
            }
        }
        assert!(
            !fake
                .calls()
                .iter()
                .any(|call| matches!(call, SettingsCall::WriteSecret { .. })),
            "the value reached the store"
        );
        assert_eq!(fake.secret(&id, "team"), None);
    }

    #[tokio::test]
    async fn settings_form_dev_link_target_uses_link_generation() {
        let fake = Arc::new(FakeSettingsAccess::new());
        let id = instance("dev:acme.board");
        fake.add_instance(id.clone(), linked(1), Some(schema()));
        let form = form_over(&fake);

        let view = form.view(&id).await.expect("view");
        assert_eq!(view.target, linked(1));
        let saved = form
            .save(&id, &view.target, values(json!({ "name": "n" })))
            .await
            .expect("written");
        assert_eq!(saved.values, values(json!({ "name": "n" })));
        form.set_secret(&id, &linked(1), &key("token"), Some("v".to_owned()))
            .await
            .expect("secret written");

        // The link is re-created: the old link generation is stale.
        fake.move_target(&id, linked(2));
        assert!(matches!(
            form.save(&id, &linked(1), values(json!({ "name": "m" })))
                .await
                .expect_err("stale save"),
            SettingsError::Stale { .. }
        ));
        assert!(matches!(
            form.set_secret(&id, &linked(1), &key("token"), None)
                .await
                .expect_err("stale secret"),
            SettingsError::Stale { .. }
        ));
        // An installed-record generation never matches a link.
        assert!(matches!(
            form.save(&id, &installed(2), values(json!({ "name": "m" })))
                .await
                .expect_err("wrong kind"),
            SettingsError::Stale { .. }
        ));
        assert_eq!(fake.values(&id), Some(values(json!({ "name": "n" }))));
        assert_eq!(fake.secret(&id, "token").as_deref(), Some("v"));
    }
}
