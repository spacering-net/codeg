use super::*;
use crate::acp::codex_catalog_commit::tests::{
    native_body, panel_toml, serve, Env, AUTH, NATIVE_INTENT,
};
use crate::acp::codex_catalog_commit::{AUTH_REL, CONFIG_REL};
use crate::acp::codex_model_catalog as catalog;
use crate::acp::codex_source_catalog::tests::{provider_id_of, provider_source};
use crate::db::test_helpers::fresh_in_memory_db;
use crate::web::event_bridge::WebEventBroadcaster;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::Arc;

const CUSTOMS: &str = r#"{"customs":[{"slug":"gw/x","base":"gpt-5.6-sol"}],"default":"gw/x"}"#;

/// What the page's requests work on, in a sandbox.
struct Page {
    db: AppDatabase,
    home: PathBuf,
    data_dir: PathBuf,
    env: Env,
}

impl Page {
    async fn new() -> Self {
        let env = Env::new();
        Self {
            db: fresh_in_memory_db().await,
            home: env.home(),
            data_dir: env.dir.path().join("data"),
            env,
        }
    }

    fn cx(&self) -> PageCx<'_> {
        PageCx {
            db: &self.db,
            home: &self.home,
            data_dir: &self.data_dir,
            cache: &self.env.cache,
        }
    }
}

fn panel_save(intent: &str, toml: &str, baseline: &str) -> CodexUserChange {
    CodexUserChange {
        panel_intent: Some(intent.into()),
        toml_base: Some(toml.into()),
        toml_baseline: Some(baseline.into()),
        sandbox: None,
        auth_text: Some(AUTH.into()),
        fetch: FetchPolicy::IfNeeded,
    }
}

fn inline(base: &str, key: &str) -> CodexCatalogRequestParams {
    CodexCatalogRequestParams {
        base_url: base.into(),
        catalog_url: None,
        key_source: KeySource::Inline {
            api_key: key.into(),
        },
        source: None,
        config_toml: None,
        format: None,
    }
}

#[test]
fn key_sources_arrive_tagged_with_camel_case_fields() {
    let parse = |v: Value| serde_json::from_value::<KeySource>(v).unwrap();
    assert!(matches!(
        parse(json!({"kind": "inline", "apiKey": "sk"})),
        KeySource::Inline { api_key } if api_key == "sk"
    ));
    assert!(matches!(
        parse(json!({"kind": "provider", "providerId": 4})),
        KeySource::Provider {
            provider_id: 4,
            api_key: None
        }
    ));
    assert!(matches!(
        parse(json!({"kind": "codexAuth"})),
        KeySource::CodexAuth
    ));
    let params: CodexCatalogRequestParams = serde_json::from_value(json!({
        "baseUrl": "https://r/v1",
        "keySource": {"kind": "codexAuth"},
        "format": "openai_list",
    }))
    .unwrap();
    assert_eq!(params.format, Some(CatalogFormat::OpenaiList));
    assert_eq!(params.source, None);
    let params: CodexCatalogRequestParams = serde_json::from_value(json!({
        "baseUrl": "https://r/v1",
        "keySource": {"kind": "provider", "providerId": 4},
        "source": "codex@work",
    }))
    .unwrap();
    let work = AgentInstanceId::new(AgentType::Codex, "work").unwrap();
    assert_eq!(params.source, Some(work));
}

#[test]
fn catalog_errors_carry_their_code_through_the_save_commands() {
    let e = err("no_usable_models", "nothing usable").with_param("n", "0");
    let text = to_acp_error(e).to_string();
    let (message, tag) = text.rsplit_once(endpoint::ERROR_MARKER).unwrap();
    assert!(message.contains("nothing usable"));
    let tag: Value = serde_json::from_str(tag).unwrap();
    assert_eq!(
        tag,
        json!({"code": "no_usable_models", "params": {"n": "0"}})
    );
}

#[tokio::test]
async fn a_panel_save_publishes_its_intent_and_refuses_hand_edits_of_managed_keys() {
    let env = Env::new();
    let toml = "model_provider = \"codeg\"\n\n[model_providers.codeg]\nbase_url = \"https://relay.test/v1\"\n";
    env.write(CONFIG_REL, toml);
    commit_user_change_at(&env.home(), &env.cache, &panel_save(CUSTOMS, toml, toml))
        .await
        .unwrap();
    let written = env.read(CONFIG_REL).unwrap();
    assert!(written.contains("model_catalog_json = \"codeg-model-catalog.json\""));
    assert!(written.contains("model = \"gw/x\""));
    assert_eq!(env.read(catalog::SOURCE_REL).unwrap(), CUSTOMS);

    // The raw editor changed root `model` while codeg manages it.
    let edited = written.replace("model = \"gw/x\"", "model = \"other\"");
    let e = commit_user_change_at(
        &env.home(),
        &env.cache,
        &panel_save(CUSTOMS, &edited, &written),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code, "managed_key_edited");
    assert_eq!(env.read(CONFIG_REL).unwrap(), written);

    // Cleared: codex's own list again, the user's model choice is theirs.
    let mine = written.replace("model = \"gw/x\"", "model = \"mine\"");
    commit_user_change_at(&env.home(), &env.cache, &panel_save("", &mine, &mine))
        .await
        .unwrap();
    let released = env.read(CONFIG_REL).unwrap();
    assert!(!released.contains("model_catalog_json"), "{released}");
    assert!(released.contains("model = \"mine\""));
    assert!(env.read(catalog::SOURCE_REL).is_none());
}

/// The raw editor moves the provider: the list address of the settings, which
/// that editor doesn't show, doesn't get the key it has now.
#[tokio::test]
async fn a_provider_moved_in_the_raw_editor_loses_its_list_address() {
    let env = Env::new();
    let (lists, lists_hits) = serve(vec![(200, native_body(&["a1"]))]).await;
    let (moved, _) = serve(vec![(200, native_body(&["b1"]))]).await;
    let list_url = format!("{lists}/models");
    let intent = json!({"customs": [], "catalog": {"url": list_url, "format": "native"}});
    let toml = panel_toml("https://old.test/v1");
    env.write(CONFIG_REL, &toml);
    let save = panel_save(&intent.to_string(), &toml, &toml);
    commit_user_change_at(&env.home(), &env.cache, &save)
        .await
        .unwrap();
    assert_eq!(env.catalog_slugs(), ["a1"]);

    let written = env.read(CONFIG_REL).unwrap();
    let edited = written.replace("https://old.test/v1", &moved);
    let save = CodexUserChange {
        panel_intent: None,
        ..panel_save("", &edited, &written)
    };
    commit_user_change_at(&env.home(), &env.cache, &save)
        .await
        .unwrap();
    assert_eq!(env.catalog_slugs(), ["b1"]);
    assert!(!env.read(catalog::SOURCE_REL).unwrap().contains(&list_url));
    assert_eq!(lists_hits.load(Ordering::SeqCst), 1);
}

/// The preview says what a save would set codeg's keys to, and writes
/// nothing — nor asks the provider or codex.
#[tokio::test]
async fn a_preview_shows_the_managed_keys_a_save_would_set_and_writes_nothing() {
    let env = Env::new();
    let toml = "model = \"mine\"\nmodel_provider = \"codeg\"\n\n[model_providers.codeg]\nbase_url = \"https://relay.test/v1\"\n";
    env.write(CONFIG_REL, toml);
    let params = |model_list: &str, config: &str| CodexPlanPreviewParams {
        config_toml: config.to_string(),
        auth_json: Some(AUTH.to_string()),
        model_list: Some(model_list.to_string()),
    };
    let preview = plan_preview_at(&env.home(), &env.cache, &params(CUSTOMS, toml))
        .await
        .unwrap();
    assert!(preview.manages_catalog);
    assert_eq!(preview.default_model.as_deref(), Some("gw/x"));
    assert!(preview
        .final_toml
        .contains("model_catalog_json = \"codeg-model-catalog.json\""));
    assert!(preview.final_toml.contains("model = \"gw/x\""));
    // Nothing on disk moved.
    assert_eq!(env.read(CONFIG_REL).unwrap(), toml);
    assert!(env.read(catalog::CATALOG_REL).is_none());

    // Codex's own list: codeg's reference goes, the user's model stays.
    let published = toml.replace(
        "model = \"mine\"",
        "model = \"mine\"\nmodel_catalog_json = \"codeg-model-catalog.json\"",
    );
    let preview = plan_preview_at(&env.home(), &env.cache, &params("", &published))
        .await
        .unwrap();
    assert!(!preview.manages_catalog);
    assert!(!preview.final_toml.contains("model_catalog_json"), "{}", preview.final_toml);
    assert!(preview.final_toml.contains("model = \"mine\""));

    // A provider source with no list anywhere: the stand-in a save would
    // build, and it says so.
    let source = r#"{"customs":[],"default":"glm-5.2","catalog":{"format":"native"}}"#;
    let preview = plan_preview_at(&env.home(), &env.cache, &params(source, toml))
        .await
        .unwrap();
    assert!(preview.manages_catalog);
    assert_eq!(preview.default_model.as_deref(), Some("glm-5.2"));
    assert_eq!(preview.warnings, ["no_provider_list"]);
}

/// The CLI's own settings: the address and the key codex itself uses, and the
/// list published for them.
#[tokio::test]
async fn a_fetched_list_is_cached_for_its_request_and_published_by_the_save() {
    let page = Page::new().await;
    let (cx, env) = (page.cx(), &page.env);
    let (base, hits) = serve(vec![(200, native_body(&["r1", "r2"]))]).await;
    let params = CodexCatalogRequestParams {
        key_source: KeySource::CodexAuth,
        ..inline(&base, "")
    };
    // Without a key nothing is sent at all.
    let e = fetch_at(&cx, &params).await.unwrap_err();
    assert_eq!(e.code, "missing_api_key");
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    let toml = panel_toml(&base);
    env.write(CONFIG_REL, &toml);
    env.write(AUTH_REL, AUTH);
    let view = fetch_at(&cx, &params).await.unwrap();
    assert_eq!(view.format, CatalogFormat::Native);
    assert_eq!(view.counts.total, 2);
    assert_eq!(view.host, "127.0.0.1");
    let cached = cached_at(&cx, &params).await.unwrap();
    assert_eq!(cached.catalog.unwrap().request_seq, view.request_seq);
    // Another key, typed into the draft's entry, is another request.
    let other_key = CodexCatalogRequestParams {
        config_toml: Some(format!("{toml}experimental_bearer_token = \"sk-other\"\n")),
        ..params.clone()
    };
    let other = cached_at(&cx, &other_key).await.unwrap();
    assert_eq!(other.mismatch, Some("none"));
    let nothing = published_at(&cx, &params).await.unwrap();
    assert_eq!(nothing.mismatch, Some("none"));

    // The save right after uses the fetch instead of asking again.
    let save = panel_save(NATIVE_INTENT, &toml, &toml);
    commit_user_change_at(cx.home, cx.cache, &save)
        .await
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(env.catalog_slugs(), ["r1", "r2"]);
    let published = published_at(&cx, &params).await.unwrap();
    assert_eq!(published.catalog.unwrap().counts.total, 2);
    let other = published_at(&cx, &other_key).await.unwrap();
    assert_eq!(other.mismatch, Some("request"));
    let other_shape = CodexCatalogRequestParams {
        format: Some(CatalogFormat::OpenaiList),
        ..params
    };
    let other = published_at(&cx, &other_shape).await.unwrap();
    assert_eq!(other.mismatch, Some("format"));

    let status = own_status_at(cx.home).await.unwrap();
    assert!(status.publishes_catalog);
    assert!(status.source.is_some());
    assert_eq!(status.foreign_provider, None);
}

/// A list fetched while a source is being added — its key typed in, nothing
/// saved yet — is there for the source, and codex's own home is not touched.
#[tokio::test]
async fn a_list_fetched_for_a_source_being_added_is_there_for_it() {
    let page = Page::new().await;
    let cx = page.cx();
    let (base, hits) = serve(vec![(200, native_body(&["r1", "r2"]))]).await;
    let view = fetch_at(&cx, &inline(&base, "sk-a")).await.unwrap();
    assert_eq!(view.counts.total, 2);

    let id = provider_source(&page.db, "work", &base, Some("sk-a"), Some(NATIVE_INTENT)).await;
    let provider_id = provider_id_of(&page.db, &id).await;
    let of_source = |api_key: Option<&str>| CodexCatalogRequestParams {
        key_source: KeySource::Provider {
            provider_id,
            api_key: api_key.map(str::to_string),
        },
        source: Some(id.clone()),
        ..inline(&base, "")
    };
    let cached = cached_at(&cx, &of_source(None)).await.unwrap();
    assert_eq!(cached.catalog.unwrap().request_seq, view.request_seq);
    let nothing = published_at(&cx, &of_source(None)).await.unwrap();
    assert_eq!(nothing.mismatch, Some("none"));

    let never = FetchPolicy::Never;
    source_catalog::refresh(cx.db, cx.data_dir, &id, Origin::Prelaunch, never, cx.cache)
        .await
        .unwrap();
    let published = published_at(&cx, &of_source(None)).await.unwrap();
    assert_eq!(published.catalog.unwrap().counts.total, 2);
    // A key typed into the dialog goes before the stored one.
    let typed = published_at(&cx, &of_source(Some("sk-b"))).await.unwrap();
    assert_eq!(typed.mismatch, Some("request"));
    // The stored one is for the provider's own hosts.
    let elsewhere = CodexCatalogRequestParams {
        base_url: "https://other.test/v1".into(),
        ..of_source(None)
    };
    let e = fetch_at(&cx, &elsewhere).await.unwrap_err();
    assert_eq!(e.code, "missing_api_key");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read_dir(cx.home).unwrap().count(), 0);

    let gone = CodexCatalogRequestParams {
        key_source: KeySource::Provider {
            provider_id: provider_id + 1,
            api_key: None,
        },
        ..inline(&base, "")
    };
    let e = fetch_at(&cx, &gone).await.unwrap_err();
    assert_eq!(e.code, "provider_not_found");
}

/// "Refresh now" of a source asks its endpoint, tells the lists of sources
/// when that changed something, and says why when the endpoint did not answer.
#[tokio::test]
async fn a_source_is_refreshed_and_described_by_itself() {
    let page = Page::new().await;
    let cx = page.cx();
    let (base, _hits) = serve(vec![(200, native_body(&["r1"])), (500, "down".into())]).await;
    let id = provider_source(&page.db, "work", &base, Some("sk-a"), Some(NATIVE_INTENT)).await;
    let before = status_of(cx.db, cx.data_dir, &id).await.unwrap();
    assert!(!before.publishes_catalog && before.source.is_some());

    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let emitter = EventEmitter::test_web_only(broadcaster.clone());
    let mut events = broadcaster.subscribe();
    let error = refresh_source_at(cx.db, cx.data_dir, cx.cache, &emitter, &id)
        .await
        .unwrap();
    assert!(error.is_none(), "{error:?}");
    let event = events.try_recv().unwrap();
    assert_eq!(event.channel, crate::sources::SOURCES_CHANGED_EVENT);
    let status = status_of(cx.db, cx.data_dir, &id).await.unwrap();
    assert!(status.publishes_catalog);
    assert!(status.refresh.last_attempt_at.is_some() && status.refresh.last_error.is_none());
    // It has nothing to do with what is published for the CLI's own settings.
    let own = own_status_at(cx.home).await.unwrap();
    assert!(own.meta.is_none() && own.source.is_none());
    assert_eq!(own.refresh.last_attempt_at, None);

    let error = refresh_source_at(cx.db, cx.data_dir, cx.cache, &emitter, &id)
        .await
        .unwrap();
    assert_eq!(error.unwrap().code, "http_status");
    assert!(events.try_recv().is_err());
    let status = status_of(cx.db, cx.data_dir, &id).await.unwrap();
    assert!(status.publishes_catalog && status.refresh.last_error.is_some());
}

#[tokio::test]
async fn an_openai_list_says_which_template_each_id_would_use() {
    let page = Page::new().await;
    let body = json!({"object": "list", "data": [
        {"id": "gpt-5.5"},
        {"id": "gpt-5.5-mini-preview"},
        {"id": "glm-5.2", "context_length": 200000},
    ]})
    .to_string();
    let (base, _hits) = serve(vec![(200, body)]).await;
    let view = fetch_at(&page.cx(), &inline(&base, "sk-test"))
        .await
        .unwrap();
    assert_eq!(view.format, CatalogFormat::OpenaiList);
    let ids = view.ids.unwrap();
    let kind = |i: usize| serde_json::to_value(&ids[i].template).unwrap()["kind"].clone();
    assert_eq!(kind(0), "official");
    assert_eq!(kind(1), "prefix");
    assert_eq!(kind(2), "compat");
    assert_eq!(ids[2].context_window, Some(200000));
}
