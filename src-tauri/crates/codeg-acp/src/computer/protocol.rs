//! Frames between codeg and `codeg-computer-helper`: [`codeg_protocol::computer::protocol`],
//! re-exported, plus this crate's own source fingerprint.

pub use codeg_protocol::computer::protocol::*;

/// A fingerprint of the sources the helper is built from, the same in codeg
/// and the helper when both are built from one tree (see `build.rs`). The
/// helper says it in [`HelperReady::source`]; a development codeg checks it.
/// Defined in each package whose build script emits `CODEG_COMPUTER_SOURCE`,
/// which is why it is not in `codeg_protocol`.
pub const SOURCE_FINGERPRINT: &str = env!("CODEG_COMPUTER_SOURCE");
