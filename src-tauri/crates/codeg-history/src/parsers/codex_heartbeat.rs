//! The heartbeat block a Codex App automation ends its answer with, dropped
//! the way codex-acp drops it.
//!
//! An automation run tells the Codex App whether to notify the user by ending
//! its answer with
//!
//! ```text
//! <heartbeat>
//! <automation_id>daily-work-monitor</automation_id>
//! <decision>NOTIFY</decision>
//! <message>Nothing needs your attention.</message>
//! </heartbeat>
//! ```
//!
//! Codex writes it as ordinary answer text and only the (closed) Codex App
//! hides it. codex-acp 2.14.0 (#858) drops a complete block at the very end of
//! an agent message, live and on replay, so a reloaded thread moved from the
//! Codex App showed it raw where the live turn did not.
//!
//! [`strip_heartbeat_block`] is the adapter's `stripHeartbeatBlock`
//! (`src/agent-message-text/CodexHeartbeat.ts`, 2.14.1) for a whole message:
//! the same grammar (whitespace between the tags, an `automation_id` of
//! letters, digits, `_` and `-`, a decision of exactly `NOTIFY` or
//! `DONT_NOTIFY`, an optional message), the same 4096-unit cap counted in
//! UTF-16 code units as JavaScript counts, and only a block followed by
//! nothing but whitespace. Anything else stays as written.

use std::borrow::Cow;

const OPEN: &str = "<heartbeat>";
/// A longer block is not a heartbeat.
const MAX_BLOCK_LENGTH: usize = 4096;
const DECISIONS: [&str; 2] = ["NOTIFY", "DONT_NOTIFY"];

/// How a parse step ended other than at the index after it.
enum Stop {
    /// The text cannot be a block here.
    Mismatch,
    /// The text ran out while it still could be one.
    Partial,
}

/// `text` without a heartbeat block at its very end (and the whitespace after
/// it), or `text` itself when it has none.
pub(crate) fn strip_heartbeat_block(text: &str) -> Cow<'_, str> {
    if !text.contains(OPEN) {
        return Cow::Borrowed(text);
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let (shown, held) = units.split_at(held_start(&units));
    if is_trailing_block(held) {
        Cow::Owned(String::from_utf16_lossy(shown))
    } else {
        Cow::Borrowed(text)
    }
}

/// The same over a message that arrives in deltas: the adapter's
/// `HeartbeatBlockStream`.
#[derive(Debug, Clone, Default)]
pub(super) struct HeartbeatStream {
    /// Text that is, or may still become, a block at the end.
    pending: Vec<u16>,
}

impl HeartbeatStream {
    /// What can be shown now that `delta` came.
    pub(super) fn push(&mut self, delta: &str) -> String {
        let mut text = std::mem::take(&mut self.pending);
        text.extend(delta.encode_utf16());
        let held = held_start(&text);
        self.pending = text.split_off(held);
        String::from_utf16_lossy(&text)
    }

    /// The text held back, once the message is complete: nothing if it is a
    /// block.
    pub(super) fn flush(&mut self) -> String {
        let rest = std::mem::take(&mut self.pending);
        if is_trailing_block(&rest) {
            String::new()
        } else {
            String::from_utf16_lossy(&rest)
        }
    }
}

/// Where the text to hold back starts: a block at the very end, whole or cut
/// off, or an opening tag cut off by the end.
fn held_start(units: &[u16]) -> usize {
    let open: Vec<u16> = OPEN.encode_utf16().collect();
    let mut from = 0;
    while let Some(start) = find(units, &open, from) {
        match parse_block(units, start) {
            Err(Stop::Partial) => return start,
            Ok(end) if is_blank(&units[end..]) => return start,
            _ => from = start + 1,
        }
    }
    let tail = units.len().saturating_sub(open.len() - 1).max(from);
    (tail..units.len())
        .find(|&start| open.starts_with(&units[start..]))
        .unwrap_or(units.len())
}

/// Whether `units` is a whole block, and nothing but whitespace after it.
fn is_trailing_block(units: &[u16]) -> bool {
    parse_block(units, 0).is_ok_and(|end| is_blank(&units[end..]))
}

fn find(units: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    (from..=units.len().checked_sub(needle.len())?).find(|&i| units[i..].starts_with(needle))
}

/// JavaScript's `trim() === ""`: whitespace and line terminators only. Rust's
/// `White_Space` set is the same but for U+0085 (not JS whitespace) and
/// U+FEFF (JS whitespace).
fn is_blank(units: &[u16]) -> bool {
    char::decode_utf16(units.iter().copied())
        .all(|c| c.is_ok_and(|c| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'))
}

/// The index after a block starting at `start`.
fn parse_block(units: &[u16], start: usize) -> Result<usize, Stop> {
    let limit = units.len().min(start + MAX_BLOCK_LENGTH);
    match parse_block_until(units, start, limit) {
        // Reaching the cap, not the end of the text: the block is too long.
        Err(Stop::Partial) if limit < units.len() => Err(Stop::Mismatch),
        other => other,
    }
}

fn parse_block_until(units: &[u16], start: usize, limit: usize) -> Result<usize, Stop> {
    let at = |i: usize| units.get(i).copied();
    let mut index = literal(units, start, limit, OPEN)?;

    // `<automation_id>`: a non-empty id of letters, digits, `_` and `-`.
    index = literal(
        units,
        skip_spaces(units, index, limit),
        limit,
        "<automation_id>",
    )?;
    let id_start = index;
    while index < limit && at(index).is_some_and(is_id_unit) {
        index += 1;
    }
    if index == limit {
        return Err(Stop::Partial);
    }
    if index == id_start {
        return Err(Stop::Mismatch);
    }
    index = literal(units, index, limit, "</automation_id>")?;

    // `<decision>`: exactly `NOTIFY` or `DONT_NOTIFY`.
    index = literal(units, skip_spaces(units, index, limit), limit, "<decision>")?;
    let decision_start = index;
    while index < limit && at(index) != Some(u16::from(b'<')) {
        index += 1;
    }
    let decision = String::from_utf16_lossy(&units[decision_start..index]);
    if index == limit {
        return if DECISIONS.iter().any(|value| value.starts_with(&decision)) {
            Err(Stop::Partial)
        } else {
            Err(Stop::Mismatch)
        };
    }
    if !DECISIONS.contains(&decision.as_str()) {
        return Err(Stop::Mismatch);
    }
    index = literal(units, index, limit, "</decision>")?;

    // An optional `<message>` with any text, then the closing tag.
    index = skip_spaces(units, index, limit);
    if index == limit {
        return Err(Stop::Partial);
    }
    // `</` starts the closing tag; any other tag must be the message.
    if at(index + 1) != Some(u16::from(b'/')) {
        index = literal(units, index, limit, "<message>")?;
        let close: Vec<u16> = "</message>".encode_utf16().collect();
        match find(units, &close, index) {
            Some(at_close) if at_close + close.len() <= limit => {
                index = skip_spaces(units, at_close + close.len(), limit);
            }
            // No closing `</message>` yet, or not within the cap.
            _ => return Err(Stop::Partial),
        }
    }
    literal(units, index, limit, "</heartbeat>")
}

/// Matches `value` at `index`: the index after it.
fn literal(units: &[u16], mut index: usize, limit: usize, value: &str) -> Result<usize, Stop> {
    for unit in value.encode_utf16() {
        if index == limit {
            return Err(Stop::Partial);
        }
        if units.get(index) != Some(&unit) {
            return Err(Stop::Mismatch);
        }
        index += 1;
    }
    Ok(index)
}

fn skip_spaces(units: &[u16], mut index: usize, limit: usize) -> usize {
    while index < limit
        && units
            .get(index)
            .is_some_and(|u| matches!(*u, 0x20 | 0x09 | 0x0d | 0x0a))
    {
        index += 1;
    }
    index
}

fn is_id_unit(unit: u16) -> bool {
    u8::try_from(unit).is_ok_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::strip_heartbeat_block;

    const BLOCK: &str = "<heartbeat>\n<automation_id>daily-work-monitor</automation_id>\n\
        <decision>NOTIFY</decision>\n<message>Nothing needs your attention.</message>\n</heartbeat>";

    fn strip(text: &str) -> String {
        strip_heartbeat_block(text).into_owned()
    }

    /// Each expectation here and below is what the adapter's own
    /// `stripHeartbeatBlock` (2.14.1, run under Node 24) returns for the same
    /// input.
    #[test]
    fn drops_only_a_complete_trailing_block() {
        let answer = "All checks passed.\n\n";
        assert_eq!(strip(&format!("{answer}{BLOCK}")), answer);
        // Trailing whitespace after the block goes with it.
        assert_eq!(strip(&format!("{answer}{BLOCK}\n  \n")), answer);
        // A message that is only a block is left empty.
        assert_eq!(strip(BLOCK), "");
        // Without a message, and with no whitespace between the tags.
        let bare = "<heartbeat><automation_id>a_1</automation_id><decision>DONT_NOTIFY</decision></heartbeat>";
        assert_eq!(strip(&format!("ok{bare}")), "ok");
        // Unchanged: text after the block, an unknown decision, an empty or
        // invalid id, an unclosed block, a cut-off tag, no block at all.
        for kept in [
            format!("{BLOCK}\nmore text"),
            "x<heartbeat><automation_id>a</automation_id><decision>MAYBE</decision></heartbeat>"
                .to_string(),
            "x<heartbeat><automation_id></automation_id><decision>NOTIFY</decision></heartbeat>"
                .to_string(),
            "x<heartbeat><automation_id>a b</automation_id><decision>NOTIFY</decision></heartbeat>"
                .to_string(),
            "x<heartbeat><automation_id>a</automation_id><decision>NOTIFY</decision><message>m"
                .to_string(),
            "x<heartbeat><automation_id>a</automation_id><decision>NOT".to_string(),
            "answer <heartb".to_string(),
            // U+0085 is not whitespace to JavaScript's `trim()`.
            format!("ok{BLOCK}\u{85}"),
            "plain answer".to_string(),
        ] {
            assert_eq!(strip(&kept), kept);
        }
    }

    /// An earlier block that is not the end of the message does not stop a
    /// later one from being dropped.
    #[test]
    fn a_later_trailing_block_is_still_dropped() {
        let text = format!("quote: {BLOCK} then\n{BLOCK}");
        assert_eq!(strip(&text), format!("quote: {BLOCK} then\n"));
    }

    /// The cap is 4096 UTF-16 units from the opening tag, as the adapter
    /// counts them: a longer block stays.
    #[test]
    fn a_block_past_the_cap_stays() {
        let long = |n: usize| {
            format!(
                "<heartbeat><automation_id>a</automation_id><decision>NOTIFY</decision>\
                 <message>{}</message></heartbeat>",
                "é".repeat(n)
            )
        };
        let fixed = long(0).encode_utf16().count();
        let fits = long(4096 - fixed);
        assert_eq!(fits.encode_utf16().count(), 4096);
        assert_eq!(strip(&format!("x{fits}")), "x");
        let over = long(4097 - fixed);
        assert_eq!(strip(&format!("x{over}")), format!("x{over}"));
    }
}
