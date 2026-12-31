//! What agents are called.

use unicode_normalization::UnicodeNormalization;

/// Most of a name, in characters.
const MAX_CHARS: usize = 32;

/// How an agent calls the one that started it.
pub const PARENT: &str = "parent";
const USER: &str = "user";

/// Why `name` can't be one, for the agent that chose it.
pub fn refusal(name: &str) -> Option<String> {
    let chars = name.chars().count();
    let known = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    if chars == 0 || chars > MAX_CHARS || !name.chars().all(known) {
        return Some(format!(
            "`name` must be 1 to {MAX_CHARS} letters, digits, `-` or `_`, e.g. 'api-review'."
        ));
    }
    let key = key_of(name);
    (key == PARENT || key == USER).then(|| format!("`{name}` is reserved: choose another name."))
}

/// What names are compared by: `Review`, `review` and `ｒｅｖｉｅｗ` are one.
pub fn key_of(name: &str) -> String {
    name.trim().nfkc().collect::<String>().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_a_word_in_any_language() {
        for name in ["ui", "api-review", "评审_2", "é"] {
            assert_eq!(refusal(name), None, "{name}");
        }
        let long = "x".repeat(33);
        for name in ["", "a b", "a/b", "a`b", long.as_str(), "Parent", "USER"] {
            assert!(refusal(name).is_some(), "{name}");
        }
    }

    #[test]
    fn names_that_read_the_same_are_the_same() {
        assert_eq!(key_of("Review"), key_of("review"));
        assert_eq!(key_of("ｒｅｖｉｅｗ"), key_of("review"));
        assert_eq!(key_of("e\u{301}"), key_of("\u{e9}"));
        assert_ne!(key_of("review-1"), key_of("review-2"));
    }
}
