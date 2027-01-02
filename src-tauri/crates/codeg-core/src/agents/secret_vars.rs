//! Which names hold a credential.

/// Names that carry a credential without looking like it: a login's file or a
/// whole configuration as one value.
const SECRET_NAMES: &[&str] = &[
    "AWS_BEARER_TOKEN_BEDROCK",
    "GROK_AUTH",
    "OPENCODE_AUTH_CONTENT",
    "OPENCODE_CONFIG_CONTENT",
];

/// Names that end like one and hold the name of a variable instead, or of a
/// setting of git's (`GIT_CONFIG_KEY_0`).
const REFERENCE_NAMES: &[&str] = &["ENV_KEY", "KEY_ENV", "TOKEN_ENV", "GIT_CONFIG_KEY"];

/// `apiKey`, `api-key` and `API_KEY` as one spelling.
fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut after_lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            out.push('_');
            after_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && after_lower {
            out.push('_');
        }
        after_lower = !c.is_ascii_uppercase();
        out.push(c.to_ascii_uppercase());
    }
    out
}

/// Whether `name`, of a variable or of a setting, holds a key, a token, a
/// password or request headers. An address, a switch or a limit (`…_BASE_URL`,
/// `CLAUDE_CODE_USE_BEDROCK`, `…_MAX_OUTPUT_TOKENS`) isn't one: the user has
/// to be able to read it.
pub fn is_secret_var(name: &str) -> bool {
    let name = normalize(name);
    // `OPENAI_API_KEY_2` is a key like the first.
    let name = name.trim_end_matches(|c: char| c == '_' || c.is_ascii_digit());
    if SECRET_NAMES.contains(&name) {
        return true;
    }
    if REFERENCE_NAMES.iter().any(|end| name.ends_with(end)) {
        return false;
    }
    match name.rsplit('_').next() {
        // A bare `key` is a key of the keyboard as often as one of an API.
        Some("KEY") => name != "KEY",
        Some(
            "APIKEY" | "TOKEN" | "SECRET" | "CREDENTIAL" | "PASSWORD" | "PASSWD" | "PASSPHRASE"
            | "AUTHORIZATION" | "COOKIE" | "HEADERS",
        ) => true,
        _ => false,
    }
}
