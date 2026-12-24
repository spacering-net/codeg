//! What happens to text between the model and codeg. Spaces between words
//! and punctuation are the window's business, which sees the whole text.

/// The language to ask a model for: `wanted` if it knows it, with or without
/// a region (`zh-cn` → `zh`), else none, and the model decides. The engine
/// refuses to run on a language the model does not list.
pub fn pick_language(wanted: Option<&str>, known: &[String]) -> Option<String> {
    let wanted = wanted?.to_lowercase();
    let primary = wanted.split(['-', '_']).next().unwrap_or("");
    let mut known = known.iter();
    let exact = known.clone().find(|code| **code == wanted);
    exact
        .or_else(|| known.find(|code| *code == primary))
        .cloned()
}

/// Without `<|…|>` marks (language, emotion, event) and the space around.
/// The engine drops those a model declares as marks; this is for the rest.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<|") {
        let Some(len) = rest[start..].find("|>") else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = &rest[start + len + 2..];
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Append what was recognised next: directly after Chinese or Japanese,
/// after a space otherwise.
pub fn append(text: &mut String, next: &str) {
    let next = next.trim();
    let (Some(before), Some(after)) = (text.chars().last(), next.chars().next()) else {
        text.push_str(next);
        return;
    };
    if !before.is_whitespace() && !unspaced(before) && !unspaced(after) {
        text.push(' ');
    }
    text.push_str(next);
}

/// Scripts written without spaces, and their punctuation. Korean has spaces.
fn unspaced(c: char) -> bool {
    matches!(c,
        '\u{3000}'..='\u{30ff}'     // punctuation, kana
        | '\u{31f0}'..='\u{31ff}'   // more kana
        | '\u{3400}'..='\u{4dbf}'   // Han
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ff00}'..='\u{ff9f}'   // full-width forms, half-width kana
        | '\u{20000}'..='\u{3ffff}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_language_the_model_does_not_list_is_left_to_the_model() {
        let known: Vec<String> = ["zh", "en", "yue"].map(String::from).to_vec();
        let pick = |wanted| pick_language(wanted, &known);
        assert_eq!(pick(Some("zh")).as_deref(), Some("zh"));
        assert_eq!(pick(Some("zh-CN")).as_deref(), Some("zh"));
        assert_eq!(pick(Some("yue")).as_deref(), Some("yue"));
        assert_eq!(pick(Some("ar")), None);
        assert_eq!(pick(Some("")), None);
        assert_eq!(pick(None), None);
    }

    #[test]
    fn marks_are_dropped_and_other_brackets_stay() {
        assert_eq!(clean("<|zh|><|NEUTRAL|><|withitn|>你好。"), "你好。");
        assert_eq!(clean(" a <|x|>b "), "a b");
        assert_eq!(clean("if a <| b"), "if a <| b");
        assert_eq!(clean("a <b> c"), "a <b> c");
    }

    #[test]
    fn pieces_join_the_way_their_script_does() {
        let join = |pieces: &[&str]| {
            let mut text = String::new();
            pieces.iter().for_each(|piece| append(&mut text, piece));
            text
        };
        assert_eq!(join(&["你好。", "再见"]), "你好。再见");
        assert_eq!(join(&["こんにちは", "カナ"]), "こんにちはカナ");
        assert_eq!(join(&["Hello.", "Then this"]), "Hello. Then this");
        assert_eq!(
            join(&["안녕하세요.", "반갑습니다"]),
            "안녕하세요. 반갑습니다"
        );
        assert_eq!(join(&["重试五次", "Then"]), "重试五次Then");
        assert_eq!(join(&["", "a", "", " b"]), "a b");
    }
}
