//! opencode driver: `prompt`. What the user sends, the way OpenCode takes it:
//! one text, and files. The blocks become what OpenCode's own ACP server makes
//! of them, so a message reads the same whichever way it was sent.
//!
//! - An image and an embedded file go along as `data:` URLs.
//! - A link to a file is attached as that file, which OpenCode reads itself. One
//!   it couldn't read would fail the whole message: such a link, and one to
//!   anything else, is named in the text.
//! - An embedded text stands in the text, under its path.

use std::path::PathBuf;

use codeg_history::acp::types::PromptInputBlock;
use url::Url;

use super::types::FileAttachment;

/// A message's text and its files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Message {
    pub text: String,
    pub files: Vec<FileAttachment>,
}

/// What `input` says.
pub async fn message(input: &[PromptInputBlock]) -> Message {
    let mut texts: Vec<String> = Vec::new();
    let mut files = Vec::new();
    for block in input {
        match block {
            PromptInputBlock::Text { text } => texts.push(text.clone()),
            PromptInputBlock::Image {
                data,
                mime_type,
                uri,
            } => files.push(FileAttachment {
                uri: format!("data:{mime_type};base64,{data}"),
                name: uri.as_deref().and_then(file_name).or(Some("image".to_owned())),
                description: None,
            }),
            PromptInputBlock::Resource {
                uri,
                text: Some(text),
                ..
            } => texts.push(format!("[{}]\n{text}", label(uri))),
            PromptInputBlock::Resource {
                uri,
                mime_type,
                blob: Some(blob),
                ..
            } => {
                let mime = mime_type.as_deref().unwrap_or("application/octet-stream");
                files.push(FileAttachment {
                    uri: format!("data:{mime};base64,{blob}"),
                    name: file_name(uri).or(Some("file".to_owned())),
                    description: None,
                });
            }
            PromptInputBlock::Resource { uri, .. } => texts.push(uri.clone()),
            PromptInputBlock::ResourceLink { uri, name, .. } => match readable(uri).await {
                Some(url) => files.push(FileAttachment {
                    uri: url.into(),
                    name: Some(name.clone()).filter(|name| !name.is_empty()).or(file_name(uri)),
                    description: None,
                }),
                None if name.is_empty() => texts.push(uri.clone()),
                None => texts.push(format!("[{name}]({uri})")),
            },
        }
    }
    Message {
        text: texts.join("\n"),
        files,
    }
}

/// What was typed of `input`.
pub fn typed(input: &[PromptInputBlock]) -> String {
    let texts = input.iter().filter_map(|block| match block {
        PromptInputBlock::Text { text } => Some(text.as_str()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join("\n")
}

/// The path of a `file:` URL.
fn path_of(url: &Url) -> Option<PathBuf> {
    (url.scheme() == "file").then(|| url.to_file_path().ok())?
}

/// The URL of the file or folder `uri` names, when it can be read.
async fn readable(uri: &str) -> Option<Url> {
    let url = Url::parse(uri).ok()?;
    let path = path_of(&url)?;
    let is_folder = tokio::fs::metadata(&path).await.ok()?.is_dir();
    (is_folder || tokio::fs::File::open(&path).await.is_ok()).then_some(url)
}

/// What an embedded text stands under: its file's path and line, or `uri`.
fn label(uri: &str) -> String {
    let file = Url::parse(uri).ok().and_then(|url| {
        let path = path_of(&url)?;
        let line = url.fragment().and_then(|fragment| fragment.strip_prefix('L'));
        let digits = |line: &str| line.find(|c: char| !c.is_ascii_digit()).unwrap_or(line.len());
        let line = line.map(|line| &line[..digits(line)]).filter(|line| !line.is_empty());
        let path = path.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
        Some(match line {
            Some(line) => format!("{path}:{line}"),
            None => path,
        })
    });
    file.unwrap_or_else(|| uri.to_owned())
}

/// The name of the file `uri` leads to.
fn file_name(uri: &str) -> Option<String> {
    let path = match Url::parse(uri) {
        Ok(url) if url.scheme() == "file" => path_of(&url)?,
        Ok(url) => PathBuf::from(url.path_segments()?.next_back()?),
        Err(_) => PathBuf::from(uri),
    };
    Some(path.file_name()?.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(uri: &str, name: &str) -> PromptInputBlock {
        PromptInputBlock::ResourceLink {
            uri: uri.to_owned(),
            name: name.to_owned(),
            mime_type: None,
            description: None,
        }
    }

    fn embedded(uri: &str, text: Option<&str>, blob: Option<&str>) -> PromptInputBlock {
        PromptInputBlock::Resource {
            uri: uri.to_owned(),
            mime_type: None,
            text: text.map(str::to_owned),
            blob: blob.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn texts_and_files_are_told_apart() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a b.txt");
        std::fs::write(&file, "x").unwrap();
        let here = Url::from_file_path(&file).unwrap().to_string();
        let gone = Url::from_file_path(folder.path().join("gone.txt")).unwrap().to_string();

        let read = message(&[
            PromptInputBlock::Text {
                text: "Look at".to_owned(),
            },
            link(&here, "a b.txt"),
            link(&gone, "gone.txt"),
            link("https://example.com/x", "x"),
            PromptInputBlock::Image {
                data: "AAAA".to_owned(),
                mime_type: "image/png".to_owned(),
                uri: None,
            },
            embedded("notes:1", Some("one"), None),
            embedded("notes:2", None, Some("BBBB")),
        ])
        .await;

        assert_eq!(
            read.text,
            format!("Look at\n[gone.txt]({gone})\n[x](https://example.com/x)\n[notes:1]\none")
        );
        let files: Vec<(&str, Option<&str>)> =
            read.files.iter().map(|file| (file.uri.as_str(), file.name.as_deref())).collect();
        assert_eq!(
            files,
            [
                (here.as_str(), Some("a b.txt")),
                ("data:image/png;base64,AAAA", Some("image")),
                ("data:application/octet-stream;base64,BBBB", Some("file")),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_embedded_text_stands_under_its_path_and_line() {
        assert_eq!(label("file:///w/a%20b.rs#L12-L20"), "/w/a b.rs:12");
        assert_eq!(label("file:///w/a.rs"), "/w/a.rs");
        assert_eq!(label("notes:1"), "notes:1");
        assert_eq!(file_name("file:///w/a%20b.png").as_deref(), Some("a b.png"));
        assert_eq!(file_name("data:image/png;base64,AAAA"), None);
    }
}
