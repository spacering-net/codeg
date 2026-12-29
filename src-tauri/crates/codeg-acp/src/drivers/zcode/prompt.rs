//! zcode driver: `prompt`. What the user sends, the way ZCode takes it: one text,
//! and files that are [uploaded](super::transport::ZCodeApi::upload) before.
//!
//! - An image and an embedded file are uploaded.
//! - A link is named in the text: ZCode reads what it leads to with its own
//!   tools.
//! - An embedded text stands in the text, under its path.

use std::path::PathBuf;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use codeg_history::acp::types::PromptInputBlock;
use codeg_history::parsers::zcode::rows::PictureRow;
use url::Url;

/// A message's text and its files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Message {
    pub text: String,
    pub files: Vec<File>,
}

/// A file that goes along with a message.
#[derive(Clone, PartialEq, Eq)]
pub struct File {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for File {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("File")
            .field("name", &self.name)
            .field("mime", &self.mime)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// What `input` says. An error tells which file can't be read.
pub fn message(input: &[PromptInputBlock]) -> Result<Message, String> {
    let mut texts: Vec<String> = Vec::new();
    let mut files = Vec::new();
    for block in input {
        match block {
            PromptInputBlock::Text { text } => texts.push(text.clone()),
            PromptInputBlock::Image {
                data,
                mime_type,
                uri,
            } => {
                let name = uri.as_deref().and_then(file_name);
                files.push(file(name.unwrap_or_else(|| image_name(mime_type)), mime_type, data)?);
            }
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
                let name = file_name(uri).unwrap_or_else(|| "file".to_owned());
                files.push(file(name, mime, blob)?);
            }
            PromptInputBlock::Resource { uri, .. } => texts.push(uri.clone()),
            PromptInputBlock::ResourceLink { uri, name, .. } if name.is_empty() => {
                texts.push(uri.clone());
            }
            PromptInputBlock::ResourceLink { uri, name, .. } => {
                texts.push(format!("[{name}]({uri})"));
            }
        }
    }
    Ok(Message {
        text: texts.join("\n"),
        files,
    })
}

/// What was typed of `input`.
pub fn typed(input: &[PromptInputBlock]) -> String {
    let texts = input.iter().filter_map(|block| match block {
        PromptInputBlock::Text { text } => Some(text.as_str()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join("\n")
}

/// The pictures of `input`, as the conversation shows them.
pub fn pictures(input: &[PromptInputBlock]) -> Vec<PictureRow> {
    let picture = |block: &PromptInputBlock| {
        let (mime, data) = match block {
            PromptInputBlock::Image {
                mime_type, data, ..
            } => (mime_type, data),
            PromptInputBlock::Resource {
                mime_type: Some(mime),
                text: None,
                blob: Some(blob),
                ..
            } => (mime, blob),
            _ => return None,
        };
        mime.starts_with("image/").then(|| PictureRow {
            mime_type: mime.clone(),
            data: data.trim().to_owned(),
        })
    };
    input.iter().filter_map(picture).collect()
}

fn file(name: String, mime: &str, base64: &str) -> Result<File, String> {
    let bytes = STANDARD
        .decode(base64.trim())
        .map_err(|error| format!("The attached file {name} can't be read: {error}"))?;
    Ok(File {
        name,
        mime: mime.to_owned(),
        bytes,
    })
}

/// The name of an image that has none.
fn image_name(mime: &str) -> String {
    let kind = mime.strip_prefix("image/").unwrap_or_default();
    match kind.split(['+', ';']).next() {
        None | Some("") => "image".to_owned(),
        Some(kind) => format!("image.{kind}"),
    }
}

/// The path of a `file:` URL.
fn path_of(url: &Url) -> Option<PathBuf> {
    (url.scheme() == "file").then(|| url.to_file_path().ok())?
}

/// What an embedded text stands under: its file's path, or `uri`.
fn label(uri: &str) -> String {
    let path = Url::parse(uri).ok().and_then(|url| path_of(&url));
    path.map_or_else(|| uri.to_owned(), |path| path.to_string_lossy().into_owned())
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

    fn text(text: &str) -> PromptInputBlock {
        PromptInputBlock::Text {
            text: text.to_owned(),
        }
    }

    fn link(uri: &str, name: &str) -> PromptInputBlock {
        PromptInputBlock::ResourceLink {
            uri: uri.to_owned(),
            name: name.to_owned(),
            mime_type: None,
            description: None,
        }
    }

    fn image(data: &str) -> PromptInputBlock {
        PromptInputBlock::Image {
            data: data.to_owned(),
            mime_type: "image/png".to_owned(),
            uri: None,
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

    #[test]
    fn texts_and_files_are_told_apart() {
        let input = [
            text("Look at"),
            link("https://example.com/x", "x"),
            image("AAAA"),
            embedded("notes:1", Some("one"), None),
            embedded("notes:2", None, Some("AQI=")),
        ];
        let read = message(&input).unwrap();
        assert_eq!(read.text, "Look at\n[x](https://example.com/x)\n[notes:1]\none");
        let files: Vec<(&str, &str, &[u8])> = read
            .files
            .iter()
            .map(|file| (file.name.as_str(), file.mime.as_str(), file.bytes.as_slice()))
            .collect();
        let expected: [(&str, &str, &[u8]); 2] = [
            ("image.png", "image/png", &[0, 0, 0]),
            ("file", "application/octet-stream", &[1, 2]),
        ];
        assert_eq!(files, expected);
        assert_eq!(typed(&input), "Look at");
        let picture = PictureRow {
            mime_type: "image/png".to_owned(),
            data: "AAAA".to_owned(),
        };
        assert_eq!(pictures(&input), [picture]);
    }

    #[test]
    fn a_file_that_can_not_be_read_is_not_left_out_in_silence() {
        let why = message(&[text("Look at"), image("?")]).unwrap_err();
        assert!(why.contains("image.png"), "{why}");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_goes_by_its_path_and_name() {
        assert_eq!(label("file:///w/a%20b.rs"), "/w/a b.rs");
        assert_eq!(label("notes:1"), "notes:1");
        assert_eq!(file_name("file:///w/a%20b.png").as_deref(), Some("a b.png"));
        assert_eq!(file_name("data:image/png;base64,AAAA"), None);
        assert_eq!(image_name("image/svg+xml"), "image.svg");
        assert_eq!(image_name("text/plain"), "image");
    }
}
