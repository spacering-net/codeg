//! `codeg-cli extension list` (extensions plan §9.2): `route::LIST`, as a
//! table (`ID  VERSION  STATUS  SOURCE`, development links as `dev:<id>`,
//! an available update noted) or JSON. Stream C2.

use std::io::Write;

use codeg_extension::cli_wire::{ListExtensionsResponse, ListedExtension};

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::client::{text_line, HostClient};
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
/// source.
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
}
