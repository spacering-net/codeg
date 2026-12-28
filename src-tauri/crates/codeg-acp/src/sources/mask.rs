//! Keys as the interface gets to see them: of an environment variable that
//! holds one, and of a key in the text of a CLI's config file, only the last
//! characters. What comes back unchanged keeps the stored value, so a form can
//! be saved without anyone reading the key.
//!
//! It keeps it only where it was shown, and only while it is still the one that
//! is stored. Else a page that is out of date would put its old address next to
//! a new key, and a key moved to a setting that isn't masked would be shown.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::acp::opencode_config;
use crate::app_error::AppCommandError;
use crate::models::model_provider::key_hint;

/// Stands for the part of a key that isn't shown.
const MASK: &str = "\u{2022}\u{2022}\u{2022}\u{2022}";
const BULLET: char = '\u{2022}';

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

/// `secret` as it is shown; an empty one stays empty.
pub fn mask(secret: &str) -> String {
    if secret.is_empty() {
        return String::new();
    }
    format!("{MASK}{}", key_hint(secret).unwrap_or_default())
}

/// Whether `value` is one [`mask`] made, and not something typed.
pub fn is_masked(value: &str) -> bool {
    value.starts_with(MASK)
}

/// `value`, given for `name`, as it is to be stored: a masked one is `stored`,
/// which it has to be the mask of.
pub fn unmask(name: &str, value: &str, stored: Option<&str>) -> Result<String, AppCommandError> {
    if !is_masked(value) {
        return Ok(value.to_owned());
    }
    stored
        .filter(|stored| mask(stored) == value)
        .map(str::to_owned)
        .ok_or_else(|| {
            AppCommandError::invalid_input(format!(
                "{name} can't be kept as it was shown: what is stored changed since, or is \
                 another one's. Enter the value again."
            ))
        })
}

/// `env` as it is shown.
pub fn mask_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    env.iter()
        .map(|(name, value)| {
            let shown = if is_secret_var(name) {
                mask(value)
            } else {
                value.clone()
            };
            (name.clone(), shown)
        })
        .collect()
}

/// `new` as it is to be stored: a masked value is the one `stored` has under
/// that very name ([`unmask`]).
pub fn unmask_env(
    new: &BTreeMap<String, String>,
    stored: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, AppCommandError> {
    new.iter()
        .map(|(name, value)| {
            let value = unmask(name, value, stored.get(name).map(String::as_str))?;
            Ok((name.clone(), value))
        })
        .collect()
}

/// `name: "value"`, `"name": "value"` and `name = 'value'`, as JSON, TOML and
/// YAML write them.
static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"["']?(?P<name>[A-Za-z_][A-Za-z0-9_.\-]*)["']?[ \t]*[:=]\s*(?:"(?P<double>(?:[^"\\\n]|\\.)*)"|'(?P<single>[^'\n]*)')"#,
    )
    .expect("a valid pattern")
});

/// `name: value` on a line of its own, as YAML writes it.
static PLAIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?m)^[ \t]*(?:-[ \t]+)?["']?(?P<name>[A-Za-z_][A-Za-z0-9_.\-]*)["']?:[ \t]+(?P<plain>[^\s"'#\[\]{}&*!|>,][^\r\n]*?)[ \t]*,?(?:[ \t]+#.*)?[ \t]*\r?$"#,
    )
    .expect("a valid pattern")
});

/// Whether what a setting of a secret's name holds is one, and not a reference
/// to where it is (`$NAME`, `{env:NAME}`, a variable's name).
fn is_secret_text(value: &str) -> bool {
    if value.is_empty() || value.contains(MASK) {
        return false;
    }
    // A brace also begins a configuration that is written as one value.
    let braced = value.starts_with('{') && !value.contains('"');
    if value.starts_with('$') || value.starts_with('!') || braced {
        return false;
    }
    let variable = value.contains('_')
        && value
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    !variable
}

/// Where the secrets of `text` are, in order.
fn secrets_in(text: &str) -> Vec<Range<usize>> {
    let mut found: Vec<Range<usize>> = Vec::new();
    for hit in QUOTED.captures_iter(text) {
        if let Some(value) = hit.name("double").or_else(|| hit.name("single")) {
            if is_secret_var(&hit["name"]) && is_secret_text(value.as_str()) {
                found.push(value.range());
            }
        }
    }
    for hit in PLAIN.captures_iter(text) {
        let value = hit.name("plain").expect("part of every match");
        let literal = matches!(value.as_str(), "null" | "true" | "false" | "~")
            || value.as_str().parse::<f64>().is_ok();
        if is_secret_var(&hit["name"]) && !literal && is_secret_text(value.as_str()) {
            found.push(value.range());
        }
    }
    found.sort_by_key(|range| range.start);
    let mut end = 0;
    found.retain(|range| {
        let apart = range.start >= end;
        if apart {
            end = range.end;
        }
        apart
    });
    found
}

/// Each secret of `text` as it is written there, and what it is shown as. Two
/// that end alike get masks of different length, so that each can be told from
/// the other when it comes back.
fn masks_of(text: &str) -> Vec<(&str, String)> {
    let mut masks: Vec<(&str, String)> = Vec::new();
    for range in secrets_in(text) {
        let secret = &text[range];
        if masks.iter().any(|(known, _)| *known == secret) {
            continue;
        }
        // The last characters of an escaped text may be half an escape.
        let mut shown = if secret.contains('\\') {
            MASK.to_owned()
        } else {
            mask(secret)
        };
        while masks.iter().any(|(_, known)| *known == shown) {
            shown.insert(0, BULLET);
        }
        masks.push((secret, shown));
    }
    masks
}

/// The text of a config file (JSON, TOML or YAML) as it is shown.
pub fn mask_text(text: &str) -> String {
    let masks = masks_of(text);
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for range in secrets_in(text) {
        let secret = &text[range.clone()];
        out.push_str(&text[from..range.start]);
        match masks.iter().find(|(known, _)| *known == secret) {
            Some((_, shown)) => out.push_str(shown),
            None => out.push_str(MASK),
        }
        from = range.end;
    }
    out.push_str(&text[from..]);
    out
}

/// The masked values of a config text, each with the names of the settings that
/// lead to it. `None` for a text that doesn't read.
fn masked_settings(text: &str) -> Option<BTreeSet<(Vec<String>, String)>> {
    fn walk(value: &Value, at: &mut Vec<String>, found: &mut BTreeSet<(Vec<String>, String)>) {
        match value {
            Value::String(text) if text.contains(MASK) => {
                found.insert((at.clone(), text.clone()));
            }
            // An entry of a list has no name, and may move in it.
            Value::Array(entries) => entries.iter().for_each(|entry| walk(entry, at, found)),
            Value::Object(settings) => {
                for (name, value) in settings {
                    at.push(name.clone());
                    walk(value, at, found);
                    at.pop();
                }
            }
            _ => {}
        }
    }
    let read = opencode_config::parse(text)
        .ok()
        .or_else(|| toml::from_str(text).ok())
        .or_else(|| serde_yaml::from_str(text).ok())
        .filter(Value::is_object)?;
    let mut found = BTreeSet::new();
    walk(&read, &mut Vec::new(), &mut found);
    Some(found)
}

/// `new` as it is to be written: every mask [`mask_text`] made of `stored` is
/// the secret again, in the setting it was shown in. One that `stored` has
/// nothing for is refused: the file was changed after it was shown, and dots
/// are not to be written as a key.
pub fn unmask_text(new: &str, stored: &str) -> Result<String, AppCommandError> {
    if !new.contains(MASK) {
        return Ok(new.to_owned());
    }
    let masks = masks_of(stored);
    let mut out = String::with_capacity(new.len());
    let mut put_back: Vec<Range<usize>> = Vec::new();
    let mut rest = new;
    while let Some(at) = rest.find(MASK) {
        out.push_str(&rest[..at]);
        let shown = &rest[at..];
        let dots = shown.len() - shown.trim_start_matches(BULLET).len();
        let known = masks
            .iter()
            .filter(|(_, mask)| {
                let hint = mask.trim_start_matches(BULLET);
                mask.len() - hint.len() == dots
                    && shown[dots..].starts_with(hint)
                    && ends_a_value(&shown[mask.len()..])
            })
            .max_by_key(|(_, mask)| mask.len());
        match known {
            Some((secret, mask)) => {
                put_back.push(out.len()..out.len() + secret.len());
                out.push_str(secret);
                rest = &shown[mask.len()..];
            }
            // Dots the file itself has.
            None if stored.contains(&shown[..dots]) => {
                out.push_str(&shown[..dots]);
                rest = &shown[dots..];
            }
            None => {
                return Err(AppCommandError::invalid_input(
                    "The configuration changed since it was opened. Reload it and save again.",
                ))
            }
        }
    }
    out.push_str(rest);
    // A comment is no setting, and not every text reads: what is put back is to
    // be masked again there too.
    let elsewhere = match (masked_settings(new), masked_settings(&mask_text(stored))) {
        (Some(now), Some(shown)) => !now.is_subset(&shown),
        _ => false,
    };
    let hidden = secrets_in(&out);
    if elsewhere || !put_back.iter().all(|at| hidden.contains(at)) {
        return Err(AppCommandError::invalid_input(
            "A key that is shown masked can't be moved to another setting. Enter it there in full.",
        ));
    }
    Ok(out)
}

/// The secret of `env` and of the config `texts` that is shown as `masked`,
/// for a use that needs it in full. `None` when there is none, or when two
/// that differ are shown alike: it is never guessed which one is meant.
pub fn secret_shown_as(
    masked: &str,
    env: &BTreeMap<String, String>,
    texts: &[String],
) -> Option<String> {
    if !is_masked(masked) {
        return None;
    }
    let mut found: BTreeSet<&str> = env
        .iter()
        .filter(|(name, value)| is_secret_var(name) && mask(value) == masked)
        .map(|(_, value)| value.trim())
        .collect();
    for text in texts {
        for (secret, shown) in masks_of(text) {
            // With an escape in it, it isn't the key as it is sent.
            if (shown == masked || mask(secret) == masked) && !secret.contains('\\') {
                found.insert(secret.trim());
            }
        }
    }
    let mut found = found.into_iter();
    match (found.next(), found.next()) {
        (Some(only), None) => Some(only.to_owned()),
        _ => None,
    }
}

/// Whether a value ends where `rest` begins.
fn ends_a_value(rest: &str) -> bool {
    match rest.chars().next() {
        None => true,
        Some(c) => c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}' | ']' | '#'),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn only_a_credential_is_hidden() {
        for name in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_CUSTOM_HEADERS",
            "AWS_BEARER_TOKEN_BEDROCK",
            "AWS_SECRET_ACCESS_KEY",
            "AGY_LLM_GATEWAY_HEADERS",
            "CODEBUDDY_CUSTOM_HEADERS",
            "OPENCODE_CONFIG_CONTENT",
            "OPENAI_API_KEY_2",
            "openai_api_key",
            "HF_TOKEN",
            "TOKEN",
            "CLIENT_SECRET",
            "DB_PASSWORD",
            "OPENCODE_AUTH_CONTENT",
            "apiKey",
            "x-api-key",
            "experimental_bearer_token",
            "Authorization",
        ] {
            assert!(is_secret_var(name), "{name}");
        }
        for name in [
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_MODEL",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "HTTPS_PROXY",
            "PATH",
            "KEYBOARD",
            "key",
            "apiKeyHelper",
            "headersHelper",
            "CLAUDE_CODE_API_KEY_HELPER_TTL_MS",
            "env_key",
            "bearer_token_env_var",
            "GIT_CONFIG_KEY_0",
            "maxTokens",
        ] {
            assert!(!is_secret_var(name), "{name}");
        }
    }

    #[test]
    fn a_key_shows_its_last_four() {
        let shown = mask_env(&env(&[
            ("ANTHROPIC_API_KEY", "sk-test-0000a1b2"),
            ("SHORT_TOKEN", "abc"),
            ("EMPTY_KEY", ""),
            ("ANTHROPIC_BASE_URL", "https://api.example.com"),
        ]));
        assert_eq!(
            shown,
            env(&[
                ("ANTHROPIC_API_KEY", "\u{2022}\u{2022}\u{2022}\u{2022}a1b2"),
                ("SHORT_TOKEN", "\u{2022}\u{2022}\u{2022}\u{2022}"),
                ("EMPTY_KEY", ""),
                ("ANTHROPIC_BASE_URL", "https://api.example.com"),
            ])
        );
    }

    #[test]
    fn what_comes_back_masked_keeps_its_value() {
        let stored = env(&[
            ("XAI_API_KEY", "xai-test-0000a1b2"),
            ("GROK_AUTH_MODE", "api_key"),
        ]);
        assert_eq!(unmask_env(&mask_env(&stored), &stored).unwrap(), stored);

        // Typed anew, emptied and taken out.
        for given in [
            env(&[("XAI_API_KEY", "xai-test-new")]),
            env(&[("XAI_API_KEY", "")]),
            BTreeMap::new(),
        ] {
            assert_eq!(unmask_env(&given, &stored).unwrap(), given);
        }
    }

    #[test]
    fn a_masked_value_is_kept_under_its_own_name_only() {
        let stored = env(&[
            ("ANTHROPIC_API_KEY", "sk-test-0000a1b2"),
            ("ANTHROPIC_BASE_URL", "https://api.example.com"),
        ]);
        let masked = mask("sk-test-0000a1b2");
        for given in [
            env(&[("ANTHROPIC_AUTH_TOKEN", masked.as_str())]),
            // One whose value is shown.
            env(&[("ANTHROPIC_BASE_URL", masked.as_str())]),
            env(&[
                ("ANTHROPIC_API_KEY", masked.as_str()),
                ("ANTHROPIC_AUTH_TOKEN", masked.as_str()),
            ]),
        ] {
            let error = unmask_env(&given, &stored).unwrap_err().message;
            assert!(error.contains("Enter the value again"), "{error}");
            assert!(!error.contains("a1b2"), "{error}");
        }
        let given = env(&[("ANTHROPIC_API_KEY", masked.as_str())]);
        assert!(unmask_env(&given, &BTreeMap::new()).is_err());
    }

    /// A page from before another one stored a new address and key.
    #[test]
    fn the_mask_of_a_key_that_was_replaced_is_refused() {
        let shown = mask_env(&env(&[("OPENAI_API_KEY", "sk-test-0000a1b2")]));
        let now = env(&[("OPENAI_API_KEY", "sk-other-000c3d4")]);
        assert!(unmask_env(&shown, &now).is_err());
    }

    #[test]
    fn one_field_keeps_its_stored_key() {
        let masked = mask("sk-test-0000a1b2");
        let key = |value: &str, stored: Option<&str>| unmask("The key", value, stored).ok();
        assert_eq!(
            key(&masked, Some("sk-test-0000a1b2")).as_deref(),
            Some("sk-test-0000a1b2")
        );
        assert_eq!(key(&masked, Some("sk-old")), None);
        assert_eq!(key(&masked, None), None);
        assert_eq!(key("sk-new", Some("sk-old")).as_deref(), Some("sk-new"));
        assert_eq!(key("", Some("sk-old")).as_deref(), Some(""));
    }

    #[test]
    fn a_config_text_shows_no_key_and_comes_back_whole() {
        for text in [
            // JSON
            r#"{
  "env": { "ANTHROPIC_AUTH_TOKEN": "sk-test-0000a1b2", "ANTHROPIC_BASE_URL": "https://x.example" },
  "apiKey":"sk-test-0000c3d4",
  "model": "opus"
}"#,
            // A whole configuration as one value
            r#"{"env": {
  "OPENCODE_CONFIG_CONTENT": "{\"provider\":{\"x\":{\"options\":{\"apiKey\":\"sk-test-1\"}}}}",
  "MY_API_KEY": "sk-test-0000a1b2", "OTHER_API_KEY": "sk-test-0000c3d4"
}}"#,
            // TOML
            "model = \"gpt\"\n[model_providers.x]\nenv_key = \"MY_API_KEY\"\n\
             experimental_bearer_token = 'sk-test-0000a1b2'\n\
             http_headers = { \"X-Api-Key\" = \"sk-test-0000c3d4\" }\n",
            // YAML
            "model:\n  api_key: sk-test-0000a1b2  # mine\n  base_url: https://x.example\n\
             custom:\n  - api_key: \"sk-test-0000c3d4\"\n    authorization: Bearer sk-test-1\n",
        ] {
            let shown = mask_text(text);
            assert!(!shown.contains("sk-test"), "{shown}");
            assert!(shown.contains("\u{2022}\u{2022}\u{2022}\u{2022}a1b2"), "{shown}");
            assert!(shown.contains("\u{2022}\u{2022}\u{2022}\u{2022}c3d4"), "{shown}");
            assert_eq!(unmask_text(&shown, text).unwrap(), text);
        }
    }

    #[test]
    fn what_names_a_key_instead_of_holding_it_stays_readable() {
        for text in [
            r#"{"apiKey": "${OPENAI_API_KEY}", "token": "", "secret": null}"#,
            r#"{"apiKey": "{env:OPENAI_API_KEY}", "password": true, "a_token": 12}"#,
            r#"{"apiKey": "OPENAI_API_KEY", "apiKeyHelper": "/bin/key.sh"}"#,
            "api_key: $OPENAI_API_KEY\ntoken: null\n",
        ] {
            assert_eq!(mask_text(text), text);
        }
    }

    #[test]
    fn two_keys_that_end_alike_are_told_apart() {
        let text = r#"{"a_key": "one-0000a1b2", "b_key": "two-0000a1b2", "c_key": "x\"1"}"#;
        let shown = mask_text(text);
        assert_eq!(
            shown,
            format!(
                r#"{{"a_key": "{MASK}a1b2", "b_key": "{BULLET}{MASK}a1b2", "c_key": "{MASK}"}}"#
            )
        );
        assert_eq!(unmask_text(&shown, text).unwrap(), text);
        // Edited around it, and the first taken out.
        assert_eq!(
            unmask_text(
                &format!(r#"{{"b_key":"{BULLET}{MASK}a1b2","new_key":"typed"}}"#),
                text
            )
            .unwrap(),
            r#"{"b_key":"two-0000a1b2","new_key":"typed"}"#
        );
    }

    #[test]
    fn a_mask_nothing_stands_behind_is_refused() {
        let shown = mask_text(r#"{"api_key": "sk-test-0000a1b2"}"#);
        assert!(unmask_text(&shown, r#"{"api_key": "sk-test-0000ffff"}"#).is_err());
        assert!(unmask_text(&shown, "").is_err());
        // Dots of the user's own.
        let own = format!("# {MASK}\nmodel = \"x\"\n");
        assert_eq!(unmask_text(&own, &own).unwrap(), own);
    }

    #[test]
    fn a_masked_key_stays_in_the_setting_it_was_shown_in() {
        let refused = |new: String, stored: &str| {
            let error = unmask_text(&new, stored).unwrap_err().message;
            assert!(error.contains("moved"), "{error}");
        };
        let toml = "[p.a]\nbase_url = \"https://a\"\nkey = \"x\"\n\
                    api_key = \"sk-test-0000a1b2\"\n";
        let shown = mask_text(toml);
        // One that is shown as it is, another section, a second one, a comment.
        refused(shown.replace("api_key", "note"), toml);
        refused(shown.replace("[p.a]", "[p.b]"), toml);
        refused(format!("{shown}{}", shown.replace("[p.a]", "[p.b]")), toml);
        refused(format!("{shown}# was {}\n", mask("sk-test-0000a1b2")), toml);
        // Around it, all may change.
        assert_eq!(
            unmask_text(&shown.replace("https://a", "https://b"), toml).unwrap(),
            toml.replace("https://a", "https://b")
        );

        let json = r#"{"env":{"MY_API_KEY":"sk-test-0000a1b2","MY_MODEL":"m"}, }"#;
        let shown = mask_text(json);
        refused(shown.replace("MY_API_KEY", "MY_API_URL"), json);
        refused(shown.replace("MY_API_KEY", "MY_TOKEN"), json);
        assert_eq!(unmask_text(&shown, json).unwrap(), json);

        // The entries of a list have no names: one may go.
        let yaml = "custom:\n  - api_key: sk-test-0000a1b2\n  - api_key: sk-test-0000c3d4\n";
        let shown = mask_text(yaml).replace(
            &format!("  - api_key: {}\n", mask("sk-test-0000a1b2")),
            "",
        );
        assert_eq!(
            unmask_text(&shown, yaml).unwrap(),
            "custom:\n  - api_key: sk-test-0000c3d4\n"
        );
        refused(shown.replace("custom:", "other:"), yaml);

        // A text that doesn't read is still not to show the key.
        let broken = "api_key = \"sk-test-0000a1b2\"\n[";
        refused(mask_text(broken).replace("api_key", "note"), broken);
        assert_eq!(unmask_text(&mask_text(broken), broken).unwrap(), broken);
    }

    #[test]
    fn a_secret_is_found_by_its_mask_only_when_no_other_looks_like_it() {
        let shown = mask("sk-test-0000a1b2");
        let kept = env(&[
            ("MY_API_KEY", "sk-test-0000a1b2"),
            ("MY_API_URL", "https://gw/a1b2"),
        ]);
        let file = r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"sk-test-0000a1b2"}}"#.to_owned();
        let found = |masked: &str, env: &BTreeMap<String, String>, texts: &[String]| {
            secret_shown_as(masked, env, texts)
        };
        let none = BTreeMap::new();
        // In both places, the same one.
        assert_eq!(
            found(&shown, &kept, std::slice::from_ref(&file)).as_deref(),
            Some("sk-test-0000a1b2")
        );
        assert_eq!(
            found(&shown, &none, std::slice::from_ref(&file)).as_deref(),
            Some("sk-test-0000a1b2")
        );
        let another = r#"api_key = "sk-other-000a1b2""#.to_owned();
        assert_eq!(found(&shown, &none, &[file, another]), None);
        assert_eq!(found(&mask("sk-test-0000ffff"), &kept, &[]), None);
        assert_eq!(found("sk-test-0000a1b2", &kept, &[]), None);
        assert_eq!(found("", &kept, &[]), None);
    }
}
