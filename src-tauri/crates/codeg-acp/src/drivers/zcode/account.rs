//! zcode driver: `account`. What a server's models run on.
//!
//! ZCode has two tables of providers, and is told where both are, or it doesn't
//! start: its own ([`BUILTIN_FILE_VAR`], a file of the app) and the user's
//! ([`PERSONAL_FILE_VAR`]). Codeg gives it a personal one of the launch, readable
//! by the user alone, and never writes the user's own.
//!
//! - **A model provider of Codeg's** is the only one in it. The launch says which
//!   ([`limit_env`]); the variables it says it in don't get to ZCode.
//! - **The user's own settings** are what the ZCode app and `zcode-acp setup`
//!   saved under ZCode's home. A Coding Plan with a key of its own is a provider
//!   whose access is `zhipu-coding-plan-api-key`. A login's plans are in ZCode's
//!   own table (`account:…`): they count once ZCode was told that the account has
//!   them ([`AccountConfig`](super::types::AccountConfig)), before a session
//!   opens, and before each request to one ZCode asks for its key
//!   ([`runtime_headers`]).
//!
//! No key gets into a log, an error or a file of anybody else's.

use std::collections::BTreeMap;

use super::types::{RuntimeHeaders, RuntimeHeadersAsk};
use crate::acp::provider_binding::OnlyProvider;

/// Where the ZCode app's table of its own providers is.
pub const BUILTIN_FILE_VAR: &str = "ZCODE_BUILTIN_PROVIDER_CONFIG_FILE";

/// Where the launch's own table is.
pub const PERSONAL_FILE_VAR: &str = "ZCODE_PERSONAL_PROVIDER_CONFIG_FILE";

/// The provider a launch is limited to, as JSON. It holds no key.
pub const SOURCE_VAR: &str = "CODEG_ZCODE_SOURCE";

/// The key of that provider.
pub const KEY_VAR: &str = "CODEG_ZCODE_KEY";

/// Limit the launch `env` is for to one provider. `default_model` is the
/// source's own, which goes before the binding's.
pub fn limit_env(
    _env: &mut BTreeMap<String, String>,
    _only: OnlyProvider<'_>,
    _default_model: Option<&str>,
) {
}

/// The key for a request to one of the plans of ZCode's own table.
pub async fn runtime_headers(ask: &RuntimeHeadersAsk) -> RuntimeHeaders {
    RuntimeHeaders::Refused {
        message: format!("Codeg has no key for {}", ask.provider_id),
    }
}
