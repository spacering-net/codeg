//! `codeg-cli extension dev DIR` (extensions plan §9.2, §9.3): asks the
//! running Codeg to link the folder as `dev:<id>` (`route::DEV`). The
//! first time (or when the folder's grants changed) the host answers
//! `ConsentRequired`: the grants and high-impact abilities are printed and
//! the user is asked (`-y` agrees), then the request is sent again with the
//! preview's consent. Then it follows the instance's log (`route::LOGS`
//! long polls, as `logs -f`) until Ctrl-C, and unlinks (`route::DEV_UNLINK`)
//! on the way out; `--no-follow` returns after linking and leaves the link
//! for `codeg-cli extension unlink` (said on stderr). A relative DIR is
//! made absolute when the runtime is on this machine; with `--url` it must
//! already be absolute (a path on the server). Stream C2.

use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};

use codeg_extension::cli_wire::{
    error_code, DevLinkRequest, DevLinkResponse, DevUnlinkRequest, ExtensionPreview,
};
use codeg_extension::ids::{InstanceId, LinkGeneration};
use codeg_protocol::cli_run::wire::Subtype;

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::run::Signals;
use crate::Failure;

use super::client::{json_line, text_line, HostClient};
use super::install::{ask_consent, print_preview};
use super::logs::follow_until;
use super::DevArgs;

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &DevArgs, env: &Env) -> Result<i32, Failure> {
    let client = HostClient::connect(global, env).await?;
    let path = runtime_path(&args.dir, client.conn.remote)?;
    let (yes, json) = (args.yes, args.json);
    let linked = link(&client, path, |preview| {
        print_preview(preview, json, yes);
        ask_consent(preview, yes)
    })
    .await?;
    let mut out = std::io::stdout();
    write_linked(&linked, json, &mut out);
    if args.no_follow {
        if !json {
            let id = linked.instance.extension_id();
            text_line(
                &mut std::io::stderr(),
                &format!(
                    "codeg-cli: the link stays until `codeg-cli extension unlink {id}` (or \
                     Codeg restarts)"
                ),
            );
        }
        return Ok(0);
    }
    let mut err = std::io::stderr();
    if !json {
        let instance = &linked.instance;
        text_line(
            &mut err,
            &format!("codeg-cli: following the log of {instance}; Ctrl-C unlinks it"),
        );
    }
    // Installed only now: until here Ctrl-C ends the process the usual way
    // (also while the consent question waits on the terminal).
    let mut signals = Signals::install();
    follow_then_unlink(
        &client,
        &linked.instance,
        json,
        &mut out,
        &mut err,
        signals.recv(),
    )
    .await
}

/// The folder as the runtime should read it: with `--url` (the runtime is
/// elsewhere) it must already be absolute; locally a relative one is taken
/// from the current directory (`.` segments dropped; symbolic links are
/// left for the runtime, which checks the folder itself).
pub(super) fn runtime_path(dir: &Path, remote: bool) -> Result<String, Failure> {
    let Some(raw) = dir.to_str() else {
        return Err(Failure::usage(
            "invalid_path",
            format!("{} is not valid UTF-8", dir.display()),
        ));
    };
    if raw.is_empty() {
        return Err(Failure::usage("invalid_path", "the folder is empty"));
    }
    if remote {
        if looks_absolute(raw) {
            return Ok(raw.to_string());
        }
        return Err(Failure::usage(
            "relative_path",
            format!(
                "{raw} is relative, but the runtime is on another machine (--url): give the \
                 folder's absolute path on that machine"
            ),
        ));
    }
    if dir.is_absolute() {
        return Ok(raw.to_string());
    }
    let cwd = std::env::current_dir().map_err(|error| {
        Failure::new(
            Subtype::ErrorDuringExecution,
            "cwd_unavailable",
            format!("cannot read the current directory to resolve {raw}: {error}"),
        )
    })?;
    let absolute: PathBuf = cwd.join(dir).components().collect();
    absolute.to_str().map(str::to_string).ok_or_else(|| {
        Failure::usage(
            "invalid_path",
            format!("{} is not valid UTF-8", absolute.display()),
        )
    })
}

/// An absolute path on a machine of either kind: `/…`, `C:\…`, `C:/…` or
/// `\\server\…`.
fn looks_absolute(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    raw.starts_with('/')
        || raw.starts_with("\\\\")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/'))
}

/// A linked folder.
#[derive(Debug)]
struct Linked {
    instance: InstanceId,
    generation: LinkGeneration,
    paused_installed: bool,
    /// The runtime's answer, for `--json`.
    answer: DevLinkResponse,
}

/// The link, or the preview the user must agree to first (boxed: it is
/// large next to the link).
fn linked(answer: DevLinkResponse) -> Result<Linked, Box<ExtensionPreview>> {
    match &answer {
        DevLinkResponse::Linked {
            instance,
            generation,
            paused_installed,
            ..
        } => Ok(Linked {
            instance: instance.clone(),
            generation: *generation,
            paused_installed: *paused_installed,
            answer: answer.clone(),
        }),
        DevLinkResponse::ConsentRequired { preview } => Err(Box::new(preview.clone())),
    }
}

/// Links `path`; when the runtime asks for consent first, `decide` shows
/// the preview and asks, and the request goes again with the preview's
/// consent fingerprint.
async fn link<F>(client: &HostClient, path: String, decide: F) -> Result<Linked, Failure>
where
    F: FnOnce(&ExtensionPreview) -> Result<bool, Failure>,
{
    let first = DevLinkRequest {
        path: path.clone(),
        consent: None,
    };
    let preview = match linked(client.dev_link(&first).await?) {
        Ok(linked) => return Ok(linked),
        Err(preview) => *preview,
    };
    if !decide(&preview)? {
        return Err(Failure::new(
            Subtype::ErrorDuringExecution,
            "declined",
            format!("declined: {path} was not loaded"),
        ));
    }
    let again = DevLinkRequest {
        path,
        consent: Some(preview.consent_sha256.clone()),
    };
    linked(client.dev_link(&again).await?).map_err(|_| {
        Failure::new(
            Subtype::ErrorDuringExecution,
            error_code::CONSENT_MISMATCH,
            "the folder's grants changed while you were being asked; nothing was loaded",
        )
        .with_next_steps(["run the command again to see the new grants".to_string()])
    })
}

fn write_linked(linked: &Linked, json: bool, out: &mut dyn Write) {
    if json {
        json_line(out, &linked.answer);
        return;
    }
    let instance = &linked.instance;
    let generation = linked.generation;
    text_line(out, &format!("linked {instance} (generation {generation})"));
    if linked.paused_installed {
        let id = instance.extension_id();
        text_line(
            out,
            &format!("the installed {id} is paused while the link lasts"),
        );
    }
}

/// Follows the instance's log until `interrupt` fires, then unlinks it and
/// ends with the signal's exit code; the final message says what the
/// runtime answered (unlinked, no longer linked, or could not unlink). A
/// failure while following ends the command and leaves the link.
async fn follow_then_unlink<F>(
    client: &HostClient,
    instance: &InstanceId,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
    interrupt: F,
) -> Result<i32, Failure>
where
    F: Future<Output = i32>,
{
    let code = follow_until(client, instance, json, out, err, interrupt).await?;
    let request = DevUnlinkRequest {
        id: instance.extension_id().clone(),
    };
    let outcome = match client.dev_unlink(&request).await {
        Ok(answer) if answer.unlinked => format!("unlinked {instance}"),
        Ok(_) => format!("{instance} was no longer linked"),
        Err(failure) => {
            let message = &failure.message;
            format!("could not unlink {instance} ({message}); it may still be linked")
        }
    };
    Err(Failure::interrupted(code, format!("interrupted: {outcome}")))
}

#[cfg(test)]
mod tests {
    use codeg_extension::cli_wire::{route, DevUnlinkResponse, SourceView};
    use codeg_extension::runtime::RuntimeState;
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply};
    use serde_json::json;

    use super::super::client::fake_client;
    use super::super::install::{ask_consent_with, sample_preview, write_preview};
    use super::super::logs::{sample_answer, sample_line, LineWatch};
    use super::*;

    fn dev_preview() -> ExtensionPreview {
        let mut preview = sample_preview();
        preview.source = SourceView {
            kind: "dev".to_string(),
            spec: "/work/board".to_string(),
            resolved: None,
            index: None,
            official: false,
        };
        preview.content_sha256 = None;
        preview
    }

    fn linked_answer() -> DevLinkResponse {
        DevLinkResponse::Linked {
            instance: "dev:acme.board".parse().expect("valid instance"),
            generation: LinkGeneration::new(1),
            activation: None,
            runtime: RuntimeState::Starting,
            paused_installed: true,
        }
    }

    #[tokio::test]
    async fn dev_asks_consent_then_links() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(
            route::DEV,
            FakeReply::ok(DevLinkResponse::ConsentRequired {
                preview: dev_preview(),
            }),
        );
        server.reply(route::DEV, FakeReply::ok(linked_answer()));
        let client = fake_client(&server).await;

        let mut shown: Vec<u8> = Vec::new();
        let linked = link(&client, "/work/board".to_string(), |preview| {
            write_preview(preview, false, false, "en", &mut std::io::sink(), &mut shown);
            ask_consent_with(
                preview,
                true,
                false,
                &mut std::io::empty(),
                &mut std::io::sink(),
            )
        })
        .await
        .expect("linked");
        assert_eq!(linked.instance.to_string(), "dev:acme.board");
        assert!(linked.paused_installed);
        assert_eq!(
            server.bodies(route::DEV),
            vec![
                json!({ "path": "/work/board" }),
                json!({ "path": "/work/board", "consent": "b".repeat(64) }),
            ]
        );
        let shown = String::from_utf8_lossy(&shown);
        assert!(shown.contains("local development"), "{shown}");
        assert!(shown.contains("Grants:"), "{shown}");

        let mut out: Vec<u8> = Vec::new();
        write_linked(&linked, false, &mut out);
        let out = String::from_utf8_lossy(&out);
        assert!(
            out.contains("linked dev:acme.board (generation 1)"),
            "{out}"
        );
        assert!(out.contains("the installed acme.board is paused"), "{out}");

        // Without -y and without a terminal: nobody to ask, nothing linked.
        server.reply(
            route::DEV,
            FakeReply::ok(DevLinkResponse::ConsentRequired {
                preview: dev_preview(),
            }),
        );
        let failure = link(&client, "/work/board".to_string(), |preview| {
            ask_consent_with(
                preview,
                false,
                false,
                &mut std::io::empty(),
                &mut std::io::sink(),
            )
        })
        .await
        .expect_err("needs -y");
        assert_eq!(failure.code, "confirmation_required");
        assert!(failure.message.contains("-y"), "{}", failure.message);
        assert_eq!(server.bodies(route::DEV).len(), 3);

        // Consent asked twice in a row: the grants moved meanwhile.
        server.reply(
            route::DEV,
            FakeReply::ok(DevLinkResponse::ConsentRequired {
                preview: dev_preview(),
            }),
        );
        server.reply(
            route::DEV,
            FakeReply::ok(DevLinkResponse::ConsentRequired {
                preview: dev_preview(),
            }),
        );
        let failure = link(&client, "/work/board".to_string(), |_| Ok(true))
            .await
            .expect_err("moved");
        assert_eq!(failure.code, error_code::CONSENT_MISMATCH);
    }

    #[tokio::test]
    async fn dev_follows_logs_and_unlinks_on_interrupt() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(
            route::LOGS,
            FakeReply::ok(sample_answer(
                vec![sample_line(1, "starting"), sample_line(2, "ready")],
                2,
                false,
            )),
        );
        server.reply(
            route::LOGS,
            FakeReply::ok(sample_answer(vec![sample_line(3, "reloaded")], 3, false)),
        );
        server.reply_always(
            route::LOGS,
            FakeReply::ok(sample_answer(Vec::new(), 3, false)),
        );
        server.reply(
            route::DEV_UNLINK,
            FakeReply::ok(DevUnlinkResponse { unlinked: true }),
        );
        let client = fake_client(&server).await;
        let instance: InstanceId = "dev:acme.board".parse().expect("valid instance");

        // The "Ctrl-C" comes once the second poll's line is printed.
        let (done, interrupted) = tokio::sync::oneshot::channel();
        let mut out = LineWatch::new(3, done);
        let mut err: Vec<u8> = Vec::new();
        let failure =
            follow_then_unlink(&client, &instance, false, &mut out, &mut err, async move {
                let _ = interrupted.await;
                130
            })
            .await
            .expect_err("interrupted");
        assert_eq!(failure.exit_code(), 130);
        assert_eq!(failure.message, "interrupted: unlinked dev:acme.board");

        let text = out.text();
        let starting = text.find("starting");
        let ready = text.find("ready");
        let reloaded = text.find("reloaded");
        assert!(
            starting.is_some() && starting < ready && ready < reloaded,
            "{text}"
        );
        assert_eq!(server.bodies(route::LOGS).len(), 2);
        assert_eq!(
            server.bodies(route::DEV_UNLINK),
            vec![json!({ "id": "acme.board" })]
        );
        let last = server.requests().last().map(|request| request.path.clone());
        assert_eq!(last.as_deref(), Some("/api/cli_ext_dev_unlink"));
        assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
    }

    #[tokio::test]
    async fn dev_reports_the_unlink_as_the_runtime_answered() {
        let instance: InstanceId = "dev:acme.board".parse().expect("valid instance");
        for (reply, expected) in [
            (
                FakeReply::ok(DevUnlinkResponse { unlinked: false }),
                "interrupted: dev:acme.board was no longer linked",
            ),
            (
                FakeReply::error(500, "internal", "the runtime is busy"),
                "interrupted: could not unlink dev:acme.board",
            ),
        ] {
            let server = FakeCliServer::start().expect("start the fake runtime");
            server.reply_always(
                route::LOGS,
                FakeReply::ok(sample_answer(Vec::new(), 0, false)),
            );
            server.reply(route::DEV_UNLINK, reply);
            let client = fake_client(&server).await;
            let mut out: Vec<u8> = Vec::new();
            let mut err: Vec<u8> = Vec::new();
            let failure =
                follow_then_unlink(&client, &instance, false, &mut out, &mut err, async { 143 })
                    .await
                    .expect_err("interrupted");
            assert_eq!(failure.exit_code(), 143);
            assert!(
                failure.message.starts_with(expected),
                "{expected:?}: {}",
                failure.message
            );
            assert!(!failure.message.contains("unlinked"), "{}", failure.message);
            assert_eq!(server.bodies(route::DEV_UNLINK).len(), 1);
        }
    }

    #[tokio::test]
    async fn dev_relative_dir_needs_a_local_runtime() {
        let failure = runtime_path(Path::new("board"), true).expect_err("relative over --url");
        assert_eq!(failure.exit_code(), 2);
        assert_eq!(failure.code, "relative_path");
        assert!(runtime_path(Path::new("./board"), true).is_err());
        assert_eq!(
            runtime_path(Path::new("/srv/board"), true).expect("absolute"),
            "/srv/board"
        );
        assert_eq!(
            runtime_path(Path::new("C:\\work\\board"), true).expect("absolute on Windows"),
            "C:\\work\\board"
        );

        // Locally a relative folder is sent absolute, from the current one.
        let local = runtime_path(Path::new("./board"), false).expect("local");
        let local = Path::new(&local);
        assert!(local.is_absolute(), "{}", local.display());
        let cwd = std::env::current_dir().expect("current directory");
        assert_eq!(local, cwd.join("board"));

        // The fake runtime is reached with --url: the command refuses a
        // relative folder before sending anything.
        let server = FakeCliServer::start().expect("start the fake runtime");
        let client = fake_client(&server).await;
        assert!(runtime_path(Path::new("board"), client.conn.remote).is_err());
        assert!(server.bodies(route::DEV).is_empty());
    }
}
