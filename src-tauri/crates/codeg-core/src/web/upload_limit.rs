//! Per-attachment upload and multimodal message body limits.
//!
//! Split out of `web::handlers::files` (which re-exports the upload helpers)
//! for the crate layering: `acp::prompt_hydration`, `personal_agent::handoff`,
//! `commands::file_io`, `commands::remote_proxy`, and `web::router` all share
//! these limits without circular dependencies.

/// Env var overriding the default per-file attachment upload limit (bytes).
///
/// Must be a positive decimal integer (e.g. `104857600` for 100 MiB). Unset or
/// invalid values fall back to [`UPLOAD_MAX_BYTES`].
pub const UPLOAD_MAX_FILE_BYTES_ENV: &str = "CODEG_UPLOAD_MAX_FILE_BYTES";

/// Env var overriding the HTTP JSON body limit for message/prompt routes that
/// carry multimodal `blocks` (such as `/api/personal_agent_send` and
/// `/api/acp_prompt`), in bytes.
///
/// Must be a positive decimal integer. Unset or invalid values fall back to
/// [`DEFAULT_MESSAGE_BODY_LIMIT`].
pub const MAX_MESSAGE_BODY_BYTES_ENV: &str = "CODEG_MAX_MESSAGE_BODY_BYTES";

/// Default cap on a single uploaded attachment (50 MiB).
///
/// This is the user-facing default attachment ceiling for web / remote-workspace
/// mode, and for a desktop paste with no file behind it
/// (`store_attachment_bytes`); oversize is rejected with a visible toast.
/// Operators can override it at runtime via [`UPLOAD_MAX_FILE_BYTES_ENV`].
///
/// Sized to match the desktop drag-drop image limit
/// (`DRAG_DROP_IMAGE_MAX_BYTES`, 50 MiB) so the same screenshot or file
/// attaches in every mode. Uploaded images are re-inlined into the prompt
/// server-side (`acp::prompt_hydration`), so this also bounds that read-back.
/// The handler streams to disk chunk-by-chunk, so raising the cap does not
/// change peak memory. The chunk-summing check inside the streaming loop is
/// the authoritative boundary; the route's `DefaultBodyLimit` (this value +
/// [`UPLOAD_ATTACHMENT_MULTIPART_OVERHEAD`], see `router.rs`) rejects grossly
/// oversized bodies before they stream.
///
/// Mirrored by `UPLOAD_MAX_BYTES` in `src/lib/api.ts` — keep the two defaults
/// in lockstep. The docs site also states this default cap (Storage limits,
/// <https://docs.codeg.app/getting-started/configuration#storage-limits>, in
/// English and Chinese); update it there whenever the default changes.
pub const UPLOAD_MAX_BYTES: u64 = 50 * 1024 * 1024;

/// Multipart boundary/header slack added on top of the per-file upload limit
/// for `/api/upload_attachment`'s Axum `DefaultBodyLimit`.
pub const UPLOAD_ATTACHMENT_MULTIPART_OVERHEAD: usize = 64 * 1024;

/// Default HTTP body limit for JSON endpoints that carry multimodal `blocks`
/// (e.g. `/api/personal_agent_send`, `/api/acp_prompt`, `/api/acp_send_prompt`,
/// `/api/submit_session_feedback`, and work-task prompt/feedback endpoints).
///
/// Without a route-level limit, Axum's default 2 MiB `DefaultBodyLimit` rejects
/// multi-image base64 JSON payloads with HTTP 413 (`Failed to buffer the
/// request body: length limit exceeded`). 96 MiB matches
/// `BACKGROUND_SET_BODY_LIMIT`, stays within the relay Shell's 100 MiB
/// `SW_MAX_REQUEST_BODY`, and leaves headroom for multiple high-resolution
/// images in a single message. Operators on direct deployments can override it
/// via [`MAX_MESSAGE_BODY_BYTES_ENV`].
pub const DEFAULT_MESSAGE_BODY_LIMIT: usize = 96 * 1024 * 1024;

/// Outcome of parsing a positive byte-limit environment variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ByteLimitConfig {
    /// Env var unset or empty/whitespace-only; use the default.
    Unset,
    /// Env var parsed as a positive integer byte count.
    Configured(u64),
    /// Env var was non-empty but could not be parsed as a positive `u64`
    /// (including `0`, negative numbers, or unit-suffixed strings like `"50MB"`).
    /// Callers fall back to the default and emit a startup WARN naming the raw
    /// string.
    Invalid(String),
}

impl ByteLimitConfig {
    /// Active configured byte limit, if valid and present.
    pub fn configured_bytes(&self) -> Option<u64> {
        match self {
            ByteLimitConfig::Configured(n) => Some(*n),
            ByteLimitConfig::Unset | ByteLimitConfig::Invalid(_) => None,
        }
    }
}

/// Pure-function parser for positive byte-count env vars so unit tests never
/// mutate process-global environment state.
pub fn parse_positive_byte_limit(raw: Option<&str>) -> ByteLimitConfig {
    let Some(s) = raw else {
        return ByteLimitConfig::Unset;
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return ByteLimitConfig::Unset;
    }
    match trimmed.parse::<u64>() {
        Ok(n) if n > 0 => ByteLimitConfig::Configured(n),
        _ => ByteLimitConfig::Invalid(trimmed.to_string()),
    }
}

/// Parsed configuration of [`UPLOAD_MAX_FILE_BYTES_ENV`].
pub fn upload_max_file_bytes_config() -> ByteLimitConfig {
    parse_positive_byte_limit(std::env::var(UPLOAD_MAX_FILE_BYTES_ENV).ok().as_deref())
}

/// Parsed configuration of [`MAX_MESSAGE_BODY_BYTES_ENV`].
pub fn message_body_limit_config() -> ByteLimitConfig {
    parse_positive_byte_limit(std::env::var(MAX_MESSAGE_BODY_BYTES_ENV).ok().as_deref())
}

/// Resolve the active per-file upload limit from a parsed config.
pub fn resolve_upload_max_file_bytes(config: &ByteLimitConfig) -> u64 {
    config.configured_bytes().unwrap_or(UPLOAD_MAX_BYTES)
}

/// Active per-file attachment upload limit (bytes), honoring
/// [`UPLOAD_MAX_FILE_BYTES_ENV`] when valid.
pub fn upload_max_file_bytes() -> u64 {
    resolve_upload_max_file_bytes(&upload_max_file_bytes_config())
}

/// Axum body limit for `/api/upload_attachment` given a per-file byte limit.
pub fn upload_attachment_body_limit_for(max_file_bytes: u64) -> usize {
    usize::try_from(max_file_bytes)
        .unwrap_or(usize::MAX)
        .saturating_add(UPLOAD_ATTACHMENT_MULTIPART_OVERHEAD)
}

/// Active Axum body limit for `/api/upload_attachment`.
pub fn upload_attachment_body_limit() -> usize {
    upload_attachment_body_limit_for(upload_max_file_bytes())
}

/// Resolve the active multimodal message JSON body limit from a parsed config.
pub fn resolve_message_body_limit(config: &ByteLimitConfig) -> usize {
    config
        .configured_bytes()
        .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
        .unwrap_or(DEFAULT_MESSAGE_BODY_LIMIT)
}

/// Active Axum body limit for multimodal message JSON endpoints, honoring
/// [`MAX_MESSAGE_BODY_BYTES_ENV`] when valid.
pub fn message_body_limit() -> usize {
    resolve_message_body_limit(&message_body_limit_config())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_positive_byte_limit_classifies_all_branches() {
        assert_eq!(parse_positive_byte_limit(None), ByteLimitConfig::Unset);
        assert_eq!(parse_positive_byte_limit(Some("")), ByteLimitConfig::Unset);
        assert_eq!(
            parse_positive_byte_limit(Some("   \t  ")),
            ByteLimitConfig::Unset
        );
        assert_eq!(
            parse_positive_byte_limit(Some("  52428800  ")),
            ByteLimitConfig::Configured(52_428_800)
        );
        assert_eq!(
            parse_positive_byte_limit(Some("0")),
            ByteLimitConfig::Invalid("0".to_string())
        );
        assert_eq!(
            parse_positive_byte_limit(Some("-10")),
            ByteLimitConfig::Invalid("-10".to_string())
        );
        assert_eq!(
            parse_positive_byte_limit(Some("50MB")),
            ByteLimitConfig::Invalid("50MB".to_string())
        );
        assert_eq!(
            parse_positive_byte_limit(Some("not-a-number")),
            ByteLimitConfig::Invalid("not-a-number".to_string())
        );
    }

    #[test]
    fn resolve_limits_fall_back_to_defaults_on_unset_or_invalid() {
        assert_eq!(
            resolve_upload_max_file_bytes(&ByteLimitConfig::Unset),
            UPLOAD_MAX_BYTES
        );
        assert_eq!(
            resolve_upload_max_file_bytes(&ByteLimitConfig::Invalid("50MB".into())),
            UPLOAD_MAX_BYTES
        );
        assert_eq!(
            resolve_upload_max_file_bytes(&ByteLimitConfig::Configured(100 * 1024 * 1024)),
            100 * 1024 * 1024
        );

        assert_eq!(
            resolve_message_body_limit(&ByteLimitConfig::Unset),
            DEFAULT_MESSAGE_BODY_LIMIT
        );
        assert_eq!(
            resolve_message_body_limit(&ByteLimitConfig::Invalid("0".into())),
            DEFAULT_MESSAGE_BODY_LIMIT
        );
        assert_eq!(
            resolve_message_body_limit(&ByteLimitConfig::Configured(128 * 1024 * 1024)),
            128 * 1024 * 1024
        );
    }

    #[test]
    fn upload_attachment_body_limit_adds_multipart_overhead_safely() {
        assert_eq!(
            upload_attachment_body_limit_for(UPLOAD_MAX_BYTES),
            UPLOAD_MAX_BYTES as usize + UPLOAD_ATTACHMENT_MULTIPART_OVERHEAD
        );
        assert_eq!(upload_attachment_body_limit_for(u64::MAX), usize::MAX);
    }
}
