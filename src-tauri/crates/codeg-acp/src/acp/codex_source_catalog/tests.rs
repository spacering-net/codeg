use super::*;
use crate::acp::codex_catalog_commit::tests::{
    native_body, panel_toml, save_panel, serve, Env, AUTH, CUSTOM_X, CUSTOM_Y, NATIVE_INTENT,
};
use crate::acp::codex_catalog_commit::{AUTH_REL, CONFIG_REL};
use crate::acp::codex_runtime::test_hooks;
use crate::db::service::agent_instance_service::{InstancePatch, NewInstance};
use crate::db::service::agent_setting_service::ProviderBindingColumns;
use crate::db::service::model_provider_service::{ProviderFields, ProviderPatch};
use crate::db::begin_write;
use crate::db::test_helpers::{fresh_disk_db, fresh_in_memory_db};
use crate::models::model_provider::ProviderEndpoint;
use std::sync::atomic::{AtomicBool, Ordering};

/// A provider list, with a model of its own to go on with until the list is
/// there.
const NATIVE_WITH_DEFAULT: &str =
    r#"{"customs":[],"default":"glm-5","catalog":{"format":"native"}}"#;

fn binding(provider: i32, model: Option<&str>) -> ProviderBindingColumns {
    ProviderBindingColumns {
        provider_id: Some(provider),
        protocol: Some(ProviderProtocol::OpenaiResponses.as_str().to_string()),
        model: model.map(str::to_string),
    }
}

/// A Codex source on a model provider of its own at `base`: one that takes no
/// key without `key`. `model` is the source's model settings.
pub async fn provider_source(
    db: &AppDatabase,
    slug: &str,
    base: &str,
    key: Option<&str>,
    model: Option<&str>,
) -> AgentInstanceId {
    let fields = ProviderFields {
        name: slug.to_string(),
        api_key: key.unwrap_or_default().to_string(),
        endpoints: vec![ProviderEndpoint {
            protocol: ProviderProtocol::OpenaiResponses,
            base_url: base.to_string(),
        }],
        no_key: key.is_none(),
        ..ProviderFields::default()
    };
    let provider = model_provider_service::create(&db.conn, fields)
        .await
        .unwrap();
    let new = NewInstance::provider(AgentType::Codex, slug, binding(provider.id, model));
    agent_instance_service::create(&db.conn, new).await.unwrap();
    AgentInstanceId::new(AgentType::Codex, slug).unwrap()
}

/// The provider the source `id` runs on.
pub async fn provider_id_of(db: &AppDatabase, id: &AgentInstanceId) -> i32 {
    let row = agent_instance_service::get_row(&db.conn, id).await.unwrap();
    row.unwrap().model_provider_id.unwrap()
}

/// The user gives the source other model settings.
async fn set_model(db: &AppDatabase, id: &AgentInstanceId, model: &str) {
    let provider = provider_id_of(db, id).await;
    let patch = InstancePatch {
        provider_binding: Some(binding(provider, Some(model))),
        ..InstancePatch::default()
    };
    agent_instance_service::update(&db.conn, id, patch)
        .await
        .unwrap();
}

fn data_dir(env: &Env) -> PathBuf {
    env.dir.path().join("data")
}

/// [`for_launch`] in the test home, with the test's cache.
async fn launch(env: &Env, db: &AppDatabase, id: &AgentInstanceId) -> LaunchModels {
    let (data_dir, cache) = (data_dir(env), env.cache.clone());
    let wait = PRELAUNCH_WAIT;
    models_at(db, &data_dir, id, &env.home(), Some(Build { cache, wait })).await
}

/// Ask the endpoint of `id` and publish its answer, as the scheduler does.
async fn fetch(env: &Env, db: &AppDatabase, id: &AgentInstanceId) -> RefreshReport {
    let force = FetchPolicy::Force;
    refresh(db, &data_dir(env), id, Origin::Background, force, &env.cache)
        .await
        .unwrap()
}

fn list_file(env: &Env, id: &AgentInstanceId) -> PathBuf {
    folder(&data_dir(env), id).join(catalog::CATALOG_REL)
}

fn slugs_in(file: &Path) -> Vec<String> {
    let list: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let models = list["models"].as_array().unwrap();
    models
        .iter()
        .map(|m| m["slug"].as_str().unwrap().to_string())
        .collect()
}

/// Every file under `dir`.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                files_under(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

// ─── What a source asks for ─────────────────────────────────────────────

#[tokio::test]
async fn a_request_carries_the_providers_key_or_none_at_all() {
    let db = fresh_in_memory_db().await;
    let base = "https://r.test/v1";
    let native = Some(NATIVE_INTENT);
    let keyed = provider_source(&db, "keyed", base, Some("sk-a"), native).await;
    let keyless = provider_source(&db, "keyless", base, None, native).await;
    let forgotten = provider_source(&db, "forgotten", base, Some(""), native).await;

    let keyed = ask(&db, &keyed).await.unwrap().unwrap().request.unwrap();
    let keyless = ask(&db, &keyless).await.unwrap().unwrap().request.unwrap();
    assert_eq!(keyed.url(), "https://r.test/v1/models");
    assert_eq!(keyless.url(), keyed.url());
    assert_ne!(keyless.fingerprint(), keyed.fingerprint());
    let e = ask(&db, &forgotten).await.unwrap_err();
    assert_eq!(e.code, "missing_api_key");

    // The provider speaks another format only.
    let chat = provider_source(&db, "chat", base, Some("sk-a"), native).await;
    let patch = ProviderPatch {
        endpoints: Some(vec![ProviderEndpoint {
            protocol: ProviderProtocol::OpenaiChat,
            base_url: base.to_string(),
        }]),
        ..ProviderPatch::default()
    };
    model_provider_service::update(&db.conn, provider_id_of(&db, &chat).await, patch)
        .await
        .unwrap();
    let e = ask(&db, &chat).await.unwrap_err();
    assert_eq!(e.code, "provider_endpoint_missing");
}

/// The provider of `id` moves to `base` with `key`, and the source gets the
/// settings `model`, in one go as an edit does it.
async fn give(db: &AppDatabase, id: &AgentInstanceId, (base, key, model): (&str, &str, &str)) {
    let provider = provider_id_of(db, id).await;
    let txn = begin_write(&db.conn).await.unwrap();
    let edit = ProviderPatch {
        api_key: Some(key.to_string()),
        endpoints: Some(vec![ProviderEndpoint {
            protocol: ProviderProtocol::OpenaiResponses,
            base_url: base.to_string(),
        }]),
        ..ProviderPatch::default()
    };
    model_provider_service::update(&txn, provider, edit)
        .await
        .unwrap();
    let edit = InstancePatch {
        provider_binding: Some(binding(provider, Some(model))),
        ..InstancePatch::default()
    };
    agent_instance_service::update_in(&txn, id, edit)
        .await
        .unwrap();
    txn.commit().await.unwrap();
}

/// The list's address is in the source and the key in the provider: whatever
/// is edited meanwhile, a request has both of one moment.
#[tokio::test]
async fn a_request_never_has_an_old_address_and_a_new_key() {
    let dir = tempfile::tempdir().unwrap();
    let db = fresh_disk_db(dir.path()).await;
    let at_a = r#"{"customs":[],"catalog":{"format":"native","url":"https://a.test/list"}}"#;
    let sides = [
        ("https://a.test/v1", "sk-a", at_a),
        ("https://b.test/v1", "sk-b", NATIVE_INTENT),
    ];
    let id = provider_source(&db, "work", sides[0].0, Some("sk-a"), Some(at_a)).await;
    let asked = || async {
        let asked = ask(&db, &id).await.unwrap().unwrap();
        asked.request.unwrap().fingerprint()
    };
    let mut whole = Vec::new();
    for side in sides {
        give(&db, &id, side).await;
        whole.push(asked().await);
    }
    assert_ne!(whole[0], whole[1]);

    let done = AtomicBool::new(false);
    let edits = async {
        for turn in 0..60 {
            give(&db, &id, sides[turn % 2]).await;
        }
        done.store(true, Ordering::SeqCst);
    };
    let looks = async {
        while !done.load(Ordering::SeqCst) {
            let seen = asked().await;
            assert!(whole.contains(&seen));
        }
    };
    tokio::join!(edits, looks);
}

/// A login, a provider source without settings, and one whose settings change
/// nothing about codex's own list: a launch says nothing about models, and
/// nothing is written for it.
#[tokio::test]
async fn a_source_without_a_list_of_its_own_names_none_and_gets_no_folder() {
    let env = Env::new();
    let db = fresh_in_memory_db().await;
    let base = "https://r.test/v1";
    let login = NewInstance::login(AgentType::Codex, "login");
    agent_instance_service::create(&db.conn, login)
        .await
        .unwrap();
    let ids = [
        AgentInstanceId::new(AgentType::Codex, "login").unwrap(),
        provider_source(&db, "none", base, Some("sk-a"), None).await,
        provider_source(&db, "blank", base, Some("sk-a"), Some("  ")).await,
        provider_source(&db, "same", base, Some("sk-a"), Some(r#"{"customs":[]}"#)).await,
    ];
    for id in &ids {
        assert_eq!(launch(&env, &db, id).await, LaunchModels::default(), "{id}");
    }
    assert!(!root(&data_dir(&env)).exists());
    let listed = sources_with_lists(&db).await.unwrap();
    assert_eq!(listed, [ids[3].clone()]);
}

// ─── A launch ───────────────────────────────────────────────────────────

/// A launch names the list built from what the endpoint answered, asks nobody,
/// and leaves codex's own home and the key alone.
#[tokio::test]
async fn a_launch_names_the_sources_list_without_asking_anyone() {
    let env = Env::new();
    let db = fresh_in_memory_db().await;
    let (base, hits) = serve(vec![(200, native_body(&["r1", "r2"]))]).await;
    let id = provider_source(&db, "work", &base, Some("sk-secret"), Some(NATIVE_INTENT)).await;
    let report = fetch(&env, &db, &id).await;
    assert!(matches!(report.outcome, RefreshOutcome::Published(_)));

    let models = launch(&env, &db, &id).await;
    let file = list_file(&env, &id);
    assert!(file.is_absolute());
    assert_eq!(slugs_in(&file), ["r1", "r2"]);
    assert_eq!(models.file, Some(file));
    assert_eq!(models.default_model.as_deref(), Some("r1"));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    assert!(files_under(&env.home()).is_empty());
    for path in files_under(env.dir.path()) {
        let bytes = std::fs::read(&path).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("sk-secret"), "{}", path.display());
    }
}

/// Before its endpoint was asked a source runs with the model it names, and
/// from the first launch after the answer is there, with the whole list —
/// whichever source had asked.
#[tokio::test]
async fn a_stand_in_gives_way_to_what_the_endpoint_answered() {
    let env = Env::new();
    let db = fresh_in_memory_db().await;
    let (base, hits) = serve(vec![(200, native_body(&["r1", "glm-5"]))]).await;
    let key = Some("sk-a");
    let id = provider_source(&db, "one", &base, key, Some(NATIVE_WITH_DEFAULT)).await;
    let models = launch(&env, &db, &id).await;
    assert_eq!(slugs_in(models.file.as_ref().unwrap()), ["glm-5"]);
    assert_eq!(models.default_model.as_deref(), Some("glm-5"));
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    let other = provider_source(&db, "two", &base, key, Some(NATIVE_INTENT)).await;
    fetch(&env, &db, &other).await;
    let models = launch(&env, &db, &id).await;
    assert_eq!(slugs_in(models.file.as_ref().unwrap()), ["r1", "glm-5"]);
    assert_eq!(models.default_model.as_deref(), Some("glm-5"));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

/// The list follows the source's settings and the codex that runs, and is
/// left as it is while both stay.
#[tokio::test]
async fn a_launch_builds_the_list_again_when_the_settings_or_codex_changed() {
    let env = Env::new();
    let db = fresh_in_memory_db().await;
    let judged = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let count = judged.clone();
    test_hooks::set_judge(Some(Box::new(move |_, bytes| {
        count.set(count.get() + 1);
        let list: Value = serde_json::from_slice(bytes).unwrap();
        Ok(list["models"].as_array().unwrap().len())
    })));
    let base = "https://r.test/v1";
    let id = provider_source(&db, "work", base, Some("sk-a"), Some(CUSTOM_X)).await;
    let models = launch(&env, &db, &id).await;
    assert_eq!(models.default_model.as_deref(), Some("gw/x"));
    assert_eq!(judged.get(), 1);
    assert_eq!(launch(&env, &db, &id).await, models);
    assert_eq!(judged.get(), 1, "nothing changed");

    set_model(&db, &id, CUSTOM_Y).await;
    let models = launch(&env, &db, &id).await;
    assert_eq!(models.default_model.as_deref(), Some("gw/y"));
    let slugs = slugs_in(models.file.as_ref().unwrap());
    assert!(slugs.contains(&"gw/y".to_string()) && !slugs.contains(&"gw/x".to_string()));
    assert_eq!(judged.get(), 2);

    test_hooks::set_runtime(Some(test_hooks::runtime_of("0.161.0", "/fake/b/codex")));
    launch(&env, &db, &id).await;
    let dir = folder(&data_dir(&env), &id);
    let meta = Published::read_source(&dir).unwrap().meta.unwrap();
    assert_eq!(meta.validated_versions()[0], "0.161.0");
}

/// A look at a source has what its last launch built and builds nothing: the
/// settings ask for the sources often, and every build runs codex.
#[tokio::test]
async fn a_look_at_a_source_builds_nothing() {
    let env = Env::new();
    let db = fresh_in_memory_db().await;
    let base = "https://r.test/v1";
    let id = provider_source(&db, "work", base, Some("sk-a"), Some(CUSTOM_X)).await;
    let data_dir = data_dir(&env);
    let home = env.home();
    let look = || as_built(&db, &data_dir, &id, &home);

    assert_eq!(look().await.file, None);
    assert!(!folder(&data_dir, &id).join(catalog::CATALOG_REL).exists());
    let launched = launch(&env, &db, &id).await;
    assert!(launched.file.is_some());
    assert_eq!(look().await, launched);
}

/// A launch that stops waiting for a build held up by another codeg takes the
/// list that is there.
#[tokio::test]
async fn a_launch_does_not_wait_for_a_build_that_is_held_up() {
    let env = Env::new();
    let db = fresh_in_memory_db().await;
    let base = "https://r.test/v1";
    let id = provider_source(&db, "work", base, Some("sk-a"), Some(CUSTOM_X)).await;
    let first = launch(&env, &db, &id).await;
    set_model(&db, &id, CUSTOM_Y).await;

    let data_dir = data_dir(&env);
    let held = commit::lock::acquire(&folder(&data_dir, &id), commit::lock::LOCK_WAIT)
        .await
        .unwrap();
    let wait = Duration::from_millis(300);
    let started = std::time::Instant::now();
    let cache = env.cache.clone();
    let models = models_at(&db, &data_dir, &id, &env.home(), Some(Build { cache, wait })).await;
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(models, first);
    drop(held);
}

// ─── Next to a terminal's own settings ──────────────────────────────────

/// config.toml routes a terminal to a provider and has that provider's models:
/// a source that runs on something else gets codex's own list and model, one
/// that runs on the same address keeps the file's.
#[tokio::test]
async fn another_providers_models_in_config_toml_do_not_reach_a_source() {
    let env = Env::new();
    let db = fresh_in_memory_db().await;
    let login = NewInstance::login(AgentType::Codex, "login");
    agent_instance_service::create(&db.conn, login)
        .await
        .unwrap();
    let login = AgentInstanceId::new(AgentType::Codex, "login").unwrap();
    let here = "https://terminal.test/v1/";
    let same = provider_source(&db, "same", here, Some("sk-a"), None).await;
    let there = "https://elsewhere.test/v1";
    let other = provider_source(&db, "other", there, Some("sk-a"), None).await;
    let own = provider_source(&db, "listed", there, Some("sk-a"), Some(CUSTOM_X)).await;

    let route = panel_toml("https://terminal.test/v1");
    let config = format!("model = \"gw/t\"\nmodel_catalog_json = \"mine.json\"\n{route}");
    env.write(CONFIG_REL, &config);
    let officials = catalog::bundled_snapshot_models();
    let default_model = catalog::default_slug(&CodexModelConfig::default(), &officials);
    let official = LaunchModels {
        file: Some(root(&data_dir(&env)).join(OFFICIAL_FILE)),
        default_model: default_model.clone(),
    };
    assert!(default_model.is_some());
    assert_eq!(launch(&env, &db, &login).await, official);
    assert_eq!(launch(&env, &db, &other).await, official);
    let file = official.file.as_ref().unwrap();
    assert_eq!(slugs_in(file).len(), officials.len());
    assert_eq!(launch(&env, &db, &same).await, LaunchModels::default());
    let models = launch(&env, &db, &own).await;
    assert_eq!(models.file, Some(list_file(&env, &own)));
    assert_eq!(models.default_model.as_deref(), Some("gw/x"));
    assert_eq!(env.read(CONFIG_REL).unwrap(), config);

    // The file has a model for its provider, and no list.
    env.write(CONFIG_REL, &format!("model = \"gw/t\"\n{route}"));
    let models = launch(&env, &db, &login).await;
    assert_eq!((models.file, models.default_model), (None, default_model));

    // Routed nowhere, or to codex's own provider: what it says is codex's own.
    for root_keys in ["", "model_provider = \"openai\"\n"] {
        let models = "model = \"gpt-5.5\"\nmodel_catalog_json = \"mine.json\"\n";
        env.write(CONFIG_REL, &format!("{models}{root_keys}"));
        assert_eq!(launch(&env, &db, &login).await, LaunchModels::default());
    }
}

/// The list codeg published for codex's own settings answers the source on
/// the same provider and key: its first launch has the whole list.
#[tokio::test]
async fn a_first_launch_takes_over_the_list_published_for_codexs_own_settings() {
    let env = Env::new();
    let db = fresh_in_memory_db().await;
    let (base, hits) = serve(vec![(200, native_body(&["r1", "r2"]))]).await;
    env.write(CONFIG_REL, &panel_toml(&base));
    env.write(AUTH_REL, AUTH);
    save_panel(&env, Some(NATIVE_INTENT), FetchPolicy::IfNeeded)
        .await
        .unwrap();
    let config = env.read(CONFIG_REL);

    let native = Some(NATIVE_INTENT);
    let same = provider_source(&db, "same", &base, Some("sk-test"), native).await;
    let models = launch(&env, &db, &same).await;
    assert_eq!(slugs_in(models.file.as_ref().unwrap()), ["r1", "r2"]);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(env.read(CONFIG_REL), config);
    assert_eq!(env.catalog_slugs(), ["r1", "r2"]);
}

// ─── Old folders ────────────────────────────────────────────────────────

#[tokio::test]
async fn the_startup_sweep_removes_the_folders_of_sources_that_are_gone() {
    let env = Env::new();
    let db = fresh_in_memory_db().await;
    let base = "https://r.test/v1";
    let live = provider_source(&db, "live", base, Some("sk-a"), Some(CUSTOM_X)).await;
    launch(&env, &db, &live).await;
    let data_dir = data_dir(&env);
    let lists = root(&data_dir);
    let gone = lists.join("codex@gone");
    std::fs::create_dir_all(&gone).unwrap();
    std::fs::write(gone.join(catalog::CATALOG_REL), "{}").unwrap();
    std::fs::write(lists.join(OFFICIAL_FILE), "{}").unwrap();

    sweep(&db, &data_dir).await;
    assert!(!gone.exists());
    assert!(list_file(&env, &live).exists());
    assert!(lists.join(OFFICIAL_FILE).exists());
}
