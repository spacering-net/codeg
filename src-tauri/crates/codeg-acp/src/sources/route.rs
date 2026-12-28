//! Where a source leads: the address, the account, the key. Two that lead to
//! the same place are one source to the user.

use std::path::Path;

use codeg_protocol::agent::{AccountMode, AgentInstanceId, LastRoute, ResolvedLaunch, SourceType};

use super::own;
use crate::agents::resolver::LaunchCommand;
use crate::commands::acp::{launch_env_map, resolve_launch_for_instance, route_of_launch};
use crate::db::entities::agent_instance;
use crate::db::service::agent_instance_service;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::usage_limits::ownership::EffectiveEnv;

/// Where a session on `id` goes and with what, from its launch and the files
/// of its home; nothing is started. `None` when it can't be told or `id` was
/// removed.
#[codeg_macros::boxed_async]
pub async fn route_of(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
) -> Option<LastRoute> {
    if id.is_default() {
        return own::known(db, data_dir, id.kind()).await.route;
    }
    let (_, route) = launched(db, data_dir, id).await?;
    Some(route)
}

/// The launch of `id`, one that was added, and where it leads.
pub(super) async fn launched(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
) -> Option<(ResolvedLaunch, LastRoute)> {
    let command = LaunchCommand::default();
    let launch = match resolve_launch_for_instance(db, id, command, None, data_dir, true).await {
        Ok(launch) => launch,
        Err(error) => {
            tracing::info!(target: "codeg_lib::sources::route", %id, %error,
                "a source can't be started, nor can be told where it leads");
            return None;
        }
    };
    let mut route = route_of_launch(&launch);
    if route.credential.is_none() && route.base_url.is_none() {
        let env = EffectiveEnv::new(launch_env_map(&launch));
        route.account = own::account_in_files(id.kind(), &env).await;
    }
    Some((launch, route))
}

/// Whether two sources are the same one: the same key at the same address, or
/// the same account without an address of its own. Two accounts nobody can
/// name aren't.
pub fn same(a: &LastRoute, b: &LastRoute) -> bool {
    match (&a.credential, &b.credential) {
        (Some(one), Some(other)) => one == other && address(a) == address(b),
        (None, None) => {
            address(a).is_none()
                && address(b).is_none()
                && a.account
                    .as_deref()
                    .zip(b.account.as_deref())
                    .is_some_and(|(one, other)| same_name(one, other))
        }
        _ => false,
    }
}

/// Whether a CLI's own settings lead somewhere else now than its last turn
/// went. What either doesn't know is no difference, so a login nobody can
/// name stays the one it was.
pub fn moved(last: &LastRoute, now: &LastRoute) -> bool {
    let differ = |one: &Option<String>, other: &Option<String>| match (one, other) {
        (Some(one), Some(other)) => !same_name(one, other),
        _ => false,
    };
    last.credential != now.credential
        || address(last) != address(now)
        || differ(&last.account, &now.account)
        || differ(&last.provider, &now.provider)
}

/// Whether both go to one address, whoever's the account or key is.
pub fn same_address(a: &LastRoute, b: &LastRoute) -> bool {
    address(a) == address(b)
}

/// Whether the source `id` leads somewhere else `now` than its `last` turn
/// went, which the conversation tells. Another key in Codeg's own form for the
/// same address is the user's change of that source ([`is_outdated`]); the
/// CLI's own settings may be anybody's.
pub fn leads_elsewhere(id: &AgentInstanceId, last: &LastRoute, now: &LastRoute) -> bool {
    if id.is_default() {
        moved(last, now)
    } else {
        !same_address(last, now)
    }
}

/// Whether a session opened on the source `id` when it led to `opened` has to
/// be opened again now that it leads to `now`: a process keeps the key it was
/// started with. A login has no key here, so one that was only renewed is the
/// same.
pub fn is_outdated(id: &AgentInstanceId, opened: &LastRoute, now: &LastRoute) -> bool {
    opened.credential != now.credential || leads_elsewhere(id, opened, now)
}

fn address(route: &LastRoute) -> Option<&str> {
    let base = route.base_url.as_deref()?.trim().trim_end_matches('/');
    (!base.is_empty()).then_some(base)
}

pub(super) fn same_name(one: &str, other: &str) -> bool {
    one.trim().eq_ignore_ascii_case(other.trim())
}

/// The listed source that is the same as `kind`'s own settings; `None` when
/// those are a source by themselves, aren't in the list or can't be told.
#[codeg_macros::boxed_async]
pub async fn own_as(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> Option<AgentInstanceId> {
    let rows = match agent_instance_service::list_rows(&db.conn, Some(kind), false).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::sources::route", %kind, %error,
                "the agent's sources were not read");
            return None;
        }
    };
    let any = |own: bool| rows.iter().any(|row| row.slug.is_none() == own);
    if !any(true) || !any(false) {
        return None;
    }
    let own = own::known(db, data_dir, kind).await.route?;
    for row in rows.iter().filter(|row| row.slug.is_some()) {
        let Ok(id) = agent_instance_service::id_of(row) else {
            continue;
        };
        if is_own(&own, row, route_of(db, data_dir, &id).await.as_ref()) {
            return Some(id);
        }
    }
    None
}

/// Whether `row`, which leads to `route`, is what the kind's own settings
/// (`own`) use.
pub(super) fn is_own(
    own: &LastRoute,
    row: &agent_instance::Model,
    route: Option<&LastRoute>,
) -> bool {
    // One login, read from one folder: the same, with or without a name.
    let one_login = own.credential.is_none() && address(own).is_none() && is_own_login(row);
    one_login || route.is_some_and(|route| same(own, route))
}

/// Whether `row` is the login in its kind's own folder.
pub(super) fn is_own_login(row: &agent_instance::Model) -> bool {
    let mode = row
        .account_mode
        .as_deref()
        .and_then(agent_instance_service::parse_account_mode);
    agent_instance_service::source_type_of(row) == SourceType::Login
        && mode == Some(AccountMode::SameFolder)
        && row.env_json.is_none()
        && row
            .share_with
            .as_deref()
            .is_none_or(|with| with == row.agent_type)
}

#[cfg(test)]
mod tests {
    use super::own::tests::{add_provider, claude_on, db_with, Home};
    use super::*;
    use crate::db::service::agent_instance_service::NewInstance;

    const CLAUDE: AgentType = AgentType::ClaudeCode;

    fn on_key(key: &str, base_url: Option<&str>) -> LastRoute {
        LastRoute {
            base_url: base_url.map(str::to_owned),
            credential: Some(key.to_owned()),
            ..LastRoute::default()
        }
    }

    fn on_login(account: Option<&str>) -> LastRoute {
        LastRoute {
            account: account.map(str::to_owned),
            ..LastRoute::default()
        }
    }

    #[test]
    fn the_same_key_at_the_same_address_is_the_same() {
        let one = on_key("k", Some("https://gw.example/v1"));
        assert!(same(&one, &on_key("k", Some("https://gw.example/v1/"))));
        assert!(!same(&one, &on_key("other", Some("https://gw.example/v1"))));
        assert!(!same(&one, &on_key("k", Some("https://gw.example/v2"))));
        assert!(!same(&one, &on_key("k", None)));
        assert!(same(&on_key("k", None), &on_key("k", Some(" "))));
    }

    #[test]
    fn a_login_is_the_same_by_its_account_alone() {
        let me = on_login(Some("me@example.com"));
        assert!(same(&me, &on_login(Some("Me@Example.com"))));
        assert!(!same(&me, &on_login(Some("you@example.com"))));
        // Two nobody can name may be two.
        assert!(!same(&on_login(None), &on_login(None)));
        assert!(!same(&me, &on_key("k", None)));
        // Sent somewhere else.
        let elsewhere = LastRoute {
            base_url: Some("https://gw.example".to_owned()),
            ..me.clone()
        };
        assert!(!same(&me, &elsewhere));
    }

    #[test]
    fn what_a_last_turn_did_not_say_is_no_change() {
        let me = on_login(Some("me@example.com"));
        assert!(!moved(&on_login(None), &me));
        assert!(!moved(&me, &on_login(None)));
        assert!(!moved(&on_login(None), &on_login(None)));
        assert!(moved(&me, &on_login(Some("you@example.com"))));
        // From a login to a key, to another key, to another address.
        let key = on_key("k", Some("https://gw.example"));
        assert!(moved(&me, &key));
        assert!(moved(&key, &on_key("other", Some("https://gw.example"))));
        assert!(moved(&key, &on_key("k", Some("https://other.example"))));
        assert!(!moved(&key, &on_key("k", Some("https://gw.example/"))));
        let named = |provider: &str| LastRoute {
            provider: Some(provider.to_owned()),
            ..key.clone()
        };
        assert!(moved(&named("a"), &named("b")));
        assert!(!moved(&named("a"), &key));
    }

    #[test]
    fn a_new_key_for_the_same_address_is_only_told_in_the_clis_own_settings() {
        let own = AgentInstanceId::default_for(CLAUDE);
        let listed = AgentInstanceId::new(CLAUDE, "gw").unwrap();
        let last = on_key("k", Some("https://gw.example"));
        let new_key = on_key("other", Some("https://gw.example/"));
        let new_address = on_key("k", Some("https://other.example"));
        assert!(leads_elsewhere(&own, &last, &new_key));
        assert!(!leads_elsewhere(&listed, &last, &new_key));
        for id in [&own, &listed] {
            assert!(leads_elsewhere(id, &last, &new_address));
            assert!(!leads_elsewhere(id, &last, &last));
        }
    }

    #[test]
    fn a_session_is_outdated_by_a_new_key_but_not_by_a_renewed_login() {
        let own = AgentInstanceId::default_for(CLAUDE);
        let listed = AgentInstanceId::new(CLAUDE, "gw").unwrap();
        let opened = on_key("k", Some("https://gw.example"));
        let me = on_login(Some("me@example.com"));
        for id in [&own, &listed] {
            let outdated = |now: &LastRoute| is_outdated(id, &opened, now);
            assert!(outdated(&on_key("other", Some("https://gw.example/"))));
            assert!(outdated(&on_key("k", Some("https://other.example"))));
            assert!(!outdated(&on_key("k", Some("https://gw.example/"))));
            // What is known of a login doesn't have its token.
            assert!(!is_outdated(id, &me, &me));
            assert!(!is_outdated(id, &on_login(None), &me));
        }
    }

    #[tokio::test]
    async fn only_a_login_in_the_kinds_own_folder_is_its_own() {
        let home = Home::with(&[]);
        let db = db_with(CLAUDE, &[("CLAUDE_CONFIG_DIR", home.text().as_str())]).await;
        let beside = NewInstance {
            account_mode: AccountMode::SameFolder,
            ..NewInstance::login(CLAUDE, "beside")
        };
        let env = [("SOME_KEY".to_owned(), "k".to_owned())].into();
        for (new, own) in [
            (beside, true),
            (NewInstance::login(CLAUDE, "work"), false),
            (NewInstance::key(CLAUDE, "keyed", env), false),
        ] {
            let slug = new.slug.clone();
            let id = agent_instance_service::create(&db.conn, new).await.unwrap().id;
            let row = agent_instance_service::get_row(&db.conn, &id).await.unwrap().unwrap();
            assert_eq!(is_own_login(&row), own, "{slug}");
            // It is what the kind runs on while that is a login too.
            assert_eq!(is_own(&on_login(None), &row, None), own, "{slug}");
            assert!(!is_own(&on_key("k", None), &row, None), "{slug}");
        }
        let keyed = add_provider(&db, "ds", "sk-ds").await;
        let row = agent_instance_service::get_row(&db.conn, &keyed).await.unwrap().unwrap();
        assert!(!is_own_login(&row));
    }

    #[tokio::test]
    async fn the_own_settings_are_the_source_with_their_key() {
        let home = Home::with(&[("settings.json", claude_on("sk-ds").as_str())]);
        let db = db_with(CLAUDE, &[("CLAUDE_CONFIG_DIR", home.text().as_str())]).await;
        let data = home.path("data");
        add_provider(&db, "other", "sk-other").await;
        let same_key = add_provider(&db, "ds", "sk-ds").await;
        let (one, other) = (
            route_of(&db, &data, &AgentInstanceId::default_for(CLAUDE)).await.unwrap(),
            route_of(&db, &data, &same_key).await.unwrap(),
        );
        assert!(same(&one, &other), "{one:?} {other:?}");

        // They aren't in the list yet.
        assert_eq!(own_as(&db, &data, CLAUDE).await, None);
        agent_instance_service::put_own(&db.conn, CLAUDE, true).await.unwrap();
        assert_eq!(own_as(&db, &data, CLAUDE).await, Some(same_key));

        home.put("settings.json", &claude_on("sk-third"));
        assert_eq!(own_as(&db, &data, CLAUDE).await, None);
    }
}
