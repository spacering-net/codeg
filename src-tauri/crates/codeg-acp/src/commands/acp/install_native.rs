//! Install, uninstall and version of Claude Code, Codex, OpenCode and Pi
//! ([`registry::AgentDistribution::Native`]): Codeg's own copies in the
//! runtime store, through the readiness service that detects what a launch
//! runs. A copy the user installed is found and used, never changed.

use std::sync::{Arc, Mutex, PoisonError};

use codeg_protocol::agent::BinaryOrigin;

use super::*;
use crate::readiness::{ReadinessService, UsedCopy, INSTALL_CANCELLED};
use crate::runtime_store::{Cli, InstallPhase, Platform};

/// The process's readiness service, and the CLI `agent_type` runs.
pub(super) fn native_service(
    agent_type: AgentType,
) -> Result<(Arc<ReadinessService>, Cli), AcpError> {
    let cli = Cli::from_agent_type(agent_type)
        .ok_or_else(|| AcpError::protocol(format!("{agent_type} has no native CLI")))?;
    let service = crate::readiness::running().ok_or_else(|| {
        AcpError::protocol("Codeg is still starting; try again in a moment".to_string())
    })?;
    Ok((service, cli))
}

/// The copy of `agent_type`'s CLI a launch runs. `None` when none is usable,
/// for an agent that is not native, and before readiness runs.
pub(crate) async fn located_native(agent_type: AgentType) -> Option<UsedCopy> {
    let (service, cli) = native_service(agent_type).ok()?;
    service.located(cli).await
}

/// Whether the vendor publishes its CLI for this machine.
pub(super) fn native_available() -> bool {
    Platform::current().is_some()
}

/// The version of the copy a launch runs. Before readiness runs, the one last
/// recorded.
pub(super) async fn native_displayed_version(
    agent_type: AgentType,
    setting: Option<&crate::db::entities::agent_setting::Model>,
) -> Option<String> {
    if native_service(agent_type).is_err() {
        return setting.and_then(|setting| setting.installed_version.clone());
    }
    located_native(agent_type).await.and_then(|used| used.version)
}

/// The version Codeg recommends: the pin, and for a native CLI the
/// compatibility manifest's tested version, which an install takes.
pub(super) fn recommended_version(meta: &registry::AcpAgentMeta) -> Option<String> {
    native_service(meta.agent_type)
        .ok()
        .and_then(|(service, _)| service.tested_version(meta.agent_type))
        .or_else(|| meta.registry_version().map(ToString::to_string))
}

/// Install Codeg's copy of `cli` (`version_override`, by default the tested
/// version) and answer its version. What is recorded is the version launches
/// run, which is the user's own when their copy goes first.
pub(super) async fn install_native_cli(
    service: &ReadinessService,
    cli: Cli,
    version_override: Option<&str>,
    task_id: &str,
    db: &AppDatabase,
    emitter: &EventEmitter,
) -> Result<String, AcpError> {
    let agent_type = cli.agent_type();
    let name = registry::get_agent_meta(agent_type).name;
    let version = match version_override {
        Some(raw) if !raw.trim().is_empty() => {
            Some(sanitize_custom_version(raw).ok_or_else(|| {
                AcpError::protocol(format!("invalid custom version: {}", raw.trim()))
            })?)
        }
        _ => None,
    };
    let target = version
        .clone()
        .or_else(|| service.tested_version(agent_type))
        .unwrap_or_default();
    emit_agent_install_event(
        emitter,
        task_id,
        AgentInstallEventKind::Log,
        format!("Installing {name} v{target}"),
    );
    let installed = service
        .install_cli(cli, version, phase_logger(task_id, emitter))
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;

    let used = service.located(cli).await;
    if let Some(note) = own_copy_note(name, used.as_ref()) {
        emit_agent_install_event(emitter, task_id, AgentInstallEventKind::Log, note);
    }
    let running = used
        .and_then(|used| used.version)
        .unwrap_or_else(|| installed.clone());
    agent_setting_service::set_installed_version(&db.conn, agent_type, Some(running))
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    emit_acp_agents_updated(emitter, "runtime_installed", Some(agent_type));
    Ok(installed)
}

/// Whether an install ended because the user stopped it.
pub(super) fn was_cancelled(error: &AcpError) -> bool {
    matches!(error, AcpError::Protocol(message) if message == INSTALL_CANCELLED)
}

/// Remove Codeg's copies of `cli`. Refused when there is none and launches
/// run the user's own. Answers the version launches run now, if any.
pub(super) async fn uninstall_native_cli(
    service: &ReadinessService,
    cli: Cli,
) -> Result<Option<String>, AcpError> {
    let name = registry::get_agent_meta(cli.agent_type()).name;
    let had_copy = service
        .uninstall_cli(cli)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    let used = service.located(cli).await;
    let left = used.as_ref().map(|used| used.program.clone());
    match binary_uninstall_left_user_install(name, had_copy, left) {
        Some(refused) => Err(refused),
        None => Ok(used.and_then(|used| used.version)),
    }
}

/// What the install log says when launches keep running a copy of the user's.
pub(super) fn own_copy_note(name: &str, used: Option<&UsedCopy>) -> Option<String> {
    let used = used.filter(|used| used.source.origin != BinaryOrigin::Codeg)?;
    Some(format!(
        "{name} still starts your own copy at {}{}; choose Codeg's copy in Agent Settings to \
         use this one",
        used.program.display(),
        used.version
            .as_deref()
            .map(|version| format!(" (v{version})"))
            .unwrap_or_default()
    ))
}

/// Logs each step of an install once, and a download at every tenth.
pub(super) fn phase_logger(
    task_id: &str,
    emitter: &EventEmitter,
) -> Arc<dyn Fn(InstallPhase) + Send + Sync> {
    let task_id = task_id.to_string();
    let emitter = emitter.clone();
    let last = Mutex::new(String::new());
    Arc::new(move |phase| {
        let line = phase_line(phase);
        let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
        if *last != line {
            emit_agent_install_event(&emitter, &task_id, AgentInstallEventKind::Log, line.clone());
            *last = line;
        }
    })
}

pub(super) fn phase_line(phase: InstallPhase) -> String {
    match phase {
        InstallPhase::Resolving => "Reading the release...".to_string(),
        InstallPhase::Downloading {
            done,
            total: Some(total),
        } if total > 0 => format!("Downloading... {}%", done.min(total) * 10 / total * 10),
        InstallPhase::Downloading { .. } => "Downloading...".to_string(),
        InstallPhase::Retrying { .. } => "Connection lost, trying again...".to_string(),
        InstallPhase::Verifying => "Verifying the download...".to_string(),
        InstallPhase::Unpacking => "Unpacking...".to_string(),
        InstallPhase::Validating => "Checking that it runs...".to_string(),
        InstallPhase::Activating => "Activating...".to_string(),
    }
}
