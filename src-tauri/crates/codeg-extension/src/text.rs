//! Text an extension supplies in several languages.
//!
//! A manifest writes every user-visible string as `{locale: text}`:
//!
//! ```json
//! { "en": "Linear board", "zh-CN": "Linear 看板" }
//! ```
//!
//! [`LocalizedText`] keeps the entries in the order the author wrote them,
//! because the last fallback is "the first one" (plan §3.2): the current
//! language, else `en`, else the first entry.

use std::borrow::Cow;
use std::fmt;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The locales Codeg's own interface ships, in the spelling manifests use
/// (the BCP 47 form next-intl uses: `zh-CN`, not the settings value `zh_cn`).
pub const APP_LOCALES: [&str; 11] = [
    "en", "zh-CN", "zh-TW", "ja", "ko", "es", "de", "fr", "pt", "ar", "ru",
];

/// The locale tried when the current one has no entry.
pub const FALLBACK_LOCALE: &str = "en";

/// Longest locale tag accepted as a key, in bytes.
const MAX_LOCALE_TAG_LEN: usize = 35;

/// Why a `{locale: text}` map is not a valid [`LocalizedText`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TextError {
    /// The map has no entries, so there is nothing to show.
    #[error("localized text needs at least one locale")]
    Empty,
    /// A key is not shaped like a locale tag (`en`, `zh-CN`, `pt-BR`).
    #[error("invalid locale tag {0:?}")]
    InvalidLocale(String),
    /// Two keys name the same locale (`zh-CN` and `zh_cn` count as the same).
    #[error("locale {0:?} appears more than once")]
    DuplicateLocale(String),
}

/// User-visible text in one or more languages.
///
/// Never empty: there is always something to show, so
/// [`LocalizedText::resolve`] returns text, not an option. Keys are locale
/// tags (a 2–3 letter language, then optional `-` or `_` separated subtags);
/// comparison ignores ASCII case and treats `_` as `-`, so the settings value
/// `zh_cn` finds the manifest key `zh-CN`. Entries keep the author's order and
/// serialize in it.
///
/// Which tags a manifest may use is the manifest validator's rule; this type
/// only requires them to be well-formed and distinct.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalizedText(Vec<(String, String)>);

impl LocalizedText {
    /// Builds the text from `(locale, text)` pairs, keeping their order.
    pub fn new<I, K, V>(entries: I) -> Result<Self, TextError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let mut out: Vec<(String, String)> = Vec::new();
        for (locale, text) in entries {
            let locale: String = locale.into();
            if !is_locale_tag(&locale) {
                return Err(TextError::InvalidLocale(locale));
            }
            if out.iter().any(|(seen, _)| locale_eq(seen, &locale)) {
                return Err(TextError::DuplicateLocale(locale));
            }
            out.push((locale, text.into()));
        }
        if out.is_empty() {
            return Err(TextError::Empty);
        }
        Ok(Self(out))
    }

    /// English-only text.
    pub fn en(text: impl Into<String>) -> Self {
        Self(vec![(FALLBACK_LOCALE.to_owned(), text.into())])
    }

    /// The text to show for `locale`: that locale's entry, else the `en`
    /// entry, else the first entry.
    pub fn resolve(&self, locale: &str) -> &str {
        if let Some(text) = self.get(locale) {
            return text;
        }
        if let Some(text) = self.get(FALLBACK_LOCALE) {
            return text;
        }
        match self.0.first() {
            Some((_, text)) => text.as_str(),
            // Unreachable: construction rejects an empty map.
            None => "",
        }
    }

    /// The entry for exactly `locale` (ignoring ASCII case and `_` vs `-`),
    /// without fallback.
    pub fn get(&self, locale: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| locale_eq(key, locale))
            .map(|(_, text)| text.as_str())
    }

    /// `(locale, text)` pairs in the author's order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.0
            .iter()
            .map(|(locale, text)| (locale.as_str(), text.as_str()))
    }

    /// The locale tags in the author's order.
    pub fn locales(&self) -> impl Iterator<Item = &str> + '_ {
        self.0.iter().map(|(locale, _)| locale.as_str())
    }

    /// How many locales have an entry (at least one).
    pub fn locale_count(&self) -> usize {
        self.0.len()
    }
}

/// Whether `tag` is shaped like a locale tag: a language of 2–3 ASCII letters,
/// then any number of subtags of 1–8 ASCII letters or digits, separated by `-`
/// or `_`.
pub fn is_locale_tag(tag: &str) -> bool {
    if tag.is_empty() || tag.len() > MAX_LOCALE_TAG_LEN {
        return false;
    }
    let mut subtags = tag.split(['-', '_']);
    let Some(language) = subtags.next() else {
        return false;
    };
    if !(2..=3).contains(&language.len()) || !language.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    subtags.all(|subtag| {
        (1..=8).contains(&subtag.len()) && subtag.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// Whether two locale tags name the same locale: equal ignoring ASCII case,
/// with `_` and `-` interchangeable.
pub fn locale_eq(a: &str, b: &str) -> bool {
    fn fold(byte: u8) -> u8 {
        if byte == b'_' {
            b'-'
        } else {
            byte.to_ascii_lowercase()
        }
    }
    a.len() == b.len() && a.bytes().zip(b.bytes()).all(|(x, y)| fold(x) == fold(y))
}

impl Serialize for LocalizedText {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.iter().map(|(locale, text)| (locale, text)))
    }
}

impl<'de> Deserialize<'de> for LocalizedText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextVisitor;

        impl<'de> Visitor<'de> for TextVisitor {
            type Value = LocalizedText;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object mapping locale tags to text")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries: Vec<(String, String)> = Vec::new();
                while let Some(entry) = map.next_entry::<String, String>()? {
                    entries.push(entry);
                }
                LocalizedText::new(entries).map_err(serde::de::Error::custom)
            }
        }

        deserializer.deserialize_map(TextVisitor)
    }
}

impl JsonSchema for LocalizedText {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("LocalizedText")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::LocalizedText"))
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "object",
            "minProperties": 1,
            "additionalProperties": { "type": "string" },
            "propertyNames": { "pattern": "^[A-Za-z]{2,3}(?:[-_][A-Za-z0-9]{1,8})*$" },
            "description": "Text by locale, e.g. {\"en\": \"Board\", \"zh-CN\": \"看板\"}. Shown in the current language, else `en`, else the first entry."
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(entries: &[(&str, &str)]) -> LocalizedText {
        LocalizedText::new(entries.iter().copied()).expect("valid localized text")
    }

    #[test]
    fn text_resolve_prefers_the_current_locale() {
        let title = text(&[("en", "Board"), ("zh-CN", "看板"), ("ja", "ボード")]);
        assert_eq!(title.resolve("zh-CN"), "看板");
        assert_eq!(title.resolve("ja"), "ボード");
        assert_eq!(title.resolve("en"), "Board");
    }

    #[test]
    fn text_resolve_accepts_the_settings_spelling_of_a_locale() {
        let title = text(&[("en", "Board"), ("zh-CN", "看板")]);
        assert_eq!(title.resolve("zh_cn"), "看板");
        assert_eq!(title.resolve("ZH-cn"), "看板");
        assert_eq!(title.get("zh_CN"), Some("看板"));
    }

    #[test]
    fn text_resolve_falls_back_to_en_then_to_the_first_entry() {
        let with_en = text(&[("ja", "ボード"), ("en", "Board")]);
        assert_eq!(with_en.resolve("fr"), "Board");

        let without_en = text(&[("ja", "ボード"), ("de", "Tafel")]);
        assert_eq!(without_en.resolve("fr"), "ボード");
        assert_eq!(without_en.get("fr"), None);
        // A regional variant does not match the bare language.
        assert_eq!(without_en.resolve("de-AT"), "ボード");
    }

    #[test]
    fn text_keeps_the_authors_order_through_serde() {
        let wire = r#"{"zh-CN":"看板","en":"Board","ar":"لوحة"}"#;
        let parsed: LocalizedText = serde_json::from_str(wire).expect("deserialize");
        let locales: Vec<&str> = parsed.locales().collect();
        assert_eq!(locales, ["zh-CN", "en", "ar"]);
        assert_eq!(parsed.locale_count(), 3);
        assert_eq!(serde_json::to_string(&parsed).expect("serialize"), wire);
        let pairs: Vec<(&str, &str)> = parsed.iter().collect();
        assert_eq!(pairs[1], ("en", "Board"));
    }

    #[test]
    fn text_rejects_empty_malformed_and_duplicate_locales() {
        assert_eq!(
            LocalizedText::new(Vec::<(String, String)>::new()),
            Err(TextError::Empty)
        );
        assert!(serde_json::from_value::<LocalizedText>(json!({})).is_err());
        assert!(serde_json::from_value::<LocalizedText>(json!("Board")).is_err());
        assert!(serde_json::from_value::<LocalizedText>(json!({ "en": 1 })).is_err());

        for bad in [
            "", "e", "english", "en-", "-en", "en--US", "en US", "zh-汉", "e1",
        ] {
            assert_eq!(
                LocalizedText::new([(bad, "x")]),
                Err(TextError::InvalidLocale(bad.to_owned())),
                "{bad:?}"
            );
        }

        assert_eq!(
            LocalizedText::new([("zh-CN", "a"), ("zh_cn", "b")]),
            Err(TextError::DuplicateLocale("zh_cn".to_owned()))
        );
        assert!(serde_json::from_str::<LocalizedText>(r#"{"en":"a","EN":"b"}"#).is_err());
    }

    #[test]
    fn text_en_constructor_and_empty_strings() {
        let only_en = LocalizedText::en("Board");
        assert_eq!(only_en.resolve("ko"), "Board");
        assert_eq!(
            serde_json::to_value(&only_en).expect("serialize"),
            json!({ "en": "Board" })
        );
        // Empty text is this type's business only insofar as it is allowed;
        // whether a title may be empty is the manifest validator's rule.
        let blank = text(&[("en", "")]);
        assert_eq!(blank.resolve("en"), "");
    }

    #[test]
    fn text_locale_tags_and_app_locales_are_well_formed() {
        for locale in APP_LOCALES {
            assert!(is_locale_tag(locale), "{locale}");
        }
        assert!(APP_LOCALES.contains(&FALLBACK_LOCALE));
        assert!(is_locale_tag("pt-BR"));
        assert!(is_locale_tag("zh_Hant_TW"));
        assert!(is_locale_tag("fil"));
        assert!(!is_locale_tag(&"a".repeat(40)));
        assert!(locale_eq("zh-CN", "zh_cn"));
        assert!(!locale_eq("zh-CN", "zh-TW"));
        assert!(!locale_eq("en", "en-US"));
    }

    #[test]
    fn text_schema_is_a_non_empty_string_map() {
        let schema = schemars::schema_for!(LocalizedText);
        let value = schema.as_value();
        assert_eq!(value.pointer("/type"), Some(&json!("object")));
        assert_eq!(value.pointer("/minProperties"), Some(&json!(1)));
        assert_eq!(
            value.pointer("/additionalProperties/type"),
            Some(&json!("string"))
        );
    }
}
