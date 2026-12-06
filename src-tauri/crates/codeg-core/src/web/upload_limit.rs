//! The per-attachment upload cap. Split out of `web::handlers::files` (which
//! re-exports it) for the crate layering: `acp::prompt_hydration` and
//! `personal_agent::handoff` bound reads by it without reaching the HTTP
//! handlers.

/// Hard cap on a single uploaded attachment.
///
/// This is the user-facing attachment ceiling for web / remote-workspace mode,
/// and for a desktop paste with no file behind it (`store_attachment_bytes`);
/// oversize is rejected with a visible toast. It is sized to match the desktop
/// drag-drop image limit (`DRAG_DROP_IMAGE_MAX_BYTES`, 20 MB) so the same
/// screenshot attaches in every mode. Uploaded images are re-inlined into the
/// prompt server-side (`acp::prompt_hydration`), so this also bounds that
/// read-back. The handler streams to disk chunk-by-chunk, so raising the cap
/// does not change peak memory. The chunk-summing check inside the streaming
/// loop is the authoritative boundary; the route's `DefaultBodyLimit` (this
/// value + 64 KiB of multipart overhead, see `router.rs`) rejects grossly
/// oversized bodies before they stream.
///
/// Mirrored by `UPLOAD_MAX_BYTES` in `commands/remote_proxy.rs` and
/// `src/lib/api.ts` — keep the three in lockstep. The docs site also states
/// this cap (Storage limits,
/// <https://docs.codeg.app/getting-started/configuration#storage-limits>, in
/// English and Chinese); update it there whenever the value changes.
pub const UPLOAD_MAX_BYTES: u64 = 20 * 1024 * 1024;
