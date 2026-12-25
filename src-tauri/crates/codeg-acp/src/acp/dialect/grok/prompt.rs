//! The prompt blocks bound for grok: every image on the carriage it can read.

use crate::acp::types::PromptInputBlock;

/// The image mime types grok's normalizer actually decodes — verbatim the set
/// its own clipboard reader accepts (`xai-grok-shared/src/clipboard.rs`), and
/// the boundary between the two carriages in [`normalize_grok_image_blocks`].
///
/// Measured against grok 1.0.0: png / webp / bmp / tiff round-trip through the
/// describe sidecar (jpeg is one of the two formats grok itself re-encodes to,
/// gif rides the same table). `image/svg+xml` does NOT — its validator answers
/// `unsupported or unrecognised image format` and the image never reaches the
/// model. Deliberately an allow-list, not a `image/*` prefix test: a mime we
/// have no evidence for keeps the resource carriage, which is where it already
/// was, so a wrong guess here can never be a regression.
pub(crate) fn grok_decodes_image_mime(mime: &str) -> bool {
    matches!(
        mime.trim().to_ascii_lowercase().as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp" | "image/tiff"
    )
}

/// Whether a mime names an image at all — the outer guard on the demotion, so a
/// malformed `Image` block carrying something else entirely is left untouched.
/// Normalized exactly like [`grok_decodes_image_mime`]: if the two guards
/// disagreed about the same string (`IMAGE/SVG+XML` reads as "not an image" to a
/// case-sensitive test), an undecodable format would slip through as native.
pub(crate) fn is_image_mime(mime: &str) -> bool {
    mime.trim().to_ascii_lowercase().starts_with("image/")
}

/// Put every attached image on the carriage grok can actually read.
///
/// Two encodings carry the same bytes and grok treats them very differently:
///
/// * A native `Image` block runs its describe sidecar — the ONLY path where the
///   model sees pixels (see `Grok::prompt_capabilities`). But grok validates
///   the format first and DROPS anything it cannot decode.
/// * A `Resource` blob is saved into the session's `assets/` and announced to
///   the model as a file path. No pixels, but for a text-shaped image (svg) the
///   model can just read the source — measurably better than a drop.
///
/// So decodable images are promoted (queued drafts and work-task prompts
/// composed before codeg advertised `image:true` still carry the old shape),
/// and undecodable ones are demoted back — the composer only sees the single
/// `image` capability bit and cannot make this call per mime.
pub(crate) fn normalize_grok_image_blocks(blocks: Vec<PromptInputBlock>) -> Vec<PromptInputBlock> {
    blocks
        .into_iter()
        .enumerate()
        .map(|(index, block)| match block {
            PromptInputBlock::Resource {
                uri,
                mime_type: Some(mime),
                text: None,
                blob: Some(blob),
            } if grok_decodes_image_mime(&mime) && !blob.is_empty() => PromptInputBlock::Image {
                data: blob,
                mime_type: mime,
                uri: Some(uri),
            },
            PromptInputBlock::Image {
                data,
                mime_type,
                uri,
            } if is_image_mime(&mime_type)
                && !grok_decodes_image_mime(&mime_type)
                && !data.is_empty() =>
            {
                PromptInputBlock::Resource {
                    // A pasted image has no path; its position in this prompt is
                    // the stable identifier, same as the work-task engine's.
                    uri: uri.unwrap_or_else(|| format!("clipboard://grok-image-{index}")),
                    mime_type: Some(mime_type),
                    text: None,
                    blob: Some(data),
                }
            }
            other => other,
        })
        .collect()
}
