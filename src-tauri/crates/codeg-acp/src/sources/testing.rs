//! Sources for the tests of what starts sessions, here and in the crates
//! above. Each has a host and a key of its own, so that one that is down or
//! has no balance left in a test is so in that test only.

use std::path::Path;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{AgentInstanceId, OutReason};

use super::{out, route};
use crate::db::service::agent_instance_service::{self, InstancePatch, NewInstance};
use crate::db::service::agent_setting_service::{
    self, AgentDefaultInput, ProviderBindingColumns,
};
use crate::db::service::model_provider_service;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::models::model_provider::ProviderProtocol;

/// The source `<kind>@<slug>`, last in the list, used automatically and named
/// after its slug.
pub async fn add(db: &AppDatabase, kind: AgentType, slug: &str) -> AgentInstanceId {
    list_agent(db, kind).await;
    let protocol = match kind {
        AgentType::Codex => ProviderProtocol::OpenaiResponses,
        _ => ProviderProtocol::AnthropicMessages,
    };
    let own = uuid::Uuid::new_v4().simple().to_string();
    let host = format!("https://{own}.example.com");
    let key = format!("sk-test-{own}");
    let provider =
        model_provider_service::create_single(&db.conn, slug, protocol, &host, &key).await;
    let binding = ProviderBindingColumns {
        provider_id: Some(provider.id),
        protocol: Some(protocol.as_str().to_owned()),
        model: None,
    };
    let new = NewInstance {
        name: slug.to_owned(),
        ..NewInstance::provider(kind, slug, binding)
    };
    agent_instance_service::create(&db.conn, new)
        .await
        .expect("the source")
        .id
}

/// `kind`'s own settings, last in the list and used automatically.
pub async fn own(db: &AppDatabase, kind: AgentType) -> AgentInstanceId {
    list_agent(db, kind).await;
    agent_instance_service::put_own(&db.conn, kind, true)
        .await
        .expect("its own settings");
    AgentInstanceId::default_for(kind)
}

async fn list_agent(db: &AppDatabase, kind: AgentType) {
    let listed = AgentDefaultInput {
        agent_type: kind,
        registry_id: kind.as_wire().into_owned(),
        default_sort_order: 0,
    };
    agent_setting_service::ensure_defaults(&db.conn, &[listed])
        .await
        .expect("the agent's settings");
}

/// Remove `id`, as the settings do in the database.
pub async fn remove(db: &AppDatabase, id: &AgentInstanceId) {
    agent_instance_service::tombstone(&db.conn, id)
        .await
        .expect("removed");
}

/// Have `id`'s service be down. Returns until when it is passed over.
pub async fn take_down(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
) -> DateTime<Utc> {
    let route = route::route_of(db, data_dir, id).await;
    out::mark(id, route.as_ref(), OutReason::ServiceDown);
    out::find(id, route.as_ref(), |_| false)
        .and_then(|out| out.until)
        .expect("it is down")
}

/// `id`'s service is there again.
pub async fn bring_back(db: &AppDatabase, data_dir: &Path, id: &AgentInstanceId) {
    let route = route::route_of(db, data_dir, id).await;
    out::clear(id, route.as_ref());
}

pub async fn turn_off(db: &AppDatabase, id: &AgentInstanceId) {
    let off = InstancePatch {
        enabled: Some(false),
        ..InstancePatch::default()
    };
    agent_instance_service::update(&db.conn, id, off)
        .await
        .expect("turned off");
}
