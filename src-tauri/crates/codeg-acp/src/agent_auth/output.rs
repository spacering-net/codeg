//! What a sign-in command shows in its terminal: the page to open, and the
//! code to enter there. The page is offered as a button beside the terminal
//! and opened by the user alone; nothing found here is logged.

use regex::Regex;

/// What a link to sign in with has somewhere in it. Anything else a CLI prints
/// (its documentation, a new version) is left in the terminal.
const SIGN_IN_WORDS: &[&str] = &[
    "auth", "login", "log-in", "signin", "sign-in", "device", "activate", "verify", "sso",
];

/// Narrower than any terminal's, for one whose size isn't known.
const USUAL_COLS: usize = 80;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Shown {
    pub url: Option<String>,
    pub user_code: Option<String>,
}

/// The pattern of a kind's codes (`LoginCommand::code_pattern`), as something
/// that stands by itself.
pub(super) fn code_matcher(pattern: &str) -> Option<Regex> {
    Regex::new(&format!(r"(?:^|[^A-Za-z0-9-])({pattern})(?:$|[^A-Za-z0-9-])")).ok()
}

/// The last link to sign in with in `output`, and the last code: a command that
/// asked twice has shown the ones that count last. `cols`: the terminal's width.
pub(super) fn read(output: &str, cols: Option<u16>, code: Option<&Regex>) -> Shown {
    let (text, targets) = plain(output);
    let lines = unwrapped(&text, cols.map_or(USUAL_COLS, usize::from));
    let in_text = lines
        .iter()
        .flat_map(|line| line.split_whitespace())
        .filter_map(sign_in_link);
    // A link a terminal can click has its whole address, however its text is
    // cut; it is in the order of the text only among its own.
    let url = in_text
        .chain(targets.iter().filter_map(|target| sign_in_link(target)))
        .next_back();
    let user_code = code.and_then(|code| {
        lines
            .iter()
            .flat_map(|line| code.captures_iter(line))
            .last()
            .and_then(|found| found.get(1))
            .map(|found| found.as_str().to_owned())
    });
    Shown { url, user_code }
}

/// `output` without its control sequences, and the addresses of its
/// hyperlinks (OSC 8).
fn plain(output: &str) -> (String, Vec<String>) {
    let mut text = String::with_capacity(output.len());
    let mut targets = Vec::new();
    let mut chars = output.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                Some('[') => {
                    let end = chars.by_ref().find(|c| ('@'..='~').contains(c));
                    // The cursor goes somewhere else: what follows is no part
                    // of what was before.
                    if matches!(end, Some('A' | 'B' | 'E' | 'F' | 'H' | 'f')) {
                        text.push('\n');
                    }
                }
                Some(']') => {
                    let mut command = String::new();
                    while let Some(c) = chars.next() {
                        match c {
                            '\x07' => break,
                            '\x1b' => {
                                chars.next_if_eq(&'\\');
                                break;
                            }
                            c => command.push(c),
                        }
                    }
                    let target = command
                        .strip_prefix("8;")
                        .and_then(|rest| rest.split_once(';'))
                        .map(|(_, target)| target)
                        .filter(|target| !target.is_empty());
                    targets.extend(target.map(str::to_owned));
                }
                _ => {}
            },
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    text.push('\n');
                }
            }
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => text.push(c),
        }
    }
    (text, targets)
}

/// The lines of `text`, a link the command broke at the edge of the terminal
/// put together again.
fn unwrapped(text: &str, cols: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    // The line before runs to the edge, with a link at its end.
    let mut open = false;
    for line in text.lines() {
        let line = line.trim_end();
        let rest = line.trim_start();
        let reaches_edge = line.chars().count() + 2 >= cols;
        let goes_on = open && !rest.is_empty() && rest.chars().all(is_url_char);
        match lines.last_mut() {
            Some(before) if goes_on => {
                before.push_str(rest);
                open = reaches_edge;
            }
            _ => {
                open = reaches_edge
                    && line
                        .split_whitespace()
                        .last()
                        .is_some_and(|word| word.contains("https://"));
                lines.push(line.to_owned());
            }
        }
    }
    lines
}

fn is_url_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c)
}

/// The link in `word`, when it is one to sign in with.
fn sign_in_link(word: &str) -> Option<String> {
    let link = &word[word.find("https://")?..];
    let end = link.find(|c| !is_url_char(c)).unwrap_or(link.len());
    let link = link[..end].trim_end_matches(['.', ',', ';', ':', ')', ']', '\'', '!']);
    let host = url::Url::parse(link).ok()?.host_str()?.to_owned();
    let lower = link.to_ascii_lowercase();
    let signs_in = SIGN_IN_WORDS.iter().any(|word| lower.contains(word));
    let is_help = host.starts_with("docs.") || lower.contains("/docs/");
    (signs_in && !is_help).then(|| link.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url_in(output: &str, cols: u16) -> Option<String> {
        read(output, Some(cols), None).url
    }

    #[test]
    fn a_link_and_a_code_are_found_through_colours() {
        let code = code_matcher("[A-Z0-9]{4}-[A-Z0-9]{4}").unwrap();
        // GitHub Copilot's.
        let output = "\x1b[?25l\r\nTo authenticate, visit \x1b[36mhttps://github.com/login/device\x1b[39m \
                      and enter code \x1b[1mAB12-CD34\x1b[22m.\r\nWaiting for authorization...\r\n";
        let shown = read(output, Some(80), Some(&code));
        assert_eq!(shown.url.as_deref(), Some("https://github.com/login/device"));
        assert_eq!(shown.user_code.as_deref(), Some("AB12-CD34"));
        // Without a pattern no code is guessed.
        assert_eq!(read(output, Some(80), None).user_code, None);
        // Part of something longer isn't one.
        assert_eq!(read("id XAB12-CD34-9", Some(80), Some(&code)).user_code, None);
    }

    #[test]
    fn a_link_cut_at_the_edge_is_whole_again() {
        let link = format!("https://auth.example.com/oauth/authorize?state={}", "a1".repeat(60));
        for indent in ["", "  "] {
            let mut output = String::from("Open this link:\r\n\r\n");
            let mut rest = link.as_str();
            while !rest.is_empty() {
                let (line, more) = rest.split_at(rest.len().min(80 - indent.len()));
                output.push_str(&format!("{indent}{line}\r\n"));
                rest = more;
            }
            output.push_str("\r\nWaiting\r\n");
            assert_eq!(url_in(&output, 80).as_deref(), Some(link.as_str()), "{indent:?}");
        }
        // One that ends before the edge is over there.
        let short = "https://auth.example.com/device\r\nWaiting\r\n";
        assert_eq!(url_in(short, 80).as_deref(), Some("https://auth.example.com/device"));
    }

    #[test]
    fn a_hyperlink_has_its_whole_address() {
        let output = "\x1b]8;;https://example.com/login?a=1\x1b\\sign in here\x1b]8;;\x1b\\\r\n";
        assert_eq!(url_in(output, 40).as_deref(), Some("https://example.com/login?a=1"));
    }

    #[test]
    fn only_links_to_sign_in_with_count_and_the_last_one() {
        for output in [
            "New version: https://example.com/releases",
            "See https://docs.example.com/authentication",
            "Read https://example.com/docs/login first",
            "http://example.com/login",
            "no link at all",
        ] {
            assert_eq!(url_in(output, 80), None, "{output}");
        }
        let twice = "(https://a.example/login?n=1).\nexpired\n<https://a.example/login?n=2>\n";
        assert_eq!(url_in(twice, 80).as_deref(), Some("https://a.example/login?n=2"));
    }
}
