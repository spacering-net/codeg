//! `ext-contract-v2` (plan §11.5, K2 row): phase two only appends to the
//! frozen contract. The phase-one samples and vectors read, validate and
//! write back exactly as before; the phase-two sample (every §8.5 mount
//! point, the §7.6 hooks and events) validates; the new rules hold.

use std::path::PathBuf;

use codeg_extension::capability::{Capability, EventName, HookEvent};
use codeg_extension::contrib::ContributionSnapshot;
use codeg_extension::events::{ExtensionEvent, WorkspaceEvent};
use codeg_extension::grants::{consent_sha256, GrantSet};
use codeg_extension::hooks::workspace::{
    check_redirect_path, workspace_hook_bridge, ConversationCreateInput, ConversationCreateKind,
    WorktreeCreateInput,
};
use codeg_extension::hooks::{HookPayload, Origin};
use codeg_extension::manifest::{
    parse_manifest, parse_manifest_value, validate_manifest, ContributionKind, HostCompat,
    Manifest, ManifestProblem, MountIssue, RuntimeOnly,
};
use codeg_extension::mounts::{
    validate_contrib_result, ContribKind, ContribResult, MountDeclarations, SlashCommandResult,
};
use codeg_extension::protocol::HookOutput;
use codeg_extension::ContentSha256;
use serde_json::{json, Value};

const PHASE_ONE_MANIFESTS: [&str; 4] = [
    "manifest-minimal.json",
    "manifest-full.json",
    "manifest-native.json",
    "manifest-theme.json",
];

fn schema_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("schema")
}

fn read_json(path: PathBuf) -> Value {
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn sample(name: &str) -> Value {
    read_json(schema_dir().join("samples").join(name))
}

fn host() -> HostCompat {
    HostCompat::new(semver::Version::new(0, 53, 0))
}

fn manifest(value: &Value) -> Manifest {
    parse_manifest_value(value).unwrap_or_else(|error| panic!("{error}"))
}

/// The phase-two sample with `contributes` changed by `change`.
fn phase_two_with(change: impl FnOnce(&mut serde_json::Map<String, Value>)) -> Value {
    let mut value = sample("manifest-phase2.json");
    let contributes = value
        .get_mut("contributes")
        .and_then(Value::as_object_mut)
        .expect("contributes");
    change(contributes);
    value
}

fn problems(value: &Value) -> Vec<(String, ManifestProblem)> {
    validate_manifest(&manifest(value), &host())
        .issues
        .into_iter()
        .filter(|issue| issue.is_error())
        .map(|issue| (issue.path, issue.problem))
        .collect()
}

#[test]
fn contract_v2_phase_two_sample_validates() {
    let value = sample("manifest-phase2.json");
    let text = serde_json::to_string(&value).expect("serialize");
    let parsed = parse_manifest(text.as_bytes()).unwrap_or_else(|error| panic!("{error}"));
    let report = validate_manifest(&parsed, &host());
    assert!(report.issues.is_empty(), "{report:?}");
    assert_eq!(serde_json::to_value(&parsed).expect("serialize"), value);

    let c = &parsed.contributes;
    assert!(c.has_mounts());
    for capability in [
        Capability::TimelineWrite,
        Capability::HooksWorkspace,
        Capability::EventsWorkspace,
    ] {
        assert!(parsed.capabilities.contains(&capability), "{capability}");
    }
    let hooks: Vec<HookEvent> = c.hooks.iter().map(|hook| hook.event).collect();
    assert_eq!(
        hooks,
        [
            HookEvent::WorktreeCreateBefore,
            HookEvent::WorkspaceOpenBefore,
            HookEvent::ConversationCreateBefore
        ]
    );
    assert_eq!(c.events.len(), 6);
    for event in &c.events {
        assert_eq!(event.required_capability(), Capability::EventsWorkspace);
    }
    let declarations = MountDeclarations::from_contributes(c);
    assert!(!declarations.is_empty());
    assert_eq!(declarations.slash_commands.len(), 2);
    let counts = serde_json::to_value(c.counts()).expect("serialize");
    assert_eq!(counts["timelineItems"], json!(2));
    assert_eq!(counts["usageSources"], json!(1));
}

#[test]
fn contract_v2_v1_samples_still_validate_unchanged() {
    for name in PHASE_ONE_MANIFESTS {
        let value = sample(name);
        let parsed = manifest(&value);
        let report = validate_manifest(&parsed, &host());
        assert!(report.issues.is_empty(), "{name}: {report:?}");
        assert!(!parsed.contributes.has_mounts(), "{name}");
        assert_eq!(
            serde_json::to_value(&parsed).expect("serialize"),
            value,
            "{name}"
        );
    }
    // The contributions snapshot of phase one writes back without `mounts`.
    let snapshot_value = sample("contrib-snapshot.json");
    let snapshot: ContributionSnapshot =
        serde_json::from_value(snapshot_value.clone()).expect("snapshot");
    for extension in &snapshot.extensions {
        assert!(extension.mounts.is_empty());
    }
    assert_eq!(
        serde_json::to_value(&snapshot).expect("serialize"),
        snapshot_value
    );
}

#[test]
fn contract_v2_phase_two_names_round_trip() {
    for (name, capability) in [
        ("timeline:write", Capability::TimelineWrite),
        ("hooks:workspace", Capability::HooksWorkspace),
        ("events:workspace", Capability::EventsWorkspace),
    ] {
        assert_eq!(name.parse::<Capability>().expect(name), capability);
        assert_eq!(serde_json::to_value(capability).expect(name), json!(name));
    }
    assert!(Capability::HooksWorkspace.is_hook());
    assert!(Capability::EventsWorkspace.is_event());
    assert!(!Capability::TimelineWrite.is_hook() && !Capability::TimelineWrite.is_event());
    for name in [
        "worktree.create.before",
        "workspace.open.before",
        "conversation.create.before",
    ] {
        let hook: HookEvent = name.parse().expect(name);
        assert_eq!(hook.required_capability(), Capability::HooksWorkspace);
    }
    for name in [
        "workspace.opened",
        "workspace.closed",
        "workspace.archived",
        "worktree.created",
        "worktree.archived",
        "conversation.created",
    ] {
        let event: EventName = name.parse().expect(name);
        assert_eq!(event.as_str(), name);
    }
    for kind in ContribKind::ALL.iter().copied() {
        assert_eq!(ContribKind::from_name(kind.as_str()), Some(kind));
    }
}

#[test]
fn contract_v2_v1_grants_and_counts_serialize_unchanged() {
    let vectors = read_json(schema_dir().join("grants-vectors.json"));
    let cases = vectors["cases"].as_array().expect("cases");
    assert!(!cases.is_empty());
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let parsed = manifest(&case["manifest"]);
        let grants = GrantSet::from_manifest(&parsed);
        assert_eq!(
            grants.canonical_json(),
            case["canonical"].as_str().expect("canonical"),
            "{name}"
        );
        let content: ContentSha256 = case["contentSha256"]
            .as_str()
            .expect("contentSha256")
            .parse()
            .expect("content hash");
        assert_eq!(
            consent_sha256(&grants, &content).to_string(),
            case["consentSha256"].as_str().expect("consentSha256"),
            "{name}"
        );
    }
    for name in PHASE_ONE_MANIFESTS {
        let parsed = manifest(&sample(name));
        let counts = serde_json::to_value(parsed.contributes.counts()).expect("serialize");
        assert_eq!(
            counts.as_object().map(|fields| fields.len()),
            Some(13),
            "{name}: {counts}"
        );
    }
}

#[test]
fn contract_v2_mount_limits_are_enforced() {
    let many: Vec<Value> = (0..17)
        .map(|i| json!({ "id": format!("c{i}"), "name": format!("c{i}"), "title": { "en": "C" } }))
        .collect();
    let value = phase_two_with(|c| {
        c.insert("slashCommands".to_owned(), Value::Array(many));
    });
    assert!(problems(&value)
        .iter()
        .any(|(path, problem)| path == "/contributes/slashCommands"
            && *problem
                == ManifestProblem::TooManyContributions {
                    contribution: ContributionKind::SlashCommand,
                    count: 17,
                    max: 16,
                }));
    let value = phase_two_with(|c| {
        c.insert(
            "slashCommands".to_owned(),
            json!([{ "id": "bad", "name": "Not OK", "title": { "en": "x" } }]),
        );
    });
    assert!(problems(&value).iter().any(|(_, problem)| matches!(
        problem,
        ManifestProblem::InvalidMount {
            reason: MountIssue::SlashNameInvalid,
            ..
        }
    )));
}

#[test]
fn contract_v2_mount_references_must_exist() {
    let value = phase_two_with(|c| {
        c.insert(
            "workspaceActions".to_owned(),
            json!([{ "id": "x", "title": { "en": "X" }, "action": { "command": "missing" } }]),
        );
        c.insert(
            "sidebarViews".to_owned(),
            json!([{ "id": "v", "title": { "en": "V" }, "panel": "nowhere" }]),
        );
    });
    let found = problems(&value);
    assert!(found.contains(&(
        "/contributes/workspaceActions/0/action/command".to_owned(),
        ManifestProblem::UnknownReference {
            contribution: ContributionKind::Command,
            id: "missing".to_owned(),
        }
    )));
    assert!(found.contains(&(
        "/contributes/sidebarViews/0/panel".to_owned(),
        ManifestProblem::UnknownReference {
            contribution: ContributionKind::Panel,
            id: "nowhere".to_owned(),
        }
    )));
    // A file viewer needs a frame panel.
    let value = phase_two_with(|c| {
        c.insert(
            "fileViewers".to_owned(),
            json!([{ "id": "f", "title": { "en": "F" }, "patterns": ["*.x"], "panel": "issues" }]),
        );
    });
    assert!(problems(&value).contains(&(
        "/contributes/fileViewers/0/panel".to_owned(),
        ManifestProblem::PanelNotFrame {
            panel: "issues".to_owned()
        }
    )));
    // An action needs exactly one target; `insertText` only in the composer.
    let value = phase_two_with(|c| {
        c.insert(
            "sessionActions".to_owned(),
            json!([{ "id": "s", "title": { "en": "S" }, "action": { "insertText": "x" } }]),
        );
    });
    assert!(problems(&value).iter().any(|(_, problem)| matches!(
        problem,
        ManifestProblem::InvalidMount {
            reason: MountIssue::InsertTextNotAllowed,
            ..
        }
    )));
    // An action opens its panel as a tab or a page: it needs a placement.
    let value = phase_two_with(|c| {
        c.insert(
            "workspaceActions".to_owned(),
            json!([{ "id": "r", "title": { "en": "R" }, "action": { "panel": "report" } }]),
        );
    });
    assert!(problems(&value).contains(&(
        "/contributes/workspaceActions/0/action/panel".to_owned(),
        ManifestProblem::PanelNotPlaceable {
            panel: "report".to_owned()
        }
    )));
    // A panel without placements must be named by a mount point.
    let mut value = phase_two_with(|c| {
        c.remove("timelineItems");
        c.remove("composerActions");
    });
    if let Some(caps) = value["capabilities"].as_array_mut() {
        caps.retain(|cap| cap != "timeline:write");
    }
    assert!(problems(&value).contains(&(
        "/contributes/panels/0/placements".to_owned(),
        ManifestProblem::NoPlacements
    )));
}

#[test]
fn contract_v2_mounts_need_runtime() {
    let mut value = sample("manifest-phase2.json");
    value.as_object_mut().expect("object").remove("runtime");
    let found = problems(&value);
    for (key, what) in [
        ("timelineItems", RuntimeOnly::TimelineItems),
        ("toolRenderers", RuntimeOnly::ToolRenderers),
        ("slashCommands", RuntimeOnly::SlashCommands),
        ("attachmentSources", RuntimeOnly::AttachmentSources),
        ("workspaceBadges", RuntimeOnly::WorkspaceBadges),
        ("newWorkspaceItems", RuntimeOnly::NewWorkspaceItems),
        ("usageSources", RuntimeOnly::UsageSources),
    ] {
        assert!(
            found.contains(&(
                format!("/contributes/{key}"),
                ManifestProblem::RequiresRuntime { what }
            )),
            "{key}: {found:?}"
        );
    }
    // Declarative mount points do not.
    assert!(!found
        .iter()
        .any(|(path, _)| path.starts_with("/contributes/sidebarViews")
            || path.starts_with("/contributes/fileViewers")));
}

#[test]
fn contract_v2_timeline_items_need_timeline_write() {
    let mut value = sample("manifest-phase2.json");
    if let Some(caps) = value["capabilities"].as_array_mut() {
        caps.retain(|cap| cap != "timeline:write");
    }
    assert!(problems(&value).contains(&(
        "/contributes/timelineItems".to_owned(),
        ManifestProblem::MissingCapability {
            capability: Capability::TimelineWrite
        }
    )));
}

#[test]
fn contract_v2_title_hook_cannot_deny() {
    let value = phase_two_with(|c| {
        c.insert(
            "hooks".to_owned(),
            json!([{ "event": "conversation.create.before", "onError": "deny" }]),
        );
    });
    assert!(problems(&value).contains(&(
        "/contributes/hooks/0/onError".to_owned(),
        ManifestProblem::HookCannotDeny {
            event: HookEvent::ConversationCreateBefore
        }
    )));
}

#[test]
fn contract_v2_contrib_results_are_validated_per_kind() {
    let result = validate_contrib_result(
        ContribKind::SlashCommand,
        json!({ "kind": "replaceDraft", "text": "hello" }),
    )
    .expect("valid");
    assert_eq!(
        result,
        ContribResult::SlashCommand(SlashCommandResult::ReplaceDraft {
            text: "hello".to_owned()
        })
    );
    let too_long = "x".repeat(256 * 1024 + 1);
    assert!(validate_contrib_result(
        ContribKind::SlashCommand,
        json!({ "kind": "insertText", "text": too_long })
    )
    .is_err());
    assert!(validate_contrib_result(
        ContribKind::AttachmentResolve,
        json!({ "name": "", "text": "x" })
    )
    .is_err());
    assert!(validate_contrib_result(ContribKind::UsageReport, json!({ "accounts": [] })).is_ok());
    assert!(validate_contrib_result(ContribKind::ToolRender, json!(["keep"])).is_err());
}

#[test]
fn contract_v2_workspace_hook_outputs_decode() {
    let output = HookOutput::decode(
        HookEvent::WorktreeCreateBefore,
        json!({ "path": "/work/elsewhere", "deny": null }),
    )
    .expect("decode");
    assert_eq!(output.event(), HookEvent::WorktreeCreateBefore);
    let titled = HookOutput::decode(
        HookEvent::ConversationCreateBefore,
        json!({ "title": "Release notes" }),
    )
    .expect("decode");
    assert_eq!(titled.event(), HookEvent::ConversationCreateBefore);
    let payload = HookPayload::WorktreeCreateBefore(WorktreeCreateInput {
        folder_id: Some("3".to_owned()),
        repository_path: "/work/repo".to_owned(),
        path: "/work/repo-wt".to_owned(),
        branch: "feature".to_owned(),
        origin: Origin::User,
    });
    let wire = serde_json::to_value(&payload).expect("serialize");
    assert_eq!(wire["event"], json!("worktree.create.before"));
    assert_eq!(wire["payload"]["repositoryPath"], json!("/work/repo"));
    let back: HookPayload = serde_json::from_value(wire).expect("deserialize");
    assert_eq!(back.event(), HookEvent::WorktreeCreateBefore);
    let conversation = HookPayload::ConversationCreateBefore(ConversationCreateInput {
        agent: "codex".to_owned(),
        folder_id: None,
        kind: ConversationCreateKind::Regular,
        parent_conversation_id: None,
        title: Some("Fix the build".to_owned()),
        origin: None,
    });
    assert_eq!(
        serde_json::to_value(&conversation).expect("serialize")["payload"],
        json!({ "agent": "codex", "kind": "regular", "title": "Fix the build" })
    );
    // CCR(E2Efix6-1): `origin` is optional, written as `conversation.created`
    // writes it.
    let from_im = HookPayload::ConversationCreateBefore(ConversationCreateInput {
        agent: "codex".to_owned(),
        folder_id: Some("3".to_owned()),
        kind: ConversationCreateKind::Regular,
        parent_conversation_id: None,
        title: None,
        origin: Some(Origin::ChatChannel),
    });
    let wire = serde_json::to_value(&from_im).expect("serialize");
    assert_eq!(wire["payload"]["origin"], json!({ "kind": "chatChannel" }));
    let back: HookPayload = serde_json::from_value(wire).expect("deserialize");
    assert_eq!(back, from_im);
    assert!(check_redirect_path("relative/.git/wt").is_err());
}

#[test]
fn contract_v2_workspace_events_round_trip() {
    let event = ExtensionEvent::WorkspaceOpened(WorkspaceEvent {
        folder_id: "3".to_owned(),
        path: "/work/repo".to_owned(),
        origin: Some(Origin::User),
    });
    let wire = serde_json::to_value(&event).expect("serialize");
    assert_eq!(
        wire,
        json!({
            "event": "workspace.opened",
            "payload": { "folderId": "3", "path": "/work/repo", "origin": { "kind": "user" } }
        })
    );
    let back = ExtensionEvent::from_parts(EventName::WorkspaceOpened, wire["payload"].clone())
        .expect("from parts");
    assert_eq!(back, event);
    assert_eq!(back.required_capability(), Capability::EventsWorkspace);
}

#[tokio::test]
async fn contract_v2_noop_workspace_bridge_is_neutral() {
    // Nothing installs a bridge in this test binary: the empty one answers.
    let bridge = workspace_hook_bridge();
    assert!(!bridge.hooks.enabled());
    assert!(!bridge.wants(HookEvent::WorktreeCreateBefore));
    let result = bridge
        .hooks
        .worktree_create_before(WorktreeCreateInput {
            folder_id: None,
            repository_path: "/work/repo".to_owned(),
            path: "/work/repo-wt".to_owned(),
            branch: "b".to_owned(),
            origin: Origin::Cli,
        })
        .await;
    assert_eq!(result.path, None);
    assert!(!result.is_denied());
    assert!(result.deps.is_empty());
}
