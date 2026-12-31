//! The kinds' sources as settings and menus show them, from the stored rows,
//! the CLIs' files and what is known already: a list starts no CLI and uses
//! no network.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use codeg_protocol::agent::{
    AccountMode, AddWays, AgentInstanceId, DefaultFolder, FolderPlace, FolderTaken, FoundIn,
    FoundSource, FoundWhich, KindSources, LastRoute, OutReason, OwnSettings, SignInFlow,
    SignInPhase, SigningIn, SourceFolder, SourceOut, SourceSummary, SourceType,
};
use futures_util::future::try_join_all;

use super::own::{self, OwnRead};
use super::picker::{self, Looked};
use super::{credential_fingerprint, out, route, terminal};
use crate::acp::provider_binding::{binding_protocols, ResolvedBinding};
use crate::acp::registry;
use crate::agent_auth::sign_out;
use crate::agents::{catalog, history_group};
use crate::agents::resolver::managed_home_dir;
use crate::app_error::AppCommandError;
use crate::commands::acp::agent_native_home;
use crate::commands::sources::{account_modes_beside, sign_ins_of};
use crate::db::entities::agent_instance;
use crate::db::service::{agent_instance_service, agent_setting_service, model_provider_service};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::models::model_provider::{host_of, key_hint};
use crate::usage_limits;
use crate::usage_limits::ownership::EffectiveEnv;

/// The sources of every kind, in the agents' order, or of `kind` alone.
#[codeg_macros::boxed_async]
pub async fn kind_sources(
    db: &AppDatabase,
    data_dir: &Path,
    kind: Option<AgentType>,
) -> Result<Vec<KindSources>, AppCommandError> {
    let kinds = match kind {
        Some(kind) => vec![kind],
        None => kinds_in_order(db).await?,
    };
    let mut summaries: HashMap<AgentType, Vec<SourceSummary>> = HashMap::new();
    for summary in agent_instance_service::list(&db.conn, true).await? {
        summaries.entry(summary.id.kind()).or_default().push(summary);
    }
    let lists: Vec<_> = kinds
        .into_iter()
        .map(|kind| of_kind(db, data_dir, kind, summaries.remove(&kind).unwrap_or_default()))
        .collect();
    try_join_all(lists).await
}

/// Every kind, in the order the user gave the agents; one without a settings
/// row comes last.
async fn kinds_in_order(db: &AppDatabase) -> Result<Vec<AgentType>, AppCommandError> {
    let there = registry::all_acp_agents();
    let mut kinds: Vec<AgentType> = agent_setting_service::list(&db.conn)
        .await?
        .iter()
        .filter_map(|row| serde_json::from_str(&row.agent_type).ok())
        .filter(|kind| there.contains(kind))
        .collect();
    for kind in there {
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    Ok(kinds)
}

/// An added source with where it leads.
struct Added {
    row: agent_instance::Model,
    route: Option<LastRoute>,
    no_address: bool,
}

/// `summaries`: `kind`'s stored sources, the removed ones among them, in
/// order.
#[codeg_macros::boxed_async]
async fn of_kind(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
    summaries: Vec<SourceSummary>,
) -> Result<KindSources, AppCommandError> {
    let (read, own) = own::known_launched(db, data_dir, kind).await;
    let (own_launch, own_env) = own.unzip();
    let rows = agent_instance_service::list_rows(&db.conn, Some(kind), false).await?;
    let ids = rows
        .iter()
        .filter_map(|row| agent_instance_service::id_of(row).ok())
        .filter(|id| !id.is_default())
        .collect();
    let account_modes = account_modes_beside(own_launch.as_ref(), data_dir, kind);
    let own_folder = own_env
        .as_ref()
        .and_then(|env| agent_native_home(kind, env.overrides()));
    let mut looked = Looked::at(db, data_dir, ids).await;
    if let Some(launch) = own_launch {
        looked.add_own(launch, &read);
    }
    let mut added: HashMap<AgentInstanceId, Added> = HashMap::new();
    for row in &rows {
        let Ok(id) = agent_instance_service::id_of(row) else {
            continue;
        };
        if !id.is_default() {
            let one = Added {
                row: row.clone(),
                route: looked.route(&id).cloned(),
                no_address: lacks_address(db, kind, row).await?,
            };
            added.insert(id, one);
        }
    }

    let (removed, live): (Vec<_>, Vec<_>) = summaries
        .into_iter()
        .partition(|summary| summary.removed_at.is_some());
    // The one a terminal's settings are, whether or not those are listed.
    let twin = looked.twin(kind, &rows);
    let own_listed = live.iter().any(|summary| summary.id.is_default());
    let mut found = found(
        &read,
        &added,
        Listed {
            own: own_listed,
            own_removed: removed.iter().any(|summary| summary.id.is_default()),
            twin: twin.is_some(),
        },
    );
    if let Some(env) = &own_env {
        found.extend(found_in_shell(kind, env, &added).await);
    }
    let terminal = own_env.as_ref().map(|env| own::in_terminal(kind, env));
    let mut sources = Vec::new();
    for mut summary in live {
        summary.folder = Some(folder_of(data_dir, &added, &summary.id, own_folder.as_deref()));
        if summary.id.is_default() {
            if twin.is_none() {
                fill_own(&mut summary, &read);
                summary.out = out_of(&looked, &summary.id);
                sources.push(summary);
            }
            continue;
        }
        if let Some(added) = added.get(&summary.id) {
            fill_added(&mut summary, added);
            summary.can_sign_out = summary.source_type == SourceType::Login
                && has_own_folder(&added.row)
                && history_group::in_folder_of(&rows, &summary.id).is_empty()
                && catalog::record(kind).is_some_and(sign_out::supported);
            summary.out = out_of(&looked, &summary.id);
            let route = added.route.as_ref();
            summary.can_use_in_terminal =
                terminal::offered(db, data_dir, &added.row, route, &read, terminal.as_ref()).await;
        }
        summary.in_terminal = twin.as_ref() == Some(&summary.id);
        sources.push(summary);
    }

    let flows = sign_ins_of(kind);
    let pending = match flows.is_empty() {
        true => Vec::new(),
        false => agent_instance_service::pending_rows(&db.conn).await?,
    };
    let has_login = catalog::record(kind).is_some_and(|record| !record.sign_in.is_empty());
    let default_folder = match has_login {
        true => Some(DefaultFolder {
            path: own_folder.as_deref().map(shown),
            short: own_folder.as_deref().map(short),
            taken: match to_own_folder(&flows, &pending) {
                true => Some(FolderTaken::SigningIn),
                false => own::room_for_login(kind, &read, own_env.as_ref()).await.err(),
            },
        }),
        false => None,
    };
    let policy = agent_instance_service::policy_of(&db.conn, kind).await?;
    let (next, by_left) = picker::next_and_by_left(&looked, kind, rows, policy.new_session);
    Ok(KindSources {
        kind,
        policy,
        sources,
        removed,
        own_as: twin.filter(|_| own_listed),
        next,
        by_left,
        found,
        signing_in: signing_in(flows, &pending, own_listed),
        add: AddWays {
            account_modes,
            login: has_login,
            tells_sign_in: own::tells_sign_in(kind),
            protocols: binding_protocols(kind)
                .iter()
                .map(|protocol| protocol.as_str().to_owned())
                .collect(),
            key: catalog::own_key(kind).cloned(),
            default_folder,
        },
    })
}

/// Where the source `id` keeps its files: its own folder, that of the one it
/// runs in, or `own`, the folder of the kind's own settings.
fn folder_of(
    data_dir: &Path,
    added: &HashMap<AgentInstanceId, Added>,
    id: &AgentInstanceId,
    own: Option<&Path>,
) -> SourceFolder {
    let mut at = Some(id.clone());
    let mut found = (FolderPlace::Default, own.map(Path::to_path_buf));
    // No longer than there are sources, whatever the rows say.
    for _ in 0..=added.len() {
        let Some((id, row)) = at.and_then(|id| added.get(&id).map(|one| (id, &one.row))) else {
            break;
        };
        if has_own_folder(row) {
            found = match &row.home_dir {
                Some(dir) => (FolderPlace::Chosen, Some(PathBuf::from(dir))),
                None => (FolderPlace::Made, Some(managed_home_dir(data_dir, &id))),
            };
            break;
        }
        at = row.share_with.as_deref().and_then(|other| other.parse().ok());
    }
    let (place, path) = found;
    SourceFolder {
        place,
        path: path.as_deref().map(shown),
        short: path.as_deref().map(short),
    }
}

fn has_own_folder(row: &agent_instance::Model) -> bool {
    let mode = row
        .account_mode
        .as_deref()
        .and_then(agent_instance_service::parse_account_mode);
    matches!(mode, Some(AccountMode::SeparateFolder | AccountMode::ShareHistory))
}

fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `path` with `~` for the home of whoever runs Codeg.
fn short(path: &Path) -> String {
    let below = dirs::home_dir().and_then(|home| Some(path.strip_prefix(home).ok()?.to_owned()));
    match below {
        Some(below) if below.as_os_str().is_empty() => "~".to_owned(),
        Some(below) => format!("~{}{}", std::path::MAIN_SEPARATOR, below.display()),
        None => shown(path),
    }
}

fn goes_on(phase: SignInPhase) -> bool {
    matches!(
        phase,
        SignInPhase::Starting | SignInPhase::Waiting | SignInPhase::Verifying
    )
}

/// Whether a sign-in goes on in the folder of the kind's own settings.
fn to_own_folder(flows: &[(SignInFlow, bool)], pending: &[agent_instance::Model]) -> bool {
    flows.iter().any(|(flow, _)| {
        let id = &flow.instance;
        let row = pending.iter().find(|row| row.id == id.to_string());
        goes_on(flow.phase) && (id.is_default() || row.is_some_and(|row| !has_own_folder(row)))
    })
}

/// The logins being signed in to that have no line of their own: the ones
/// being added, one whose sign-in failed among them for as long as it can be
/// tried again, and that of the kind's own settings while they are in no list.
fn signing_in(
    flows: Vec<(SignInFlow, bool)>,
    pending: &[agent_instance::Model],
    own_listed: bool,
) -> Vec<SigningIn> {
    let mut lines: Vec<SigningIn> = flows
        .into_iter()
        .filter_map(|(flow, in_browser_here)| {
            let id = flow.instance;
            let name = if id.is_default() {
                (goes_on(flow.phase) && !own_listed).then(String::new)?
            } else {
                pending.iter().find(|row| row.id == id.to_string())?.name.clone()
            };
            Some(SigningIn {
                id,
                name,
                phase: flow.phase,
                flow: flow.id,
                in_browser_here,
            })
        })
        .collect();
    lines.sort_by_key(|line| line.flow);
    lines
}

fn fill_own(summary: &mut SourceSummary, read: &OwnRead) {
    summary.in_terminal = read.settings != OwnSettings::Nothing;
    match &read.settings {
        OwnSettings::Login { account } => summary.account = account.clone(),
        OwnSettings::Key {
            host,
            key_hint,
            found_in,
        } => {
            summary.account = read.route.as_ref().and_then(|route| route.account.clone());
            summary.host = host.clone();
            summary.key_hint = key_hint.clone();
            summary.by_key = true;
            summary.found_in = Some(found_in.clone());
        }
        _ => {}
    }
}

/// What `id` is passed over for beside its usage and its sign-in, as the rules
/// that pick have it.
fn out_of(looked: &Looked, id: &AgentInstanceId) -> Option<SourceOut> {
    let topped_up = |since| looked.has_balance_since(id, since);
    match out::find(id, looked.route(id), topped_up)?.reason {
        OutReason::NoBalance => Some(SourceOut::NoBalance),
        OutReason::ServiceDown => Some(SourceOut::ServiceDown),
        _ => None,
    }
}

/// Whether the launch refuses `row` because its provider has no address `kind`
/// can use.
async fn lacks_address(
    db: &AppDatabase,
    kind: AgentType,
    row: &agent_instance::Model,
) -> Result<bool, AppCommandError> {
    let provider = match row.model_provider_id {
        Some(id) if agent_instance_service::source_type_of(row) == SourceType::Provider => {
            model_provider_service::get_by_id(&db.conn, id).await?
        }
        _ => None,
    };
    let protocol = row.model_provider_protocol.as_deref();
    Ok(provider.is_some_and(|provider| {
        ResolvedBinding::of(kind, protocol, None, &provider).is_none()
    }))
}

fn fill_added(summary: &mut SourceSummary, added: &Added) {
    summary.no_address = added.no_address;
    if summary.source_type != SourceType::Login {
        return;
    }
    let kind = summary.id.kind();
    let env: HashMap<String, String> = added
        .row
        .env_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let value = |name: &str| {
        let value = env.get(name)?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    };
    if let Some(key) = catalog::own_key(kind).and_then(|form| value(&form.env)) {
        summary.key_hint = key_hint(&key);
        summary.by_key = true;
        summary.host = own::vendors_key_address(kind, value).and_then(|url| host_of(&url));
        return;
    }
    summary.account = added
        .route
        .as_ref()
        .and_then(|route| route.account.clone())
        .or_else(|| usage_limits::report_of(&summary.id)?.account_label);
}

/// What is in a kind's list of what its own settings hold.
#[derive(Clone, Copy)]
struct Listed {
    own: bool,
    /// The user took them out.
    own_removed: bool,
    /// Another source is the same.
    twin: bool,
}

/// What the kind's CLI is set up with that isn't in its list.
fn found(
    read: &OwnRead,
    added: &HashMap<AgentInstanceId, Added>,
    listed: Listed,
) -> Vec<FoundSource> {
    let mut found = Vec::new();
    if !listed.own && !listed.twin {
        let nothing_known = FoundSource {
            which: FoundWhich::Own,
            account: None,
            host: None,
            key_hint: None,
            found_in: None,
        };
        match &read.settings {
            OwnSettings::Login { account } => found.push(FoundSource {
                account: account.clone(),
                ..nothing_known
            }),
            OwnSettings::Key {
                host,
                key_hint,
                found_in,
            } => found.push(FoundSource {
                host: host.clone(),
                key_hint: key_hint.clone(),
                found_in: Some(found_in.clone()),
                ..nothing_known
            }),
            OwnSettings::Nothing => {}
            // Otherwise it goes into the list by itself.
            _ if listed.own_removed => found.push(nothing_known),
            _ => {}
        }
    }
    if let Some(account) = &read.login_beside {
        let there = added.values().any(|added| {
            route::is_own_login(&added.row)
                || account
                    .as_deref()
                    .zip(added.route.as_ref().and_then(|route| route.account.as_deref()))
                    .is_some_and(|(one, other)| route::same_name(one, other))
        });
        if !there {
            found.push(FoundSource {
                which: FoundWhich::Login,
                account: account.clone(),
                host: None,
                key_hint: None,
                found_in: None,
            });
        }
    }
    found
}

/// The key of the user's login shell that the kind's own settings, launched
/// with `env`, don't run on, and no added source has.
async fn found_in_shell(
    kind: AgentType,
    env: &EffectiveEnv,
    added: &HashMap<AgentInstanceId, Added>,
) -> Option<FoundSource> {
    let left = own::key_left_in_shell(kind, env).await?;
    let leads = LastRoute {
        base_url: left.base_url,
        credential: Some(credential_fingerprint(&left.key)),
        ..LastRoute::default()
    };
    let there = added
        .values()
        .filter_map(|added| added.route.as_ref())
        .any(|route| route::same(route, &leads));
    (!there).then(|| FoundSource {
        which: FoundWhich::Key,
        account: None,
        host: left.host,
        key_hint: key_hint(&left.key),
        found_in: Some(FoundIn::Variable {
            name: left.variable,
        }),
    })
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{NoSource, PickOutcome};
    use sea_orm::{ActiveModelTrait, Set};

    use super::own::tests::{add_provider, claude_on, db_with, Home};
    use super::*;
    use crate::agents::resolver::LaunchCommand;
    use crate::commands::acp::{count_resolutions, resolve_launch_for_instance, with_shell};
    use crate::commands::sources::account_modes_offered;
    use crate::db::entities::model_provider;
    use crate::db::service::agent_instance_service::NewInstance;
    use crate::models::model_provider::{ProviderEndpoint, ProviderProtocol};
    use crate::sources::testing;

    const CLAUDE: AgentType = AgentType::ClaudeCode;

    async fn sources_of(db: &AppDatabase, home: &Home, kind: AgentType) -> KindSources {
        let data = home.path("data");
        let mut all = kind_sources(db, &data, Some(kind)).await.unwrap();
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    fn in_settings(home: &Home) -> Option<FoundIn> {
        let path = home.path("settings.json").to_string_lossy().into_owned();
        Some(FoundIn::File { path })
    }

    fn flow(raw: &str, phase: SignInPhase, id: u64) -> (SignInFlow, bool) {
        let flow = SignInFlow {
            instance: raw.parse().unwrap(),
            id,
            phase,
            interaction: None,
            error: None,
            failure: None,
            waiting_for: None,
            can_confirm: false,
        };
        (flow, false)
    }

    /// A line for what is in no list yet; a source that is signed in to again
    /// has its own.
    #[tokio::test]
    async fn the_logins_being_added_have_a_line() {
        let home = Home::with(&[]);
        let codex = AgentType::Codex;
        let db = db_with(codex, &[("CODEX_HOME", home.text().as_str())]).await;
        for (slug, pending) in [("new", true), ("there", false)] {
            let new = NewInstance {
                name: "Work".to_owned(),
                pending,
                ..NewInstance::login(codex, slug)
            };
            agent_instance_service::create(&db.conn, new).await.unwrap();
        }
        let pending = agent_instance_service::pending_rows(&db.conn).await.unwrap();
        let flows = |own: SignInPhase| {
            vec![
                flow("codex@there", SignInPhase::Waiting, 3),
                flow("codex@new", SignInPhase::Failed, 2),
                flow("codex", own, 1),
            ]
        };
        let ids = |own, own_listed| -> Vec<String> {
            let lines = signing_in(flows(own), &pending, own_listed);
            lines.iter().map(|line| line.id.to_string()).collect()
        };
        assert_eq!(ids(SignInPhase::Waiting, false), ["codex", "codex@new"]);
        assert_eq!(ids(SignInPhase::Waiting, true), ["codex@new"]);
        assert_eq!(ids(SignInPhase::Succeeded, false), ["codex@new"]);
        assert!(to_own_folder(&flows(SignInPhase::Waiting), &pending));
        assert!(!to_own_folder(&flows(SignInPhase::Failed), &pending));
    }

    #[tokio::test]
    async fn each_source_says_where_its_files_are() {
        let home = Home::with(&[]);
        let codex = AgentType::Codex;
        let db = db_with(codex, &[("CODEX_HOME", home.text().as_str())]).await;
        let chosen = home.path("mine");
        let key_in = |slug: &str, other: &str| NewInstance {
            account_mode: AccountMode::SameFolder,
            share_with: Some(other.parse().unwrap()),
            ..NewInstance::login(codex, slug)
        };
        for new in [
            NewInstance::login(codex, "made"),
            NewInstance {
                home_dir: Some(chosen.to_string_lossy().into_owned()),
                ..NewInstance::login(codex, "chosen")
            },
            key_in("beside", "codex"),
            key_in("inside", "codex@chosen"),
        ] {
            agent_instance_service::create(&db.conn, new).await.unwrap();
        }
        let list = sources_of(&db, &home, codex).await;
        let folder = |raw: &str| {
            let mut sources = list.sources.iter();
            let source = sources.find(|source| source.id.to_string() == raw).unwrap();
            let folder = source.folder.clone().unwrap();
            (folder.place, PathBuf::from(folder.path.unwrap()))
        };
        let id = "codex@made".parse().unwrap();
        let made = managed_home_dir(&home.path("data"), &id);
        assert_eq!(folder("codex@made"), (FolderPlace::Made, made));
        assert_eq!(folder("codex@chosen"), (FolderPlace::Chosen, chosen.clone()));
        assert_eq!(folder("codex@inside"), (FolderPlace::Chosen, chosen));
        assert_eq!(folder("codex@beside"), (FolderPlace::Default, home.path("")));
        let room = list.add.default_folder.unwrap();
        assert_eq!((room.path.map(PathBuf::from), room.taken), (Some(home.path("")), None));
    }

    #[test]
    fn a_path_at_home_is_shown_with_a_tilde() {
        let home = dirs::home_dir().unwrap();
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(short(&home), "~");
        assert_eq!(short(&home.join(".codex")), format!("~{sep}.codex"));
        assert_eq!(short(Path::new("/srv/codex")), "/srv/codex");
    }

    #[tokio::test]
    async fn the_own_settings_show_what_they_hold() {
        let home = Home::with(&[("settings.json", claude_on("sk-ds-12345678").as_str())]);
        let db = db_with(CLAUDE, &[("CLAUDE_CONFIG_DIR", home.text().as_str())]).await;
        let own = AgentInstanceId::default_for(CLAUDE);

        // Found, and not in the list yet.
        let list = sources_of(&db, &home, CLAUDE).await;
        assert!(list.sources.is_empty());
        let host = Some("api.deepseek.com".to_owned());
        let key_hint = Some("5678".to_owned());
        let waiting = FoundSource {
            which: FoundWhich::Own,
            account: None,
            host: host.clone(),
            key_hint: key_hint.clone(),
            found_in: in_settings(&home),
        };
        assert_eq!(list.found, std::slice::from_ref(&waiting));

        agent_instance_service::put_own(&db.conn, CLAUDE, true).await.unwrap();
        let list = sources_of(&db, &home, CLAUDE).await;
        assert!(list.found.is_empty());
        let [source] = list.sources.as_slice() else {
            panic!("not one source: {:?}", list.sources);
        };
        assert_eq!(source.id, own);
        assert!(source.in_terminal);
        assert!(source.by_key);
        assert_eq!((&source.host, &source.key_hint), (&host, &key_hint));
        assert_eq!(source.found_in, in_settings(&home));

        // Taken out, it can be put back.
        agent_instance_service::tombstone(&db.conn, &own).await.unwrap();
        let list = sources_of(&db, &home, CLAUDE).await;
        assert!(list.sources.is_empty());
        assert_eq!(list.removed.len(), 1);
        assert_eq!(list.found, [waiting]);
    }

    /// Two that lead to one place are one row, whichever of them came first.
    #[tokio::test]
    async fn another_source_stands_for_the_own_settings() {
        let home = Home::with(&[("settings.json", claude_on("sk-ds").as_str())]);
        let db = db_with(CLAUDE, &[("CLAUDE_CONFIG_DIR", home.text().as_str())]).await;
        let other = add_provider(&db, "other", "sk-other").await;
        let same_key = add_provider(&db, "ds", "sk-ds").await;
        let ids = |list: &KindSources| -> Vec<(AgentInstanceId, bool)> {
            list.sources
                .iter()
                .map(|source| (source.id.clone(), source.in_terminal))
                .collect()
        };
        let both = vec![(other, false), (same_key.clone(), true)];

        let list = sources_of(&db, &home, CLAUDE).await;
        assert_eq!(ids(&list), both);
        assert_eq!(list.own_as, None);
        assert!(list.found.is_empty());

        agent_instance_service::put_own(&db.conn, CLAUDE, true).await.unwrap();
        let list = sources_of(&db, &home, CLAUDE).await;
        assert_eq!(ids(&list), both);
        assert_eq!(list.own_as, Some(same_key));
    }

    #[tokio::test]
    async fn a_vendors_key_shows_its_hint_and_where_it_goes() {
        let kind = AgentType::Grok;
        let home = Home::with(&[]);
        let db = db_with(kind, &[("GROK_HOME", home.text().as_str())]).await;
        let env = [
            ("XAI_API_KEY".to_owned(), "xai-12345678".to_owned()),
            (
                "GROK_XAI_API_BASE_URL".to_owned(),
                "https://xai.example/v1".to_owned(),
            ),
        ];
        let new = NewInstance::key(kind, "keyed", env.into());
        agent_instance_service::create(&db.conn, new).await.unwrap();
        let list = sources_of(&db, &home, kind).await;
        let [source] = list.sources.as_slice() else {
            panic!("not one source: {:?}", list.sources);
        };
        assert_eq!(source.key_hint.as_deref(), Some("5678"));
        assert_eq!(source.host.as_deref(), Some("xai.example"));
        assert_eq!(source.account, None);
        assert!(!source.in_terminal);
        assert!(source.by_key);
    }

    /// One too short for a hint is a key all the same, and an account isn't.
    #[tokio::test]
    async fn a_key_and_an_account_are_told_apart_without_a_hint() {
        let kind = AgentType::Grok;
        let home = Home::with(&[]);
        let db = db_with(kind, &[("GROK_HOME", home.text().as_str())]).await;
        let env = [("XAI_API_KEY".to_owned(), "xai-1".to_owned())];
        for new in [
            NewInstance::key(kind, "keyed", env.into()),
            NewInstance::login(kind, "work"),
        ] {
            agent_instance_service::create(&db.conn, new).await.unwrap();
        }
        let list = sources_of(&db, &home, kind).await;
        let told: Vec<_> = list
            .sources
            .iter()
            .map(|source| (source.id.slug(), source.key_hint.as_deref(), source.by_key))
            .collect();
        assert_eq!(told, [(Some("keyed"), None, true), (Some("work"), None, false)]);

        let mut own = list.sources[0].clone();
        for (settings, by_key) in [
            (OwnSettings::Login { account: None }, false),
            (
                OwnSettings::Key {
                    host: Some("gw.example".to_owned()),
                    key_hint: None,
                    found_in: FoundIn::Unknown,
                },
                true,
            ),
        ] {
            own.by_key = false;
            fill_own(&mut own, &read_of(settings, None));
            assert_eq!(own.by_key, by_key);
        }
    }

    /// As after a sync from a computer that moved the provider.
    #[tokio::test]
    async fn a_provider_without_an_address_for_the_agent_is_told_as_the_launch_does() {
        let home = Home::with(&[]);
        let db = db_with(CLAUDE, &[("CLAUDE_CONFIG_DIR", home.text().as_str())]).await;
        let id = add_provider(&db, "ds", "sk-ds-12345678").await;
        let provider = model_provider_service::list_all(&db.conn).await.unwrap().remove(0);
        for (protocol, no_address) in [
            (ProviderProtocol::AnthropicMessages, false),
            (ProviderProtocol::OpenaiChat, true),
        ] {
            let endpoint = ProviderEndpoint {
                protocol,
                base_url: "https://moved.example/v1".to_owned(),
            };
            let moved = model_provider::ActiveModel {
                id: Set(provider.id),
                endpoints_json: Set(serde_json::to_string(&[endpoint]).unwrap()),
                ..Default::default()
            };
            moved.update(&db.conn).await.unwrap();

            let list = sources_of(&db, &home, CLAUDE).await;
            assert_eq!(list.sources[0].no_address, no_address, "{protocol:?}");
            let (command, data) = (LaunchCommand::default(), home.path("data"));
            let launch = resolve_launch_for_instance(&db, &id, command, None, &data, true).await;
            assert_eq!(launch.is_err(), no_address, "{protocol:?}");
        }
    }

    /// Finding out what a source runs with reads files, and a list says a lot
    /// of each. Its order is the one the picker has.
    #[tokio::test]
    async fn each_source_is_looked_at_once() {
        let home = Home::with(&[("settings.json", claude_on("sk-looked-at-once").as_str())]);
        let db = db_with(CLAUDE, &[("CLAUDE_CONFIG_DIR", home.text().as_str())]).await;
        let data = home.path("data");
        testing::own(&db, CLAUDE).await;
        let off = testing::add(&db, CLAUDE, "off").await;
        testing::turn_off(&db, &off).await;
        let one = testing::add(&db, CLAUDE, "one").await;
        let same_key = add_provider(&db, "same-key", "sk-looked-at-once").await;
        let new = NewInstance::login(CLAUDE, "work");
        let work = agent_instance_service::create(&db.conn, new).await.unwrap().id;

        for (turned_off, by_left) in [
            (None, vec![&one, &same_key, &work]),
            // The own settings are that source, and off with it.
            (Some(&same_key), vec![&one, &work]),
            (Some(&one), vec![&work]),
            (Some(&work), vec![]),
        ] {
            if let Some(id) = turned_off {
                testing::turn_off(&db, id).await;
            }
            let (list, looks) = count_resolutions(sources_of(&db, &home, CLAUDE)).await;
            assert_eq!(looks, 5, "{turned_off:?}");
            assert_eq!(list.own_as.as_ref(), Some(&same_key));
            assert_eq!(list.by_left.iter().collect::<Vec<_>>(), by_left);
            match &list.next {
                PickOutcome::Picked(picked) => assert_eq!(by_left.first(), Some(&&picked.instance)),
                PickOutcome::NoSource { why } => {
                    assert_eq!((why, by_left.len()), (&NoSource::AllOff, 0));
                }
                other => panic!("nothing is left to the user: {other:?}"),
            }
            let next = picker::preview(&db, &data, CLAUDE, None);
            let (next, looks) = count_resolutions(next).await;
            assert_eq!((next.unwrap(), looks), (list.next, 5));
        }
    }

    /// Where another login of Codex could go depends on its own home, too.
    #[tokio::test]
    async fn codex_is_looked_at_once_with_the_ways_to_add_a_login() {
        let kind = AgentType::Codex;
        let home = Home::with(&[("codex/auth.json", "{}"), ("data/there", "")]);
        let own = home.path("codex").display().to_string();
        let db = db_with(kind, &[("CODEX_HOME", own.as_str())]).await;
        testing::own(&db, kind).await;
        testing::add(&db, kind, "one").await;
        testing::add(&db, kind, "two").await;
        let (list, looks) = count_resolutions(sources_of(&db, &home, kind)).await;
        assert_eq!((list.sources.len(), looks), (3, 3));
        let data = home.path("data");
        let offered = account_modes_offered(&db, &data, kind).await;
        assert_eq!(list.add.account_modes, offered);
    }

    /// It isn't what the agent runs on, so it is no part of its own settings.
    #[tokio::test]
    async fn a_key_the_agent_leaves_in_the_login_shell_can_be_added() {
        let home = Home::with(&[
            (".credentials.json", r#"{"claudeAiOauth": {"accessToken": "tok"}}"#),
            (".claude.json", r#"{"oauthAccount": {"emailAddress": "me@example.com"}}"#),
        ]);
        let db = db_with(CLAUDE, &[("CLAUDE_CONFIG_DIR", home.text().as_str())]).await;
        agent_instance_service::put_own(&db.conn, CLAUDE, true).await.unwrap();
        let shell = [
            ("ANTHROPIC_AUTH_TOKEN", "sk-ds-12345678"),
            ("ANTHROPIC_BASE_URL", "https://api.deepseek.com/anthropic"),
        ];
        with_shell(&shell, async {
            let list = sources_of(&db, &home, CLAUDE).await;
            let [own] = list.sources.as_slice() else {
                panic!("not one source: {:?}", list.sources);
            };
            assert_eq!(own.account.as_deref(), Some("me@example.com"));
            assert!(!own.by_key);
            let variable = FoundIn::Variable {
                name: "ANTHROPIC_AUTH_TOKEN".to_owned(),
            };
            let left = FoundSource {
                which: FoundWhich::Key,
                account: None,
                host: Some("api.deepseek.com".to_owned()),
                key_hint: Some("5678".to_owned()),
                found_in: Some(variable),
            };
            assert_eq!(list.found, [left]);

            add_provider(&db, "ds", "sk-ds-12345678").await;
            let list = sources_of(&db, &home, CLAUDE).await;
            assert!(list.found.is_empty(), "{:?}", list.found);
        })
        .await;
    }

    #[tokio::test]
    async fn a_source_that_is_passed_over_says_why() {
        let home = Home::with(&[]);
        let db = db_with(CLAUDE, &[("CLAUDE_CONFIG_DIR", home.text().as_str())]).await;
        let data = home.path("data");
        let id = testing::add(&db, CLAUDE, "one").await;
        let other = testing::add(&db, CLAUDE, "other").await;
        let route = route::route_of(&db, &data, &id).await;
        for (reason, told) in [
            (OutReason::ServiceDown, Some(SourceOut::ServiceDown)),
            (OutReason::NoBalance, Some(SourceOut::NoBalance)),
            // Its usage report says that.
            (OutReason::UsageLimit, None),
        ] {
            out::mark(&id, route.as_ref(), reason);
            let list = sources_of(&db, &home, CLAUDE).await;
            let outs: Vec<_> = list.sources.iter().map(|source| (&source.id, source.out)).collect();
            assert_eq!(outs, [(&id, told), (&other, None)], "{reason:?}");
            out::clear(&id, route.as_ref());
        }
    }

    const NOT_LISTED: Listed = Listed {
        own: false,
        own_removed: false,
        twin: false,
    };

    fn read_of(settings: OwnSettings, login_beside: Option<Option<String>>) -> OwnRead {
        OwnRead {
            settings,
            route: None,
            login_beside,
        }
    }

    #[test]
    fn what_cant_be_told_is_offered_only_once_it_was_taken_out() {
        let read = read_of(OwnSettings::Unknown, None);
        assert!(found(&read, &HashMap::new(), NOT_LISTED).is_empty());
        let removed = Listed {
            own_removed: true,
            ..NOT_LISTED
        };
        let offered = found(&read, &HashMap::new(), removed);
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].which, FoundWhich::Own);
        // Nothing is there to put back.
        let read = read_of(OwnSettings::Nothing, None);
        assert!(found(&read, &HashMap::new(), removed).is_empty());
    }

    #[tokio::test]
    async fn a_login_beside_a_key_is_offered_until_a_source_has_it() {
        let me = "me@example.com";
        let listed = Listed {
            own: true,
            ..NOT_LISTED
        };
        let read = read_of(OwnSettings::Unknown, Some(Some(me.to_owned())));
        let offered = found(&read, &HashMap::new(), listed);
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].which, FoundWhich::Login);
        assert_eq!(offered[0].account.as_deref(), Some(me));

        let home = Home::with(&[]);
        let db = db_with(CLAUDE, &[("CLAUDE_CONFIG_DIR", home.text().as_str())]).await;
        let new = NewInstance::login(CLAUDE, "work");
        let id = agent_instance_service::create(&db.conn, new).await.unwrap().id;
        let row = agent_instance_service::get_row(&db.conn, &id).await.unwrap().unwrap();
        let with = |account: &str| {
            let route = LastRoute {
                account: Some(account.to_owned()),
                ..LastRoute::default()
            };
            let added = Added {
                row: row.clone(),
                route: Some(route),
                no_address: false,
            };
            HashMap::from([(id.clone(), added)])
        };
        assert_eq!(found(&read, &with("you@example.com"), listed).len(), 1);
        assert!(found(&read, &with(me), listed).is_empty());
    }
}
