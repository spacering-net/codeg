//! The prompt blocks a user sends and the single rule that projects them back
//! into a rendered user turn — shared by the live broadcast (`codeg_lib`'s
//! `acp::types`, which re-exports these at their old path) and the history
//! parsers that read a prompt back off disk.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PromptInputBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        mime_type: String,
        #[serde(default)]
        uri: Option<String>,
    },
    Resource {
        uri: String,
        #[serde(default)]
        mime_type: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        blob: Option<String>,
    },
    ResourceLink {
        uri: String,
        name: String,
        #[serde(default)]
        mime_type: Option<String>,
        #[serde(default)]
        description: Option<String>,
    },
}

/// A block of the user's submitted prompt, broadcast via `AcpEvent::UserMessage`
/// and stored in the live snapshot. Intentionally narrower than
/// [`PromptInputBlock`]: only what a viewer needs to render the user turn.
/// Non-image `Resource` / `ResourceLink` prompt blocks are folded into `Text`
/// markdown links by [`project_user_prompt_block`]; an image-mime embedded
/// `Resource` (how an `image:false` / `embedded_context:true` agent carries a
/// pasted image — and still how a format the agent cannot decode travels) is
/// promoted to `Image` so the viewer renders a thumbnail, not a link.
// `Eq` because `FeedbackItem` carries these and derives it; every field is a
// `String`, so the bound costs nothing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UserMessageBlock {
    Text { text: String },
    Image { data: String, mime_type: String },
}

/// One prompt block as it appears in a rendered user turn.
///
/// THE single projection rule, shared by every surface that shows a user's
/// prompt back to somebody:
///
/// * the live broadcast, [`user_blocks_from_prompt`] → [`UserMessageBlock`];
/// * the ACP-native history parser, `parsers::acp_native`, reading codeg's own
///   transcript back off disk;
/// * the grok history parser, `parsers::grok`, reading grok's `updates.jsonl`.
///
/// They render the same conversation at different times, so the rule has to
/// live in exactly one place — a viewer watching live and a reader after a
/// refresh must see the same message. Only the carrier differs: the broadcast
/// cannot hold an image's `uri` ([`UserMessageBlock::Image`] has no such
/// field), the history parsers keep it because the frontend derives an image's
/// display filename from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserTurnBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        mime_type: String,
        uri: Option<String>,
    },
}

/// Apply that rule to one submitted block: text and images pass through; an
/// image-mime embedded resource is promoted to an `Image`; a text resource
/// becomes the attachment it is shown as (see [`embedded_context_text`]); every
/// other resource / resource-link collapses to a `[label](uri)` markdown line
/// so a viewer still sees what was attached without shipping blob bytes twice.
///
/// Both image carriages therefore render identically, which is what keeps the
/// user turn stable no matter which one the prompt ends up taking.
///
/// Borrows, and clones only the fields the projection KEEPS — an embedded
/// resource's (potentially megabyte-sized) body is never copied just to be
/// thrown away.
pub fn project_user_prompt_block(block: &PromptInputBlock) -> UserTurnBlock {
    match block {
        PromptInputBlock::Text { text } => UserTurnBlock::Text { text: text.clone() },
        PromptInputBlock::Image {
            data,
            mime_type,
            uri,
        } => UserTurnBlock::Image {
            data: data.clone(),
            mime_type: mime_type.clone(),
            uri: uri.clone(),
        },
        // An image-mime embedded resource carries a pasted image for agents
        // that reject native image blocks (an `image:false` +
        // `embedded_context:true` agent), and for a format the agent cannot
        // decode. Promote it to `Image` so viewers render the thumbnail;
        // non-image resources still collapse to a link.
        PromptInputBlock::Resource {
            uri,
            mime_type,
            blob,
            text,
        } => match (mime_type, blob, text) {
            (Some(mt), Some(b), _) if mt.starts_with("image/") => UserTurnBlock::Image {
                data: b.clone(),
                mime_type: mt.clone(),
                // A pasted image has no path; `""` would read as a filename of
                // nothing rather than as "unnamed".
                uri: (!uri.is_empty()).then(|| uri.clone()),
            },
            // An empty body is no body: the wire reader drops it, so a prompt
            // re-read from a transcript has to project the way it did live.
            (_, _, Some(body)) if !body.is_empty() && context_ref_is_readable(uri) => {
                UserTurnBlock::Text {
                    text: embedded_context_text(uri, body),
                }
            }
            _ => UserTurnBlock::Text {
                text: attachment_marker(uri, uri),
            },
        },
        PromptInputBlock::ResourceLink { uri, name, .. } => UserTurnBlock::Text {
            text: attachment_marker(name, uri),
        },
    }
}

/// The human name of an attachment, for places that need to NAME it rather
/// than render it — a conversation whose first message is one dropped-in file
/// is titled after that file.
///
/// The uri's last path segment, percent-decoded. Falls back to the whole uri
/// when there is no segment to take (a bare scheme), and to the empty string
/// only for an empty uri — a pasted image travels with no path at all and
/// simply has no name to give.
pub fn attachment_display_name(uri: &str) -> String {
    let trimmed = uri
        .split(['?', '#'])
        .next()
        .unwrap_or(uri)
        .trim_end_matches('/');
    let segment = trimmed.rsplit(['/', '\\']).next().unwrap_or("");
    let candidate = if segment.is_empty() { trimmed } else { segment };
    if candidate.is_empty() {
        return uri.to_string();
    }
    percent_decode(candidate)
}

/// Decode `%XX` escapes, leaving any malformed escape exactly as written — a
/// name is for reading, so a half-encoded one must not lose characters.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// Name a prompt after the files it carries, for a message that has no prose
/// to be named after. `None` when it carries nothing nameable.
///
/// This is a SEED only — a last resort for a row that would otherwise read
/// "Untitled" forever. It must never travel the authoritative
/// `refresh_auto_title` path, where it would overwrite a title the agent
/// itself published (see `acp::lifecycle`'s `NativeSessionTitle` arm).
pub fn attachment_names_from_prompt(blocks: &[PromptInputBlock]) -> Option<String> {
    let names: Vec<String> = blocks
        .iter()
        .filter_map(|b| match b {
            PromptInputBlock::ResourceLink { name, .. } => Some(name.clone()),
            PromptInputBlock::Resource { uri, .. } => Some(attachment_display_name(uri)),
            PromptInputBlock::Image { uri, .. } => {
                uri.as_deref().map(attachment_display_name)
            }
            PromptInputBlock::Text { .. } => None,
        })
        .filter(|name| !name.trim().is_empty())
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// Render an attachment as the inline Markdown link the transcript renders back
/// into a file badge / attachment chip.
///
/// Escaped exactly like the composer's own `referenceToMarkdown`, whose inverse
/// (`src/lib/reference-link.ts`) is what the frontend parses these with: the
/// label is backslash-escaped, and a destination carrying whitespace, brackets
/// or backslashes is wrapped in `<…>`. Without that a perfectly ordinary
/// attachment — `file:///a/b (1).ts`, or a Windows `file:///C:\dir\x` — closed
/// the link early and rendered as raw `[…](…)` source text.
pub fn attachment_marker(label: &str, uri: &str) -> String {
    format!(
        "[{}]({})",
        escape_markdown_text(label),
        escape_link_destination(uri)
    )
}

/// A text resource as the attachment it is shown as: the uri, then a
/// `<context>` block naming it on the lines below — the shape codex-acp writes
/// into its own record, and one the transcript already reads back into the
/// composer's badge with the uri listed under the message (`splitUserTextAndResources`
/// in `src/lib/adapters/ai-elements-adapter.ts`). A bare `[uri](uri)` link,
/// which is what this used to be, showed a viewer and a re-read custom-agent
/// transcript an address where the sender saw "Page screenshot".
///
/// What the block carries is only what names the badge. For a block the
/// built-in browser wrote, that is its facts — the lines before the first
/// fence, which is where the page's own markup and console output start, and
/// the only part of it that can span lines. Anything else is named after its
/// uri and carries nothing: a pasted file's body can run to megabytes, and this
/// projection is broadcast to every viewer and rebuilt on every history load.
fn embedded_context_text(uri: &str, body: &str) -> String {
    let facts = if body.starts_with(codeg_protocol::browser::types::HANDOFF_BLOCK_HEADER) {
        let end = body
            .match_indices('\n')
            .map(|(at, _)| at + 1)
            .find(|&start| body[start..].starts_with("```"))
            .unwrap_or(body.len());
        // The page wrote parts of these lines too — its title, an element's
        // id — and the transcript reads a block only up to the next
        // `<context ref="` or line-leading `</context>` it meets. Either one
        // copied through would stop the attachment being read back as one.
        neutralize_context_tags(body[..end].trim_end())
    } else {
        String::new()
    };
    format!("{uri}\n<context ref=\"{uri}\">\n{facts}\n</context>")
}

/// `<context` and `</context` with the angle bracket swapped for a lookalike
/// (`‹`), so text quoted inside a `<context>` block can neither open nor close
/// one. Only ever read to name the badge, where a page that writes these into
/// its title or an id loses nothing it could have meant.
fn neutralize_context_tags(text: &str) -> String {
    text.replace("</context", "‹/context")
        .replace("<context", "‹context")
}

/// Whether the transcript can read `uri` back out of `<context ref="…">`: it
/// takes the ref up to the first quote or line break, and a block naming
/// nothing is left in the prose rather than lifted.
fn context_ref_is_readable(uri: &str) -> bool {
    !uri.is_empty() && !uri.contains(['"', '\r', '\n'])
}

/// Backslash-escape every inline-significant ASCII punctuation char, so a label
/// cannot inject Markdown structure (a nested link, emphasis, a code span…).
/// Mirrors `collapseNewlines` + `escapeMarkdownText` in
/// `src/components/chat/composer/reference-text.ts`: a newline run collapses to
/// one space first, because a marker has to stay a single inline token. GFM
/// does not autolink inside link text, so escaping alone is enough here.
fn escape_markdown_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        // `\s*[\r\n]+\s*` → " ": only a run that CONTAINS a line break
        // collapses, so ordinary spaces in a file name survive.
        if ch.is_whitespace() {
            let mut run = String::from(ch);
            while chars.peek().is_some_and(|c| c.is_whitespace()) {
                run.push(chars.next().expect("peeked"));
            }
            if run.contains(['\r', '\n']) {
                out.push(' ');
            } else {
                out.push_str(&run);
            }
            continue;
        }
        if matches!(
            ch,
            '\\' | '`' | '*' | '_' | '~' | '[' | ']' | '(' | ')' | '<' | '>'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Mirrors `escapeLinkDestination` in the same file: newlines are stripped, and
/// a destination containing whitespace, parentheses, angle brackets or a
/// backslash is wrapped in `<…>` with `\`, `<` and `>` escaped inside. Clean
/// URLs stay bare, so the overwhelmingly common case is byte-identical to what
/// this emitted before.
fn escape_link_destination(uri: &str) -> String {
    let cleaned: String = uri.chars().filter(|c| *c != '\r' && *c != '\n').collect();
    if !cleaned
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>' | '\\'))
    {
        return cleaned;
    }
    let mut out = String::with_capacity(cleaned.len() + 2);
    out.push('<');
    for ch in cleaned.chars() {
        if matches!(ch, '\\' | '<' | '>') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('>');
    out
}

/// Read ONE recorded ACP content block back into the [`PromptInputBlock`] it
/// was sent as, so a history parser can hand it to
/// [`project_user_prompt_block`] instead of re-deriving the rule.
///
/// The inverse of `connection::map_prompt_blocks`, and deliberately lenient —
/// it reads bytes written by older builds of codeg and by other agents' stores:
///
/// * `mimeType` **and** legacy snake_case `mime_type`;
/// * an embedded resource's uri/mime/body nested under `resource` (where ACP
///   puts them) rather than at the top level.
///
/// Returns `None` for a block that has nothing to show — empty prose, an image
/// with no bytes, a resource with neither bytes nor a uri, a malformed record,
/// or a kind with no visual form (audio). A user turn is assembled from what
/// this returns, so a `None` is a block that is genuinely not renderable, not
/// one that is merely unrecognized.
pub fn prompt_block_from_wire(item: &serde_json::Value) -> Option<PromptInputBlock> {
    let string = |v: &serde_json::Value, key: &str| {
        v.get(key)
            .and_then(|x| x.as_str())
            .map(str::to_string)
            .filter(|s| !s.is_empty())
    };
    // NOT filtered for emptiness: `mime_type` is a plain `Option<String>` here
    // and the typed reader on the replay side keeps a `""` as `Some("")`, so
    // dropping it would make the two readers disagree on the same content.
    let mime = |v: &serde_json::Value| {
        v.get("mimeType")
            .or_else(|| v.get("mime_type"))
            .and_then(|m| m.as_str())
            .map(str::to_string)
    };
    match item.get("type").and_then(|t| t.as_str()) {
        Some("image") => Some(PromptInputBlock::Image {
            data: string(item, "data")?,
            // ACP requires `mimeType`; a record MISSING it is old enough that
            // png was the only thing codeg ever pasted. A record that carries
            // an empty one keeps it, which is what the typed reader sees.
            mime_type: mime(item).unwrap_or_else(|| "image/png".to_string()),
            uri: string(item, "uri"),
        }),
        Some("resource") => {
            let resource = item.get("resource")?;
            let uri = string(resource, "uri");
            let mime_type = mime(resource);
            let blob = string(resource, "blob");
            let is_image = mime_type.as_deref().is_some_and(|m| m.starts_with("image/"));
            // Nothing to show: no uri to name it by, and no bytes to draw it
            // from. (Kept identical to `acp_native::prompt_block_from_content`,
            // the typed reader for the same content off the replay channel.)
            if uri.is_none() && !(is_image && blob.is_some()) {
                return None;
            }
            Some(PromptInputBlock::Resource {
                uri: uri.unwrap_or_default(),
                mime_type,
                text: string(resource, "text"),
                blob,
            })
        }
        Some("resource_link") => {
            let uri = string(item, "uri")?;
            Some(PromptInputBlock::ResourceLink {
                name: string(item, "name").unwrap_or_else(|| uri.clone()),
                uri,
                mime_type: mime(item),
                description: string(item, "description"),
            })
        }
        // `text`, and any kind this build does not know: a future block that
        // still carries a top-level `text` shows as that text, which is the ACP
        // guidance for unknown content.
        _ => Some(PromptInputBlock::Text {
            text: string(item, "text")?,
        }),
    }
}

/// Project the wire `PromptInputBlock`s the sender submitted into the lean
/// [`UserMessageBlock`]s broadcast to viewers.
///
/// A thin adapter over [`project_user_prompt_block`] — it only drops the image
/// `uri`, which this carrier has nowhere to put (see [`UserTurnBlock`]).
pub fn user_blocks_from_prompt(blocks: &[PromptInputBlock]) -> Vec<UserMessageBlock> {
    blocks
        .iter()
        .map(|b| match project_user_prompt_block(b) {
            UserTurnBlock::Text { text } => UserMessageBlock::Text { text },
            UserTurnBlock::Image {
                data, mime_type, ..
            } => UserMessageBlock::Image { data, mime_type },
        })
        .collect()
}
