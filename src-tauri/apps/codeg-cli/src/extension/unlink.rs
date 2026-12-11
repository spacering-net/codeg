//! `codeg-cli extension unlink ID`: removes the development link of `ID`
//! (`route::DEV_UNLINK`), the way `codeg-cli extension dev` does when it
//! ends with Ctrl-C. For a link made with `dev --no-follow`, which outlives
//! its command. The runtime drains `dev:<id>` and resumes the installed copy
//! the link paused. `ID` is `<publisher>.<name>` or `dev:<publisher>.<name>`.
//! Nothing linked is not a failure (exit 0, `unlinked: false`): the command
//! is the clean-up step and may run twice.

use std::io::Write;
use std::str::FromStr;

use codeg_extension::cli_wire::DevUnlinkRequest;
use codeg_extension::ids::{ExtensionId, DEV_INSTANCE_PREFIX};

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::client::{json_line, text_line, HostClient};
use super::UnlinkArgs;

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &UnlinkArgs, env: &Env) -> Result<i32, Failure> {
    let id = linked_id_arg(&args.id)?;
    let client = HostClient::connect(global, env).await?;
    unlink(&client, id, args.json, &mut std::io::stdout()).await
}

/// The extension id of `raw`: `<publisher>.<name>`, with or without the
/// `dev:` of its link.
fn linked_id_arg(raw: &str) -> Result<ExtensionId, Failure> {
    let bare = raw.strip_prefix(DEV_INSTANCE_PREFIX).unwrap_or(raw);
    ExtensionId::from_str(bare).map_err(|error| {
        Failure::usage(
            "invalid_extension_id",
            format!("{error}; give the linked extension as <publisher>.<name> or dev:<publisher>.<name>"),
        )
    })
}

async fn unlink(
    client: &HostClient,
    id: ExtensionId,
    json: bool,
    out: &mut dyn Write,
) -> Result<i32, Failure> {
    let answer = client
        .dev_unlink(&DevUnlinkRequest { id: id.clone() })
        .await?;
    if json {
        json_line(out, &answer);
    } else if answer.unlinked {
        text_line(
            out,
            &format!("unlinked {DEV_INSTANCE_PREFIX}{id}; an installed {id} it paused runs again"),
        );
    } else {
        text_line(out, &format!("{DEV_INSTANCE_PREFIX}{id} was not linked"));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use codeg_extension::cli_wire::{route, DevUnlinkResponse};
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply};
    use serde_json::json;

    use super::super::client::fake_client;
    use super::*;

    #[tokio::test]
    async fn unlink_removes_the_link_and_twice_is_fine() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(
            route::DEV_UNLINK,
            FakeReply::ok(DevUnlinkResponse { unlinked: true }),
        );
        server.reply(
            route::DEV_UNLINK,
            FakeReply::ok(DevUnlinkResponse { unlinked: false }),
        );
        let client = fake_client(&server).await;

        let mut out: Vec<u8> = Vec::new();
        let id = linked_id_arg("dev:acme.board").expect("a link");
        assert_eq!(
            unlink(&client, id, false, &mut out)
                .await
                .expect("unlinked"),
            0
        );
        let text = String::from_utf8_lossy(&out);
        assert!(text.starts_with("unlinked dev:acme.board"), "{text}");

        let mut out: Vec<u8> = Vec::new();
        let id = linked_id_arg("acme.board").expect("an id");
        assert_eq!(
            unlink(&client, id, true, &mut out).await.expect("answered"),
            0
        );
        let answer: serde_json::Value = serde_json::from_slice(&out).expect("one JSON line");
        assert_eq!(answer, json!({ "unlinked": false }));

        assert_eq!(
            server.bodies(route::DEV_UNLINK),
            vec![json!({ "id": "acme.board" }), json!({ "id": "acme.board" })]
        );
    }

    #[test]
    fn unlink_bad_id_is_a_usage_error() {
        for raw in ["Acme.X", "acme", "dev:", "dev:acme", ""] {
            let failure = linked_id_arg(raw).expect_err(raw);
            assert_eq!(failure.exit_code(), 2, "{raw}");
            assert_eq!(failure.code, "invalid_extension_id");
        }
    }
}
