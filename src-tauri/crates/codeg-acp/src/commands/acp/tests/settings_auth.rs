//! Tests of the `settings_auth` area.

use super::*;
use crate::db::service::agent_instance_service::{self, NewInstance};
use crate::sources::mask::mask;

#[tokio::test]
async fn a_probe_with_a_masked_key_tries_the_stored_one() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let key = "key-test-0000a1b2";
    for (agent_type, name) in [
        (AgentType::Qoder, "QODER_PERSONAL_ACCESS_TOKEN"),
        (AgentType::Cursor, "CURSOR_API_KEY"),
    ] {
        let defaults = [agent_setting_service::AgentDefaultInput {
            agent_type,
            registry_id: agent_type.as_wire().into_owned(),
            default_sort_order: 0,
        }];
        agent_setting_service::ensure_defaults(&db.conn, &defaults)
            .await
            .expect("defaults");
        let env = serde_json::json!({ name: key }).to_string();
        agent_setting_service::update_preferences(&db.conn, agent_type, true, Some(env))
            .await
            .expect("save env");
    }

    let shown = mask(key);
    let env = qoder_probe_env(&db, Some(&shown)).await;
    assert_eq!(env["QODER_PERSONAL_ACCESS_TOKEN"], key);
    let env = cursor_probe_env(&db, Some(&shown)).await;
    assert_eq!(env["CURSOR_API_KEY"], key);
    // Of a key that is stored no longer: none is tried.
    let env = cursor_probe_env(&db, Some(&mask("key-test-0000ffff"))).await;
    assert_eq!(env["CURSOR_API_KEY"], "");
}

#[tokio::test]
async fn qoder_probe_env_materializes_the_token() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;

    // The form value wins over saved env and is trimmed.
    let env = qoder_probe_env(&db, Some("  pat-123  ")).await;
    assert_eq!(
        env.get("QODER_PERSONAL_ACCESS_TOKEN").map(String::as_str),
        Some("pat-123")
    );

    // No token on screen → present but empty, so `run_qoder_probe` strips
    // any inherited one instead of probing a credential a launch wouldn't use.
    let cleared = qoder_probe_env(&db, Some("")).await;
    assert_eq!(
        cleared.get("QODER_PERSONAL_ACCESS_TOKEN").map(String::as_str),
        Some("")
    );
    let unset = qoder_probe_env(&db, None).await;
    assert_eq!(
        unset.get("QODER_PERSONAL_ACCESS_TOKEN").map(String::as_str),
        Some("")
    );
}

#[tokio::test]
async fn cursor_probe_env_materializes_key_and_scrubs_base_url() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;

    // API-key mode: the form value wins over saved env and is trimmed; the
    // base URL is always scrubbed to empty (⇒ removed by run_cursor_probe).
    let env = cursor_probe_env(&db, Some("  my-key  ")).await;
    assert_eq!(env.get("CURSOR_API_KEY").map(String::as_str), Some("my-key"));
    assert_eq!(
        env.get("CURSOR_API_BASE_URL").map(String::as_str),
        Some("")
    );

    // Subscription passes an empty key → present but empty, so the probe
    // strips any inherited value instead of leaking it.
    let cleared = cursor_probe_env(&db, Some("")).await;
    assert_eq!(cleared.get("CURSOR_API_KEY").map(String::as_str), Some(""));
    assert_eq!(
        cleared.get("CURSOR_API_BASE_URL").map(String::as_str),
        Some("")
    );

    // No override + empty DB → key still materialized empty.
    let none = cursor_probe_env(&db, None).await;
    assert_eq!(none.get("CURSOR_API_KEY").map(String::as_str), Some(""));
    assert_eq!(
        none.get("CURSOR_API_BASE_URL").map(String::as_str),
        Some("")
    );
    // The key cursor-agent reads ahead of `CURSOR_API_KEY` is always
    // materialized empty when the saved env does not set it.
    for env in [&env, &cleared, &none] {
        assert_eq!(env.get("GROK_BUILD_API_KEY").map(String::as_str), Some(""));
    }
}

/// The key is the source's, not the settings': without it the list would be
/// that of whoever `cursor-agent login` was for.
#[tokio::test]
async fn cursor_s_models_are_read_with_the_key_a_session_runs_on() {
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let dir = tempfile::tempdir().unwrap();
    let defaults = [agent_setting_service::AgentDefaultInput {
        agent_type: AgentType::Cursor,
        registry_id: AgentType::Cursor.as_wire().into_owned(),
        default_sort_order: 0,
    }];
    agent_setting_service::ensure_defaults(&db.conn, &defaults)
        .await
        .expect("defaults");
    let none = cursor_session_env(&db, dir.path()).await.unwrap_err();
    assert!(none.to_string().contains("has no connection yet"), "{none}");

    let key = BTreeMap::from([("CURSOR_API_KEY".to_string(), "key-test-1".to_string())]);
    let new = NewInstance::key(AgentType::Cursor, "key", key);
    agent_instance_service::create(&db.conn, new).await.expect("a source");
    let env = cursor_session_env(&db, dir.path()).await.expect("its environment");
    assert_eq!(env["CURSOR_API_KEY"], "key-test-1");
    assert_eq!(env["GROK_BUILD_API_KEY"], "");
    // The settings say something else.
    let env = cursor_probe_env(&db, None).await;
    assert_eq!(env["CURSOR_API_KEY"], "");
}

#[test]
fn parse_cursor_models_reads_id_label_and_default() {
    // Verbatim shape of `cursor-agent models` (id - label [(default)]).
    let stdout = "Available models\n\n\
         auto - Auto (default)\n\
         claude-opus-4-8-high - Opus 4.8 1M\n\
         gpt-5.3-codex - Codex 5.3\n\
         claude-fable-5-thinking-high - Fable 5 1M Thinking (NO ZDR)\n";
    let (models, default_model) = parse_cursor_models(stdout);

    // The "Available models" header (has whitespace, no " - ") is skipped.
    assert_eq!(models.len(), 4);
    assert_eq!(default_model.as_deref(), Some("auto"));

    assert_eq!(models[0].id, "auto");
    assert_eq!(models[0].label, "Auto");
    assert!(models[0].is_default);

    assert_eq!(models[1].id, "claude-opus-4-8-high");
    assert_eq!(models[1].label, "Opus 4.8 1M");
    assert!(!models[1].is_default);

    // A parenthetical that isn't the default marker stays in the label.
    assert_eq!(models[3].label, "Fable 5 1M Thinking (NO ZDR)");
}

// `cursor-agent status` reports a login from token PRESENCE alone, so it
// keeps saying "authenticated" long after the access token has aged out —
// while `cursor-agent acp` refuses every `session/new` for exactly that
// token. The one thing in the status output that tells them apart is the
// `getMe` branch, and the panel's card is read off it.
#[test]
fn cursor_credential_verified_separates_a_stored_login_from_a_working_one() {
    // Real shape when the token still works.
    let working = serde_json::json!({
        "status": "authenticated",
        "isAuthenticated": true,
        "hasAccessToken": true,
        "hasRefreshToken": true,
        "userInfo": { "email": "itpkcn@gmail.com" }
    });
    assert_eq!(cursor_credential_verified(&working), Some(true));

    // Real shape when it does not: `isAuthenticated` is STILL true.
    let expired = serde_json::json!({
        "status": "authenticated",
        "isAuthenticated": true,
        "hasAccessToken": true,
        "hasRefreshToken": true,
        "message": "Logged in (unable to fetch user details)"
    });
    assert_eq!(cursor_credential_verified(&expired), Some(false));

    // The CLI's other "no email" branch means `getMe` SUCCEEDED; it must
    // not be read as a broken credential.
    let no_details = serde_json::json!({
        "status": "authenticated",
        "isAuthenticated": true,
        "message": "Logged in (user details not available)"
    });
    assert_eq!(cursor_credential_verified(&no_details), Some(true));

    // Nothing to verify — the card already says "not signed in".
    for absent in [
        serde_json::json!({ "status": "unauthenticated", "isAuthenticated": false }),
        serde_json::json!({
            "status": "partially-authenticated",
            "isAuthenticated": false,
            "message": "Partially authenticated (missing refresh token)"
        }),
        serde_json::json!({}),
    ] {
        assert_eq!(cursor_credential_verified(&absent), None);
    }
}

#[test]
fn parse_cursor_models_tolerates_ansi_markers_and_bare_ids() {
    // ANSI SGR + a leading list marker + a bare-id line with no label.
    let stdout =
        "\u{1b}[1mAvailable models\u{1b}[0m\n- gpt-5.2 - GPT-5.2\ncomposer-2.5\n";
    let (models, default_model) = parse_cursor_models(stdout);
    assert_eq!(default_model, None);
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "gpt-5.2");
    assert_eq!(models[0].label, "GPT-5.2");
    // Bare id (no " - <label>") → id kept, label empty.
    assert_eq!(models[1].id, "composer-2.5");
    assert_eq!(models[1].label, "");
}
