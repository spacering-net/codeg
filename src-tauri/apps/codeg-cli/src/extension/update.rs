//! `codeg-cli extension update ID [-y]` (extensions plan §9.2, §10.3
//! "更新"): `route::UPDATE_PREVIEW`; `UpToDate` prints the version and
//! exits 0; otherwise the staged preview goes through the same prompt and
//! confirm as `install` (the grant differences shown first). Stream C2.

use std::io::Write;

use codeg_extension::cli_wire::{ExtensionPreview, UpdatePreviewRequest, UpdatePreviewResponse};
use codeg_extension::ids::ExtensionId;

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::client::{json_line, text_line, HostClient};
use super::install::{ask_consent, confirm_staged, print_preview};
use super::uninstall::extension_id_arg;
use super::UpdateArgs;

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &UpdateArgs, env: &Env) -> Result<i32, Failure> {
    let id = extension_id_arg(&args.id)?;
    let client = HostClient::connect(global, env).await?;
    let request = UpdatePreviewRequest { id: id.clone() };
    let answer = client.update_preview(&request).await?;
    let (yes, json) = (args.yes, args.json);
    respond(
        &client,
        &id,
        &answer,
        |preview| {
            print_preview(preview, json, yes);
            ask_consent(preview, yes)
        },
        json,
        &mut std::io::stdout(),
    )
    .await
}

/// Up to date: says so (exit 0). Otherwise the staged update goes through
/// the same consent and confirm as `install`.
async fn respond<F>(
    client: &HostClient,
    id: &ExtensionId,
    answer: &UpdatePreviewResponse,
    decide: F,
    json: bool,
    out: &mut dyn Write,
) -> Result<i32, Failure>
where
    F: FnOnce(&ExtensionPreview) -> Result<bool, Failure>,
{
    match answer {
        UpdatePreviewResponse::UpToDate { version } => {
            if json {
                json_line(out, answer);
            } else {
                text_line(out, &format!("{id} is up to date ({version})"));
            }
            Ok(0)
        }
        UpdatePreviewResponse::Available { staged } => {
            confirm_staged(client, staged, decide, json, out).await
        }
    }
}

#[cfg(test)]
mod tests {
    use codeg_extension::cli_wire::{
        route, ExistingChange, ExistingInstall, InstallConfirmResponse,
    };
    use codeg_extension::grants::{GrantDiff, GrantItem, HighImpact};
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply};
    use codeg_extension::Capability;
    use serde_json::json;

    use super::super::client::fake_client;
    use super::super::install::{ask_consent_with, sample_staged, write_preview};
    use super::*;

    #[tokio::test]
    async fn update_up_to_date_exits_zero() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(
            route::UPDATE_PREVIEW,
            FakeReply::ok(UpdatePreviewResponse::UpToDate {
                version: "1.2.0".to_string(),
            }),
        );
        let client = fake_client(&server).await;
        let id = extension_id_arg("acme.board").expect("valid id");
        let answer = client
            .update_preview(&UpdatePreviewRequest { id: id.clone() })
            .await
            .expect("answered");

        let mut out: Vec<u8> = Vec::new();
        let code = respond(&client, &id, &answer, |_| Ok(true), false, &mut out)
            .await
            .expect("up to date");
        assert_eq!(code, 0);
        assert_eq!(
            String::from_utf8_lossy(&out),
            "acme.board is up to date (1.2.0)\n"
        );
        assert_eq!(
            server.bodies(route::UPDATE_PREVIEW),
            vec![json!({ "id": "acme.board" })]
        );
        assert!(server.bodies(route::INSTALL_CONFIRM).is_empty());
    }

    #[tokio::test]
    async fn update_available_goes_through_consent() {
        let mut staged = sample_staged();
        staged.preview.version = "1.3.0".to_string();
        staged.preview.existing = Some(ExistingInstall {
            version: "1.2.0".to_string(),
            source: staged.preview.source.clone(),
            change: ExistingChange::Update,
        });
        staged.preview.grant_changes = Some(GrantDiff {
            added: vec![GrantItem::Capability {
                capability: Capability::Notify,
            }],
            removed: Vec::new(),
            changed: Vec::new(),
            new_high_impact: vec![HighImpact::AddsAgentTools],
        });
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(
            route::UPDATE_PREVIEW,
            FakeReply::ok(UpdatePreviewResponse::Available {
                staged: staged.clone(),
            }),
        );
        server.reply(
            route::INSTALL_CONFIRM,
            FakeReply::ok(InstallConfirmResponse {
                id: "acme.board".parse().expect("valid id"),
                version: "1.3.0".to_string(),
                enabled: true,
                settings_need_repair: false,
                not_running: None,
            }),
        );
        let client = fake_client(&server).await;
        let id = extension_id_arg("acme.board").expect("valid id");
        let answer = client
            .update_preview(&UpdatePreviewRequest { id: id.clone() })
            .await
            .expect("answered");

        let mut shown: Vec<u8> = Vec::new();
        let mut prompt: Vec<u8> = Vec::new();
        let mut out: Vec<u8> = Vec::new();
        let code = respond(
            &client,
            &id,
            &answer,
            |preview| {
                write_preview(preview, false, false, "en", &mut std::io::sink(), &mut shown);
                ask_consent_with(preview, true, false, &mut std::io::empty(), &mut prompt)
            },
            false,
            &mut out,
        )
        .await
        .expect("updated");
        assert_eq!(code, 0);

        let shown = String::from_utf8_lossy(&shown);
        assert!(
            shown.contains("Updates the installed acme.board 1.2.0 → 1.3.0"),
            "{shown}"
        );
        assert!(shown.contains("  + capability notify"), "{shown}");
        assert!(shown.contains("  ! now also gives agents tools"), "{shown}");
        assert_eq!(
            server.bodies(route::INSTALL_CONFIRM),
            vec![json!({ "previewId": "p1", "consent": "b".repeat(64) })]
        );
        assert_eq!(
            String::from_utf8_lossy(&out),
            "installed acme.board 1.3.0\n"
        );
    }
}
