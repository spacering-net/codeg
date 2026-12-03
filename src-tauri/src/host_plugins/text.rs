use std::{collections::BTreeMap, sync::LazyLock};

use regex::Regex;

use super::common::valid_label;

static LOCALE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[a-z]{2,8}(?:-[A-Z][a-z]{3})?(?:-(?:[A-Z]{2}|[0-9]{3}))?\z")
        .expect("valid plugin locale pattern")
});

pub(super) type Translations = BTreeMap<String, String>;

pub(super) fn valid_locale(locale: &str) -> bool {
    LOCALE.is_match(locale)
}

pub(super) struct LocalizedText<'a> {
    fallback: &'a str,
    translations: &'a Translations,
}

impl<'a> LocalizedText<'a> {
    pub fn new(fallback: &'a str, translations: &'a Translations) -> Self {
        Self {
            fallback,
            translations,
        }
    }

    pub fn valid_label(&self) -> bool {
        self.is_valid(valid_label)
    }

    pub fn is_valid(&self, validate: impl Fn(&str) -> bool) -> bool {
        validate(self.fallback)
            && self
                .translations
                .iter()
                .all(|(locale, value)| valid_locale(locale) && validate(value))
    }
}
