//! The fingerprint a fork point's agent message is matched by — shared by the
//! live fork (`codeg_lib`'s `acp::fork`, which re-exports it at its old path)
//! and the Codex history parser, which records the same hash.

/// `sha256:<64 lowercase hex>` of `text`, the shape codex-acp compares against.
pub fn fingerprint_agent_message(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    format!("sha256:{:x}", hasher.finalize())
}
