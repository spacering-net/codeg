//! The version numbers the catalog writes and readiness compares.

use std::cmp::Ordering;

/// `major.minor.patch`, with an optional `-pre` part, compared the way
/// semver orders them. Build metadata after `+` must be well formed and is
/// then ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    /// The pre-release identifiers; empty for a release.
    pre: Vec<String>,
}

impl Version {
    /// `None` unless `text` is exactly such a version: no `v` prefix, no
    /// leading zeros, nothing around it.
    pub fn parse(text: &str) -> Option<Self> {
        let text = match text.split_once('+') {
            Some((version, build)) => {
                if !build.split('.').all(is_identifier) {
                    return None;
                }
                version
            }
            None => text,
        };
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (text, None),
        };
        let mut numbers = core.split('.').map(parse_number);
        let major = numbers.next()??;
        let minor = numbers.next()??;
        let patch = numbers.next()??;
        if numbers.next().is_some() {
            return None;
        }
        let pre = match pre {
            None => Vec::new(),
            Some(pre) => pre
                .split('.')
                .map(|id| is_pre_identifier(id).then(|| id.to_owned()))
                .collect::<Option<Vec<_>>>()?,
        };
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => cmp_pre(&self.pre, &other.pre),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_number(part: &str) -> Option<u64> {
    if !is_canonical_number(part) {
        return None;
    }
    part.parse().ok()
}

fn is_canonical_number(part: &str) -> bool {
    !part.is_empty()
        && part.bytes().all(|b| b.is_ascii_digit())
        && (part == "0" || !part.starts_with('0'))
}

/// A semver identifier: non-empty, `[0-9A-Za-z-]` only.
fn is_identifier(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A pre-release identifier also has no leading zero when it is a number.
fn is_pre_identifier(id: &str) -> bool {
    is_identifier(id) && (!id.bytes().all(|b| b.is_ascii_digit()) || is_canonical_number(id))
}

/// Identifier by identifier: numbers numerically and below words, words in
/// ASCII order; a shorter list that is a prefix of the other comes first.
fn cmp_pre(a: &[String], b: &[String]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let order = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(m), Ok(n)) => m.cmp(&n),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => x.cmp(y),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    a.len().cmp(&b.len())
}
