//! Test doubles for every frozen trait of this crate, behind the
//! `test-utils` feature (always on in the dependent crates' dev-dependencies).
//!
//! Each double is programmable (preset answers, delays, failures) and records
//! what it was asked, so a stream can test its side of an interface without
//! anyone else's implementation:
//!
//! | Trait | Double | Module |
//! |---|---|---|
//! | [`crate::runtime::RuntimeHandle`] | [`FakeRuntime`] | [`runtime`] |
//! | [`crate::runtime::ExtensionLifecycle`] | [`FakeLifecycle`] | [`runtime`] |
//! | [`crate::runtime::TransportLifecycle`] (receives `ProcessAttachment`) | [`FakeTransport`] | [`runtime`] |
//! | [`crate::runtime::InboundDispatcher`] | [`FakeDispatcher`] | [`runtime`] |
//! | [`crate::runtime::ActivationSource`] | [`FakeActivationSource`] | [`runtime`] |
//! | [`crate::runtime::DevLinkReload`] | [`FakeDevLinkReload`] | [`runtime`] |
//! | [`crate::hooks::ExtensionHooks`] | [`FakeHooks`] | [`hooks`] |
//! | [`crate::tools::ExtensionToolProvider`] | [`FakeToolProvider`] | [`tools`] |
//! | [`crate::agents::ExtensionAgentCatalog`] | [`FakeAgentCatalog`] | [`agents`] |
//! | [`crate::agents::PreparedAgentLaunch`] | [`FakeAgentLaunch`] | [`agents`] |
//! | install-side traits (`SourceRegistry`, `GitCredentialProvider`, backup) | see [`install`] | [`install`] |
//! | `SettingsAccess` | see [`settings`] | [`settings`] |
//! | CLI wire server | see [`cli_wire`] | [`cli_wire`] |
//! | `McpLaunchIssuer`, MCP relay endpoint | see [`mcp`] | [`mcp`] |
//! | [`crate::hooks::workspace::WorkspaceHooks`] (phase two) | [`FakeWorkspaceHooks`] | [`workspace`] |
//! | [`crate::mounts::ExtensionUsageSources`] (phase two) | [`FakeUsageSources`] | [`workspace`] |
//!
//! The gate needs no double: [`crate::gate::RevocationGate`] is the real
//! thing and cheap to create; pass one to [`FakeLifecycle::with_gate`] to
//! have starts publish and revocations revoke for real.
//!
//! Doubles that wait (delayed or held answers) use tokio time and must run
//! inside a tokio runtime; tests advance paused time instead of sleeping.
//! Helpers here panic on invalid input: they are for tests only.

pub mod agents;
pub mod cli_wire;
pub mod hooks;
pub mod install;
pub mod mcp;
pub mod runtime;
pub mod settings;
pub mod tools;
pub mod workspace;

pub use agents::{FakeAgentCatalog, FakeAgentLaunch};
pub use hooks::{FakeHooks, HookCall};
pub use runtime::{
    process_call, DispatchedCall, FakeActivationSource, FakeDevLinkReload, FakeDispatcher,
    FakeLifecycle, FakeRuntime, FakeTransport, HeldCall, LifecycleCall, RecordedMessage, Reply,
    SwitchNote,
};
pub use tools::{FakeToolProvider, RecordedToolCall, ToolReply};
pub use workspace::{FakeUsageSources, FakeWorkspaceHooks, WorkspaceHookCall};

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use crate::ids::{
    ActivationId, ActivationRef, ContentSha256, ExtensionId, InstanceId, LinkGeneration,
};
use crate::manifest::Manifest;
use crate::runtime::{ActivationSpec, ActiveExtension, LaunchSettings, Revision, RunMode};

/// `id` as an [`ExtensionId`]. Panics when it is not valid.
pub fn ext_id(id: &str) -> ExtensionId {
    id.parse()
        .unwrap_or_else(|error| panic!("test extension id {id:?}: {error}"))
}

/// `id` as an [`InstanceId`] (`acme.board` or `dev:acme.board`). Panics when
/// it is not valid.
pub fn instance(id: &str) -> InstanceId {
    id.parse()
        .unwrap_or_else(|error| panic!("test instance id {id:?}: {error}"))
}

/// `(instance, activation)` as an [`ActivationRef`], e.g.
/// `activation("acme.board", "a1")`. Panics when either is not valid.
pub fn activation(instance_id: &str, activation_id: &str) -> ActivationRef {
    ActivationRef::new(
        instance(instance_id),
        ActivationId::new(activation_id)
            .unwrap_or_else(|error| panic!("test activation id {activation_id:?}: {error}")),
    )
}

/// The smallest manifest `id` can have: format 1, version `1.0.0`, any Codeg
/// (`>=0.0.0`), API 1, the id as its English title, no runtime, no
/// capabilities, no contributions. Panics if the manifest type rejects it.
pub fn minimal_manifest(id: &str) -> Arc<Manifest> {
    let value = serde_json::json!({
        "format": 1,
        "id": id,
        "version": "1.0.0",
        "codeg": ">=0.0.0",
        "api": 1,
        "title": { "en": id }
    });
    let manifest: Manifest = serde_json::from_value(value)
        .unwrap_or_else(|error| panic!("minimal manifest for {id:?}: {error}"));
    Arc::new(manifest)
}

/// The revision a test instance runs: a fixed tree hash for an installed
/// copy, link generation 1 for a development link.
pub fn test_revision(instance: &InstanceId) -> Revision {
    if instance.is_dev() {
        Revision::Dev {
            link_generation: LinkGeneration::new(1),
        }
    } else {
        Revision::Installed {
            content_sha256: ContentSha256::from_bytes([0xab; 32]),
        }
    }
}

/// An [`ActivationSpec`] for `instance_id` (`acme.board` or
/// `dev:acme.board`) in normal mode: `manifest`, [`test_revision`], package
/// and data directories under `/fake/extensions/` (never created), no granted
/// capabilities, no settings. Adjust the fields a test cares about.
pub fn activation_spec(instance_id: &str, manifest: Arc<Manifest>) -> ActivationSpec {
    let instance = instance(instance_id);
    let ext = instance.extension_id().as_str();
    let (package_dir, data_dir) = if instance.is_dev() {
        (
            PathBuf::from("/fake/dev-links").join(ext),
            PathBuf::from("/fake/extensions/data/dev").join(ext),
        )
    } else {
        (
            PathBuf::from("/fake/extensions/installs").join(ext),
            PathBuf::from("/fake/extensions/data").join(ext),
        )
    };
    ActivationSpec {
        revision: test_revision(&instance),
        instance,
        package_dir,
        data_dir,
        manifest,
        granted: BTreeSet::new(),
        settings: LaunchSettings::default(),
        mode: RunMode::Normal,
    }
}

/// The [`ActiveExtension`] that [`activation_spec`] becomes once published
/// as `activation`.
pub fn active_extension(activation: ActivationRef, manifest: Arc<Manifest>) -> ActiveExtension {
    let spec = activation_spec(&activation.instance.to_string(), manifest);
    ActiveExtension {
        activation,
        revision: spec.revision,
        package_dir: spec.package_dir,
        data_dir: spec.data_dir,
        manifest: spec.manifest,
        granted: spec.granted,
    }
}
