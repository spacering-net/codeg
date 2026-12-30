//! The pure formatting half of the ACP connection: how a tool call's content,
//! a prompt's blocks and an agent's tool metadata are rendered into the text,
//! inputs and `_meta` codeg shows. The live connection (`codeg_lib`'s
//! `acp::connection`, which re-exports these at their old path) and the
//! history parsers render through the same functions, so a reopened session
//! reads exactly as it did live.

use std::collections::HashMap;

use agent_client_protocol::schema::v1::{
    BlobResourceContents, ContentBlock, EmbeddedResource, EmbeddedResourceResource, ImageContent,
    ResourceLink, TextContent, TextResourceContents, ToolCallContent,
};

use crate::acp::types::PromptInputBlock;
use crate::models::message::ImageData as ToolCallImageInfo;

/// `pub(crate)` for one reader beyond this module: the ACP-native history
/// parser's parity test, which needs the EXACT wire bytes `record_prompt`
/// writes in order to assert its projection equals the live one
/// ([`crate::acp::types::user_blocks_from_prompt`]). Rebuilding those bytes by
/// hand in the test would let the two drift without failing anything.
pub fn map_prompt_blocks(blocks: Vec<PromptInputBlock>) -> Vec<ContentBlock> {
    blocks
        .into_iter()
        .map(|block| match block {
            PromptInputBlock::Text { text } => ContentBlock::Text(TextContent::new(text)),
            PromptInputBlock::Image {
                data,
                mime_type,
                uri,
            } => ContentBlock::Image(ImageContent::new(data, mime_type).uri(uri)),
            PromptInputBlock::Resource {
                uri,
                mime_type,
                text,
                blob,
            } => {
                let resource = match (text, blob) {
                    (Some(text_value), _) => {
                        let content =
                            TextResourceContents::new(text_value, uri.clone()).mime_type(mime_type);
                        EmbeddedResourceResource::TextResourceContents(content)
                    }
                    (None, Some(blob_value)) => {
                        let content =
                            BlobResourceContents::new(blob_value, uri.clone()).mime_type(mime_type);
                        EmbeddedResourceResource::BlobResourceContents(content)
                    }
                    (None, None) => {
                        let content =
                            TextResourceContents::new("", uri.clone()).mime_type(mime_type);
                        EmbeddedResourceResource::TextResourceContents(content)
                    }
                };
                ContentBlock::Resource(EmbeddedResource::new(resource))
            }
            PromptInputBlock::ResourceLink {
                uri,
                name,
                mime_type,
                description,
            } => {
                let mut link = ResourceLink::new(name, uri);
                link.mime_type = mime_type;
                link.description = description;
                ContentBlock::ResourceLink(link)
            }
        })
        .collect()
}

/// Serialize tool-call `content` blocks into a single human-readable string.
///
/// `include_diffs = false` skips `Diff` blocks. Used when the edit has been
/// hoisted into a synthesized canonical `raw_input` (see
/// `synthesize_edit_input_from_diffs`): without this the same edit ships twice
/// (doubling the event) and the hunkless full-file `--- /+++` blob stays in the
/// tool `output`, where `extractEditLineChangeStats` mis-counts it as full-file
/// +/- totals in the card header even though the body shows the compact diff.
pub fn serialize_tool_call_content(
    content: &[ToolCallContent],
    include_diffs: bool,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for item in content {
        match item {
            ToolCallContent::Content(c) => {
                if let ContentBlock::Text(text) = &c.content {
                    parts.push(text.text.clone());
                }
            }
            // A codex AIR patch block's text fields are placeholders, never
            // file text (see `diff_block_payload`); its change reaches the
            // card through the synthesized input or not at all.
            ToolCallContent::Diff(diff)
                if include_diffs
                    && crate::acp::air_contract::air_meta_value(diff.meta.as_ref(), "diffPatch")
                        .is_none() =>
            {
                let path = diff.path.display();
                let mut diff_text = format!("--- {path}\n+++ {path}\n");
                if let Some(old) = &diff.old_text {
                    for line in old.lines() {
                        diff_text.push_str(&format!("-{line}\n"));
                    }
                }
                for line in diff.new_text.lines() {
                    diff_text.push_str(&format!("+{line}\n"));
                }
                parts.push(diff_text);
            }
            ToolCallContent::Terminal(t) => {
                parts.push(format!("[Terminal: {}]", t.terminal_id));
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// Synthesize a canonical edit `raw_input` from `ToolCallContent::Diff` block(s).
///
/// codex-acp reports file edits as ACP `Diff` content blocks and leaves
/// `raw_input` empty — the edit lives only in `content`, and the ACP `title` is
/// the diff header `--- <path>`. With no `raw_input` the frontend classifier
/// (`inferLiveToolName`) falls back to `normalizeToolName(title)`, which returns
/// unrecognized strings verbatim, so the tool call renders as a generic tool
/// literally *named* `--- <path>` (wrench icon, raw header as the title) instead
/// of an edit card. The historical path is unaffected because the JSONL parser
/// stores codex's native `*** Begin Patch` text.
///
/// Reconstructing from the already-serialized `--- /+++` string would be lossy
/// (content lines beginning with `-`/`+`/`---`/`+++`, the old/new boundary,
/// CRLF). Here the structured `Diff` is still intact, so map it losslessly:
/// - one path, one block  -> `{"file_path","old_string","new_string"}`
/// - several paths        -> `{"changes":{"<path>":{"old_text","new_text"},…}}`
/// - a Git patch (codex's AIR `diffPatch`, see [`diff_block_payload`]) ->
///   `{"changes":{"<path>":{"diff":"<patch>"}}}`, plus `file_path` when it is
///   the only path so the card keeps its "Edit <file>" title.
///
/// All shapes classify as `"edit"` (`inferFromInput`) and render through the
/// existing `EditToolInput` / `EditChangesToolInput` pipeline — a ready-made
/// `diff` verbatim, old/new text through `generateUnifiedDiff` (a real hunk
/// diff, minimal even for full-file old/new). Returns `None` when `content`
/// carries no usable `Diff`, so callers only fall back to it when the agent
/// supplied no `raw_input` of its own.
///
/// **Several blocks for ONE path** are one edit, and are combined rather than
/// keyed over each other. Through codex-acp 1.13.x each file came as a single
/// block holding the whole old and new file; 2.0.0 sends one block per hunk
/// (`FileChangeReporter`: "`oldText` and `newText` hold the changed lines and
/// the context lines of the hunk, not the whole file") whenever it sends no
/// patch, and claude has always sent one per `structuredPatch` hunk after a
/// multi-site Edit. Keyed by path, every hunk but the last used to vanish. The
/// hunks' texts are joined with a [`HUNK_SEPARATOR`] line common to both sides,
/// so the frontend's line diff shows each hunk with the elision marked between
/// them. A hunk carries no line numbers, so none are invented.
pub fn synthesize_edit_input_from_diffs(content: &[ToolCallContent]) -> Option<String> {
    // Keep `old_text` as `Option`: ACP reports `None` for a newly created file
    // (`Diff.old_text` semantics). That distinction is the whole point of this
    // function's fix — collapsing `None` to `""` and emitting an edit shape
    // makes the frontend build a `--- a/<path>` diff, which `isAddedFileDiff`
    // does NOT match, so a freshly created file mis-renders as a modification
    // (the historical apply_patch `*** Add File:` path classifies it correctly).
    let mut order: Vec<String> = Vec::new();
    let mut per_path: HashMap<String, Vec<DiffBlockPayload>> = HashMap::new();
    for item in content {
        let ToolCallContent::Diff(diff) = item else {
            continue;
        };
        // A patch block that does not validate has no usable text either (its
        // `oldText`/`newText` are placeholders), so it is shown as nothing
        // rather than as an empty file.
        let Some(payload) = diff_block_payload(diff) else {
            continue;
        };
        let path = diff.path.display().to_string();
        if !per_path.contains_key(&path) {
            order.push(path.clone());
        }
        per_path.entry(path).or_default().push(payload);
    }

    match order.as_slice() {
        [] => None,
        [path] => {
            let blocks = per_path.remove(path)?;
            if let Some(patch) = joined_patches(&blocks) {
                return Some(
                    serde_json::json!({
                        "file_path": path,
                        "changes": { path: { "diff": patch } },
                    })
                    .to_string(),
                );
            }
            match combined_text_blocks(&blocks)? {
                // New file (old_text absent) → write shape. `inferFromInput`
                // classifies `{file_path, content}` as `write`, whose diff
                // builder emits the `--- /dev/null` header `isAddedFileDiff`
                // keys on → renders as a new file, matching the
                // reloaded-from-DB path.
                (None, new) => Some(
                    serde_json::json!({
                        "file_path": path,
                        "content": new,
                    })
                    .to_string(),
                ),
                // Edit → canonical `{old_string,new_string}` for the frontend's
                // `generateUnifiedDiff` (a real hunk diff, minimal even for
                // full-file old/new).
                (Some(old), new) => Some(
                    serde_json::json!({
                        "file_path": path,
                        "old_string": old,
                        "new_string": new,
                    })
                    .to_string(),
                ),
            }
        }
        many => {
            let mut changes = serde_json::Map::new();
            for path in many {
                let Some(blocks) = per_path.remove(path) else {
                    continue;
                };
                // Per entry, mirror the single-path split: a patch verbatim, a
                // new file as a ready-made creation diff
                // (`buildChunkFromEditChange` returns it verbatim →
                // `--- /dev/null` → new file), an edit as old/new text for the
                // frontend to diff.
                let entry = if let Some(patch) = joined_patches(&blocks) {
                    serde_json::json!({ "diff": patch })
                } else {
                    match combined_text_blocks(&blocks) {
                        Some((None, new)) => {
                            serde_json::json!({ "diff": build_new_file_diff(path, &new) })
                        }
                        Some((Some(old), new)) => {
                            serde_json::json!({ "old_text": old, "new_text": new })
                        }
                        None => continue,
                    }
                };
                changes.insert(path.clone(), entry);
            }
            (!changes.is_empty())
                .then(|| serde_json::json!({ "changes": changes }).to_string())
        }
    }
}

/// The line placed between two hunks of the same file when their texts are
/// combined (see [`synthesize_edit_input_from_diffs`]). It is on both sides, so
/// the line diff treats it as context — an elision mark, not a change.
pub const HUNK_SEPARATOR: &str = "⋯";

/// What one ACP `Diff` block says, once codex's AIR `diffPatch` is accounted
/// for.
pub enum DiffBlockPayload {
    /// The standard `oldText` / `newText` pair.
    Text { old: Option<String>, new: String },
    /// A validated Git patch for the block's file, headers rewritten to the
    /// absolute path (see [`normalize_git_patch`]).
    Patch(String),
}

/// Read one `Diff` block. `None` for a block that declares a patch codeg cannot
/// use: codex-acp 2.0.0's contract is that such a block's `oldText: null` /
/// `newText: ""` are "compatibility placeholders … not file snapshots", and a
/// receiver that rejects the patch "must show the change as unavailable" — not
/// render the placeholders as an emptied file.
///
/// codeg declares `diffPatch` to codex only (`build_client_capabilities`), and
/// validates it the way the contract asks: `{version: 1, format: "git_patch",
/// text}` with at least one `@@` hunk.
pub fn diff_block_payload(diff: &agent_client_protocol::schema::v1::Diff) -> Option<DiffBlockPayload> {
    let Some(patch) =
        crate::acp::air_contract::air_meta_value(diff.meta.as_ref(), "diffPatch")
    else {
        return Some(DiffBlockPayload::Text {
            old: diff.old_text.clone(),
            new: diff.new_text.clone(),
        });
    };
    let valid = patch.get("version").and_then(serde_json::Value::as_i64) == Some(1)
        && patch.get("format").and_then(serde_json::Value::as_str) == Some("git_patch");
    let text = patch
        .get("text")
        .and_then(serde_json::Value::as_str)
        .filter(|_| valid)?;
    normalize_git_patch(text, &diff.path.display().to_string()).map(DiffBlockPayload::Patch)
}

/// Every patch among `blocks`, joined, or `None` when there is none.
pub fn joined_patches(blocks: &[DiffBlockPayload]) -> Option<String> {
    let patches: Vec<&str> = blocks
        .iter()
        .filter_map(|block| match block {
            DiffBlockPayload::Patch(patch) => Some(patch.as_str()),
            DiffBlockPayload::Text { .. } => None,
        })
        .collect();
    (!patches.is_empty()).then(|| patches.join("\n"))
}

/// The text blocks of one path combined into a single `(old, new)` pair —
/// `None` when there are none. One block passes through unchanged (a `None`
/// old text keeps meaning "new file"); several are hunks of one edit, joined
/// with [`HUNK_SEPARATOR`] (a missing old text reads as empty there).
pub fn combined_text_blocks(blocks: &[DiffBlockPayload]) -> Option<(Option<String>, String)> {
    let texts: Vec<(&Option<String>, &String)> = blocks
        .iter()
        .filter_map(|block| match block {
            DiffBlockPayload::Text { old, new } => Some((old, new)),
            DiffBlockPayload::Patch(_) => None,
        })
        .collect();
    match texts.as_slice() {
        [] => None,
        [(old, new)] => Some(((*old).clone(), (*new).clone())),
        many => {
            let join = |parts: Vec<&str>| {
                let mut out = String::new();
                for (i, part) in parts.iter().enumerate() {
                    if i > 0 {
                        if !out.ends_with('\n') {
                            out.push('\n');
                        }
                        out.push_str(HUNK_SEPARATOR);
                        out.push('\n');
                    }
                    out.push_str(part);
                }
                out
            };
            let old = join(
                many.iter()
                    .map(|(old, _)| old.as_deref().unwrap_or(""))
                    .collect(),
            );
            let new = join(many.iter().map(|(_, new)| new.as_str()).collect());
            Some((Some(old), new))
        }
    }
}

/// Rewrite a codex Git patch's file headers onto the absolute path, or `None`
/// when the text has no hunk (the contract: "at least one `@@` hunk").
///
/// codex names both sides as the absolute path WITHOUT its leading slash under
/// `a/` / `b/` (`a/workspace/src/app.ts`, Windows `a/C:/work/App.ts`), which the
/// diff preview's `normalizePath` would turn into a relative path — and the
/// preview's file link would then point nowhere. codeg's own diffs name the
/// absolute path (`generateUnifiedDiff`: `--- a/${path}`), so the headers are
/// rewritten to that: `+++` from the block's own `path` (the new side, a
/// rename's target), `---` from the `rename from` line on a rename and from the
/// block path otherwise; `/dev/null` sides stay. The `diff --git` line is
/// dropped — its paths are ambiguous with spaces, and the `---`/`+++` lines
/// that follow carry everything the preview reads from it. Only lines before
/// the first `@@` are headers; after it, a line starting `--- ` is content.
pub fn normalize_git_patch(patch: &str, block_path: &str) -> Option<String> {
    // Split on `\n` only: the contract keeps the provider's bytes, a `\r`
    // included ("The patch keeps the provider bytes, including a carriage
    // return"), and `str::lines` would strip it off every CRLF hunk line.
    let lines: Vec<&str> = patch.split('\n').collect();
    let first_hunk = lines.iter().position(|line| line.starts_with("@@"))?;
    let (headers, body) = lines.split_at(first_hunk);
    let header = |line: &&str| line.trim_end_matches('\r').to_string();
    let headers: Vec<String> = headers.iter().map(header).collect();
    let renamed_from = headers
        .iter()
        .find_map(|line| line.strip_prefix("rename from "))
        .map(patch_header_path);
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for line in &headers {
        if line.starts_with("diff --git ") || line.starts_with("index ") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("--- ") {
            if rest.trim_end() == "/dev/null" {
                out.push("--- /dev/null".to_string());
            } else {
                let old = renamed_from.clone().unwrap_or_else(|| block_path.to_string());
                out.push(format!("--- a/{old}"));
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            if rest.trim_end() == "/dev/null" {
                out.push("+++ /dev/null".to_string());
            } else {
                out.push(format!("+++ b/{block_path}"));
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("rename from ") {
            out.push(format!("rename from {}", patch_header_path(rest)));
            continue;
        }
        if let Some(rest) = line.strip_prefix("rename to ") {
            out.push(format!("rename to {}", patch_header_path(rest)));
            continue;
        }
        out.push(line.clone());
    }
    // The body verbatim — including the empty segment after a final `\n`, so
    // the join below restores it.
    out.extend(body.iter().map(|line| (*line).to_string()));
    Some(out.join("\n"))
}

/// A path as a codex patch header writes it (`a/`/`b/`-prefixed or bare,
/// possibly C-quoted, possibly tab-terminated), back as the absolute path it
/// was made from: the leading slash restored, a Windows drive path as is.
pub fn patch_header_path(raw: &str) -> String {
    let raw = raw.trim_end_matches(['\t', '\r']);
    let unquoted = match raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(inner) => c_unquote(inner),
        None => raw.to_string(),
    };
    let bare = unquoted
        .strip_prefix("a/")
        .or_else(|| unquoted.strip_prefix("b/"))
        .unwrap_or(&unquoted);
    let is_drive = bare.len() >= 3
        && bare.as_bytes()[0].is_ascii_alphabetic()
        && bare.as_bytes()[1] == b':'
        && bare.as_bytes()[2] == b'/';
    if is_drive || bare.starts_with('/') {
        bare.to_string()
    } else {
        format!("/{bare}")
    }
}

/// Undo Git's C-style path quoting (what codex applies to a path holding a
/// double quote, a backslash or a control character): `\"`, `\\`, the named
/// control escapes, and `\NNN` octal bytes. An escape it does not know is kept
/// as written rather than guessed at.
pub fn c_unquote(inner: &str) -> String {
    let bytes = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 >= bytes.len() {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        let next = bytes[i + 1];
        let named = match next {
            b'"' => Some(b'"'),
            b'\\' => Some(b'\\'),
            b'a' => Some(0x07),
            b'b' => Some(0x08),
            b'f' => Some(0x0c),
            b'n' => Some(b'\n'),
            b'r' => Some(b'\r'),
            b't' => Some(b'\t'),
            b'v' => Some(0x0b),
            _ => None,
        };
        if let Some(byte) = named {
            out.push(byte);
            i += 2;
            continue;
        }
        let octal = bytes.get(i + 1..i + 4).filter(|digits| {
            digits.iter().all(|d| (b'0'..=b'7').contains(d))
        });
        if let Some(digits) = octal {
            let value = digits
                .iter()
                .fold(0u32, |acc, d| acc * 8 + u32::from(d - b'0'));
            if let Ok(byte) = u8::try_from(value) {
                out.push(byte);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Build a minimal unified diff for a newly created file: the `--- /dev/null`
/// header the frontend's `isAddedFileDiff` keys on, then every line of
/// `new_text` as an addition. Byte-for-byte identical to the frontend `write`
/// op's diff builder (`session-files.ts`), so a multi-file batch's new-file
/// entries render exactly like a single-file creation.
pub fn build_new_file_diff(path: &str, new_text: &str) -> String {
    // `split('\n')` (not `lines()`) mirrors the frontend `content.split("\n")`:
    // it keeps the trailing empty segment from a final newline, so the `+N`
    // count and the trailing `+` addition line match exactly.
    let lines: Vec<&str> = new_text.split('\n').collect();
    let mut out = format!(
        "--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@",
        lines.len()
    );
    for line in lines {
        out.push('\n');
        out.push('+');
        out.push_str(line);
    }
    out
}

/// Extract `ContentBlock::Image` payloads from a `ToolCallContent` slice.
/// Returns `None` when no images are present so the upstream `images` field
/// on `AcpEvent::ToolCall(Update)` stays absent for non-image tool calls
/// (preserves replace-on-update semantics: an absent field means "keep
/// prior", a `Some(vec)` replaces).
pub fn extract_tool_call_images(content: &[ToolCallContent]) -> Option<Vec<ToolCallImageInfo>> {
    let mut imgs: Vec<ToolCallImageInfo> = Vec::new();
    for item in content {
        if let ToolCallContent::Content(c) = item {
            if let ContentBlock::Image(img) = &c.content {
                imgs.push(ToolCallImageInfo {
                    data: img.data.clone(),
                    mime_type: img.mime_type.clone(),
                    uri: img.uri.clone(),
                });
            }
        }
    }
    if imgs.is_empty() {
        None
    } else {
        Some(imgs)
    }
}

pub fn json_value_to_text(val: &Option<serde_json::Value>) -> Option<String> {
    match val {
        Some(serde_json::Value::String(text)) => Some(text.clone()),
        Some(v) if !v.is_null() => Some(v.to_string()),
        _ => None,
    }
}

/// `_meta` key carrying the calls a code-mode script made: an array of
/// `{tool, status, input?}`, where `tool` is the catalog path the script called
/// (`"probe.echo"`, `"codeg-mcp.ask_user_question"`), `status` is `"running"` /
/// `"completed"` / `"error"` / `"interrupted"` (OpenCode 2.5.0+: still pending
/// when the script ended), and `input` is the arguments as the agent shows
/// them. Agent-neutral by design — the card reads this key, whoever wrote it.
/// Frontend twin: `CODE_MODE_CALLS_META_KEY` in `src/lib/activity/code-mode.ts`.
///
/// OpenCode 2 runs every MCP tool through its `execute` tool and reports the
/// calls only in the completion's `rawOutput.metadata.toolCalls`, exactly this
/// shape (`core/src/codemode/tool.ts` `ExecuteCall`, 2.2.0); its running
/// frames carry nothing (`cli/src/acp/translate.ts` drops a progress event's
/// metadata).
pub const CODE_MODE_CALLS_META_KEY: &str = "codeg.codeModeCalls";

/// How many code-mode calls [`CODE_MODE_CALLS_META_KEY`] keeps: the list rides
/// every snapshot of the turn, and a script that loops over a tool should not
/// put hundreds of argument objects there.
pub const MAX_CODE_MODE_CALLS: usize = 50;

/// `_meta` key carrying a command's exit code when the agent reports it as a
/// field rather than only in the output text. Frontend twin:
/// `EXIT_CODE_META_KEY` in `src/lib/activity/command.ts`.
pub const EXIT_CODE_META_KEY: &str = "codeg.exitCode";

/// The facts an OpenCode tool call records only in its `metadata`, as the
/// `_meta` entries its card reads. The live stream (from a completion's
/// `rawOutput.metadata`) and the history parser (from the stored call's
/// `state.metadata`) both write them, so a reopened session reads the same:
///
/// - `execute`: the calls the script made ([`CODE_MODE_CALLS_META_KEY`]).
/// - `shell` (1.x's `bash`): a non-zero exit code ([`EXIT_CODE_META_KEY`]).
///   OpenCode completes a command that exited non-zero successfully, with
///   `Exited with code N` (2.2.7: `Exit code: N`) as a second result block
///   (`core/src/shell/result.ts`), and 1.x never printed it, so this is the
///   one structured statement of it. A signal (`metadata.signal`, no `exit`)
///   is not lifted; the frontend reads it from the notice (`Killed by
///   SIGTERM`, 2.2.7: `Exit code: 143 (SIGTERM)`).
pub fn opencode_metadata_meta(
    name: &str,
    metadata: &serde_json::Value,
) -> serde_json::Map<String, serde_json::Value> {
    let mut extras = serde_json::Map::new();
    match name {
        "execute" => {
            if let Some(calls) = metadata.get("toolCalls").and_then(serde_json::Value::as_array) {
                let kept: Vec<serde_json::Value> = calls
                    .iter()
                    .filter(|call| call.get("tool").is_some_and(serde_json::Value::is_string))
                    .take(MAX_CODE_MODE_CALLS)
                    .cloned()
                    .collect();
                if !kept.is_empty() {
                    extras.insert(
                        CODE_MODE_CALLS_META_KEY.to_string(),
                        serde_json::Value::Array(kept),
                    );
                }
            }
        }
        "shell" | "bash" => {
            let exit = metadata.get("exit").and_then(|exit| {
                exit.as_i64().or_else(|| {
                    exit.as_f64()
                        .filter(|code| code.is_finite() && code.fract() == 0.0)
                        .map(|code| code as i64)
                })
            });
            if let Some(exit) = exit.filter(|code| *code != 0) {
                extras.insert(EXIT_CODE_META_KEY.to_string(), serde_json::json!(exit));
            }
        }
        _ => {}
    }
    extras
}

/// `_meta` for a failed grok auto-compaction: the versioned
/// `contextCompaction` payload (`{version: 1, error?}`), whose `error` the
/// compaction card shows as the reason. Shared by the live mapper and the
/// history parser so a reopened conversation renders the same card.
pub fn grok_failed_compaction_meta(update: &serde_json::Value) -> serde_json::Value {
    let mut compaction = serde_json::Map::new();
    compaction.insert("version".to_string(), 1.into());
    if let Some(reason) = update
        .get("reason")
        .or_else(|| update.get("message"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
    {
        compaction.insert("error".to_string(), reason.into());
    }
    serde_json::json!({ "contextCompaction": compaction })
}

/// Title the synthetic compaction call carries, matching the one the grok
/// bridge and both adapters' legacy calls use.
pub const CONTEXT_COMPACTION_TITLE: &str = "Context compaction";

/// Flatten an ACP summary payload — a `ContentBlock` or an array of them — to
/// its text. Non-text blocks (an image in a summary would be novel) are
/// skipped rather than stringified into JSON noise.
pub fn compaction_summary_text(value: Option<&serde_json::Value>) -> Option<String> {
    let value = value?;
    let mut out = String::new();
    let mut push = |block: &serde_json::Value| {
        if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
            out.push_str(text);
        }
    };
    match value {
        serde_json::Value::Array(blocks) => blocks.iter().for_each(&mut push),
        block => push(block),
    }
    (!out.is_empty()).then_some(out)
}

/// What a `compaction_update` says of the summary: `None` leaves the one there
/// is, and an empty text clears it (`null`, or no blocks).
pub fn compaction_summary_patch(update: &serde_json::Value) -> Option<String> {
    let summary = update.get("summary")?;
    Some(compaction_summary_text(Some(summary)).unwrap_or_default())
}

/// The `_meta` of the card codeg draws from an ACP `compaction_update`: the
/// frame's own, with the `contextCompaction` record the card is known by and
/// the claim that the call's output is the summary the agent kept.
///
/// The card keys off `contextCompaction` specifically; the adapters nest their
/// reserved fields under it on the legacy call, and claude repeats that exact
/// block on the frame. Anything else the frame carried rides along untouched.
/// claude-agent-acp 0.82.0 moved the block to
/// `_meta.jetbrains.air.contextCompaction` (and sends the top-level key to no
/// client); without taking it from there, the default would stand in for it and
/// the card would lose every token count and the duration.
pub fn compaction_card_meta(
    update: &serde_json::Value,
) -> serde_json::Map<String, serde_json::Value> {
    let text = |key: &str| {
        let text = update.get(key)?.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_string())
    };
    let mut meta = update
        .get("_meta")
        .and_then(|m| m.as_object().cloned())
        .unwrap_or_default();
    if let Some(air) = crate::acp::air_contract::air_meta_value(Some(&meta), "contextCompaction")
        .filter(|block| block.is_object())
        .cloned()
    {
        meta.entry("contextCompaction").or_insert(air);
    }
    meta.insert(
        crate::parsers::COMPACTION_SUMMARY_META_KEY.to_string(),
        serde_json::Value::Bool(true),
    );
    let payload = meta
        .entry("contextCompaction")
        .or_insert_with(|| serde_json::json!({"version": 1}));
    let Some(payload) = payload.as_object_mut() else {
        return meta;
    };
    if text("status").as_deref() == Some("cancelled") {
        // The tool-call protocol has no cancelled status. Preserve the
        // compaction's outcome on the card through history too.
        payload.insert("cancelled".into(), serde_json::Value::Bool(true));
    }
    // `error` is a sibling of `status` on the wire but a member of the card's
    // payload, so fold it in where the card looks for it. A service error
    // envelope is read down to its message first: codex forwards the raw JSON
    // here even where it gives the failure banner the sentence (see
    // `service_error`).
    if let Some(error) = text("error") {
        let error =
            crate::acp::service_error::readable_service_error_message(&error).unwrap_or(error);
        payload
            .entry("error")
            .or_insert_with(|| serde_json::Value::String(error));
    }
    meta
}
