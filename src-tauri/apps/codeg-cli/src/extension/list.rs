//! `codeg-cli extension list` (extensions plan §9.2): `route::LIST`, as a
//! table (`ID  VERSION  STATUS  SOURCE`, development links as `dev:<id>`,
//! an available update noted) or JSON. Stream C2.

use std::io::Write;

use codeg_extension::cli_wire::{ListExtensionsResponse, ListedExtension};

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::client::{text_line, HostClient};
use super::install::escape_controls;
use super::ListArgs;

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &ListArgs, env: &Env) -> Result<i32, Failure> {
    let client = HostClient::connect(global, env).await?;
    let list = client.list().await?;
    write_list(&list, args.json, &mut std::io::stdout());
    Ok(0)
}

/// The table, or the `extensions` array as JSON (pretty, like the other
/// list commands).
fn write_list(list: &ListExtensionsResponse, json: bool, out: &mut dyn Write) {
    if json {
        let text = serde_json::to_string_pretty(&list.extensions).unwrap_or_default();
        text_line(out, &text);
        return;
    }
    if list.extensions.is_empty() {
        text_line(out, "no extensions installed or linked");
        return;
    }
    let _ = out.write_all(table(&list.extensions).as_bytes());
    let _ = out.flush();
}

/// `ID  VERSION  STATUS  SOURCE`, an available update noted after the
/// source; then, for each row whose status has a reason (an error, the
/// Node.js found), `<id>: <reason>` on a line of its own.
fn table(extensions: &[ListedExtension]) -> String {
    let rows: Vec<[String; 4]> = extensions
        .iter()
        .map(|extension| {
            [
                extension.instance.to_string(),
                extension.version.clone(),
                extension.status.clone(),
                source_cell(extension),
            ]
        })
        .collect();
    let header = ["ID", "VERSION", "STATUS", "SOURCE"];
    let width = |column: usize| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .chain(std::iter::once(header[column].len()))
            .max()
            .unwrap_or(0)
    };
    let (id, version, status) = (width(0), width(1), width(2));
    let mut text = format!(
        "{:id$}  {:version$}  {:status$}  {}\n",
        header[0], header[1], header[2], header[3]
    );
    for (row, extension) in rows.iter().zip(extensions) {
        text.push_str(&format!(
            "{:id$}  {:version$}  {:status$}  {}",
            row[0], row[1], row[2], row[3]
        ));
        if let Some(newer) = &extension.update_available {
            text.push_str(&format!("  (update available: {newer})"));
        }
        text.push('\n');
    }
    for extension in extensions {
        if let Some(reason) = &extension.status_message {
            // One line per row, whatever the reason holds; the reason can
            // come from the extension, so no control character reaches the
            // terminal as one.
            let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
            text.push_str(&format!(
                "{}: {}\n",
                extension.instance,
                escape_controls(&reason)
            ));
        }
    }
    text
}

fn source_cell(extension: &ListedExtension) -> String {
    let source = &extension.source;
    if source.official {
        format!("{} (official)", source.spec)
    } else {
        source.spec.clone()
    }
}

#[cfg(test)]
mod tests {
    use codeg_extension::cli_wire::{route, SourceView};
    use codeg_extension::runtime::RuntimeState;
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply};
    use codeg_extension::text::LocalizedText;

    use super::super::client::fake_client;
    use super::*;

    fn listed(instance: &str, version: &str, status: &str, spec: &str) -> ListedExtension {
        ListedExtension {
            instance: instance.parse().expect("valid instance"),
            version: version.to_string(),
            title: LocalizedText::en("Board"),
            source: SourceView {
                kind: "npm".to_string(),
                spec: spec.to_string(),
                resolved: None,
                index: None,
                official: false,
            },
            enabled: true,
            status: status.to_string(),
            status_message: None,
            runtime: RuntimeState::NotRunning,
            update_available: None,
        }
    }

    #[tokio::test]
    async fn list_prints_a_table_or_json() {
        let mut installed = listed("acme.board", "1.2.0", "active", "npm:@acme/board");
        installed.update_available = Some("1.3.0".to_string());
        let linked = listed("dev:acme.board", "1.3.0-dev", "active", "/work/board");
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply_always(
            route::LIST,
            FakeReply::ok(ListExtensionsResponse {
                extensions: vec![installed, linked],
            }),
        );
        let client = fake_client(&server).await;
        let list = client.list().await.expect("list");

        let mut out: Vec<u8> = Vec::new();
        write_list(&list, false, &mut out);
        let text = String::from_utf8_lossy(&out);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert!(lines[0].starts_with("ID"), "{text}");
        assert!(
            lines[0].contains("VERSION") && lines[0].ends_with("SOURCE"),
            "{text}"
        );
        assert!(lines[1].starts_with("acme.board "), "{text}");
        assert!(
            lines[1].ends_with("npm:@acme/board  (update available: 1.3.0)"),
            "{text}"
        );
        assert!(lines[2].starts_with("dev:acme.board "), "{text}");
        assert!(lines[2].ends_with("/work/board"), "{text}");
        // The columns line up.
        let column = lines[0].find("STATUS").expect("status column");
        assert_eq!(lines[1].find("active"), Some(column), "{text}");

        let mut out: Vec<u8> = Vec::new();
        write_list(&list, true, &mut out);
        let json: serde_json::Value = serde_json::from_slice(&out).expect("JSON");
        let array = json.as_array().expect("the extensions array");
        assert_eq!(array.len(), 2);
        assert_eq!(array[0]["instance"], "acme.board");
        assert_eq!(array[1]["instance"], "dev:acme.board");
        assert_eq!(array[0]["updateAvailable"], "1.3.0");

        let mut out: Vec<u8> = Vec::new();
        write_list(
            &ListExtensionsResponse {
                extensions: Vec::new(),
            },
            false,
            &mut out,
        );
        assert!(String::from_utf8_lossy(&out).starts_with("no extensions"));
    }

    // E2Efix7 (E2E-R-vm N-2): an extension in error says why, in the table
    // and in the JSON.
    #[test]
    fn list_shows_why_an_extension_is_in_error() {
        let mut broken = listed("acme.secret", "0.1.0", "errored", "/work/secret");
        broken.status_message = Some(
            "not running: settings storage failed:\n  the secret store is unavailable".to_string(),
        );
        let fine = listed("acme.board", "1.2.0", "active", "npm:@acme/board");
        let list = ListExtensionsResponse {
            extensions: vec![broken, fine],
        };

        let mut out: Vec<u8> = Vec::new();
        write_list(&list, false, &mut out);
        let text = String::from_utf8_lossy(&out);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[1].starts_with("acme.secret "), "{text}");
        assert!(lines[2].starts_with("acme.board "), "{text}");
        assert_eq!(
            lines[3],
            "acme.secret: not running: settings storage failed: the secret store is unavailable"
        );

        let mut out: Vec<u8> = Vec::new();
        write_list(&list, true, &mut out);
        let json: serde_json::Value = serde_json::from_slice(&out).expect("JSON");
        assert_eq!(
            json[0]["statusMessage"],
            "not running: settings storage failed:\n  the secret store is unavailable"
        );
        assert!(json[1].get("statusMessage").is_none(), "{json}");
    }

    #[test]
    fn list_escapes_control_characters_in_a_reason() {
        let mut broken = listed("acme.secret", "0.1.0", "errored", "/work/secret");
        broken.status_message = Some("boom \u{1b}[2J\u{202e}gone".to_string());
        let mut out: Vec<u8> = Vec::new();
        write_list(
            &ListExtensionsResponse {
                extensions: vec![broken],
            },
            false,
            &mut out,
        );
        let text = String::from_utf8_lossy(&out);
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(!text.contains('\u{202e}'), "{text:?}");
        assert!(
            text.lines()
                .last()
                .is_some_and(|line| line.starts_with("acme.secret: boom \\u{1b}[2J")),
            "{text:?}"
        );
    }
}
