//! `codeg-cli extension uninstall ID [-y]` (extensions plan §9.2):
//! confirms (the extension's data and secrets go with it; `-y` skips the
//! question), then `route::UNINSTALL`. `removed: false` (not installed)
//! exits 1. Stream C2.

use std::io::Write;
use std::str::FromStr;

use codeg_extension::cli_wire::{error_code, UninstallRequest};
use codeg_extension::ids::{ExtensionId, DEV_INSTANCE_PREFIX};
use codeg_protocol::cli_run::wire::Subtype;

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::client::{json_line, text_line, HostClient};
use super::install::ask;
use super::UninstallArgs;

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &UninstallArgs, env: &Env) -> Result<i32, Failure> {
    let id = extension_id_arg(&args.id)?;
    let client = HostClient::connect(global, env).await?;
    let yes = args.yes;
    remove(
        &client,
        id,
        |question| ask(question, yes),
        args.json,
        &mut std::io::stdout(),
    )
    .await
}

/// An installed extension's `ID`: `<publisher>.<name>`. A `dev:` id is a
/// development link, which `codeg-cli extension dev` manages.
pub(super) fn extension_id_arg(raw: &str) -> Result<ExtensionId, Failure> {
    if raw.starts_with(DEV_INSTANCE_PREFIX) {
        return Err(Failure::usage(
            "dev_link",
            format!(
                "{raw} is a development link, not an installed extension: the \
                 `codeg-cli extension dev` that made it removes it when it ends (Ctrl-C)"
            ),
        ));
    }
    ExtensionId::from_str(raw).map_err(|error| {
        Failure::usage(
            "invalid_extension_id",
            format!("{error}; an installed extension is <publisher>.<name>"),
        )
    })
}

/// Asks (`decide` gets the question), then removes `id`. Not installed is a
/// failure (exit 1).
async fn remove<F>(
    client: &HostClient,
    id: ExtensionId,
    decide: F,
    json: bool,
    out: &mut dyn Write,
) -> Result<i32, Failure>
where
    F: FnOnce(&str) -> Result<bool, Failure>,
{
    let question = format!("Remove {id} with its data and secrets?");
    if !decide(&question)? {
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            "declined",
            format!("declined: {id} was not removed"),
        ));
    }
    let request = UninstallRequest { id: id.clone() };
    let answer = client.uninstall(&request).await?;
    if !answer.removed {
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            error_code::NOT_FOUND,
            format!("{id} is not installed: nothing was removed"),
        ));
    }
    if json {
        json_line(out, &answer);
    } else {
        text_line(out, &format!("removed {id}"));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use codeg_extension::cli_wire::{route, UninstallResponse};
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply};
    use serde_json::json;

    use super::super::client::fake_client;
    use super::super::install::confirm_with;
    use super::*;

    #[tokio::test]
    async fn uninstall_confirms_then_removes() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(
            route::UNINSTALL,
            FakeReply::ok(UninstallResponse { removed: true }),
        );
        server.reply(
            route::UNINSTALL,
            FakeReply::ok(UninstallResponse { removed: false }),
        );
        let client = fake_client(&server).await;
        let id = extension_id_arg("acme.board").expect("valid id");

        let mut out: Vec<u8> = Vec::new();
        let code = remove(
            &client,
            id.clone(),
            |question| {
                confirm_with(
                    question,
                    true,
                    false,
                    &mut std::io::empty(),
                    &mut std::io::sink(),
                )
            },
            false,
            &mut out,
        )
        .await
        .expect("removed");
        assert_eq!(code, 0);
        assert_eq!(String::from_utf8_lossy(&out), "removed acme.board\n");

        let failure = remove(
            &client,
            id.clone(),
            |_| Ok(true),
            false,
            &mut std::io::sink(),
        )
        .await
        .expect_err("not installed");
        assert_eq!(failure.exit_code(), 1);
        assert_eq!(
            server.bodies(route::UNINSTALL),
            vec![json!({ "id": "acme.board" }), json!({ "id": "acme.board" })]
        );

        // Without -y the question is asked; "n" sends nothing.
        let mut prompt: Vec<u8> = Vec::new();
        let failure = remove(
            &client,
            id,
            |question| confirm_with(question, false, true, &mut Cursor::new("n\n"), &mut prompt),
            false,
            &mut std::io::sink(),
        )
        .await
        .expect_err("declined");
        assert_eq!(failure.code, "declined");
        assert!(String::from_utf8_lossy(&prompt)
            .contains("Remove acme.board with its data and secrets? [y/N]"));
        assert_eq!(server.bodies(route::UNINSTALL).len(), 2);
    }

    #[test]
    fn uninstall_bad_id_is_a_usage_error() {
        let failure = extension_id_arg("dev:acme.x").expect_err("a link");
        assert_eq!(failure.exit_code(), 2);
        assert_eq!(failure.code, "dev_link");
        for raw in ["Acme.X", "acme", "acme.x.y", ""] {
            let failure = extension_id_arg(raw).expect_err(raw);
            assert_eq!(failure.exit_code(), 2, "{raw}");
            assert_eq!(failure.code, "invalid_extension_id");
        }
    }
}
