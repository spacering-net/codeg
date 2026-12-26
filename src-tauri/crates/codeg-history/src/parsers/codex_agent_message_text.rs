//! What a Codex agent message shows: the text codex-acp sends for it.
//!
//! Two parts of an `agentMessage` are not meant for the reader as written: the
//! heartbeat block an automation ends its answer with is dropped
//! ([`super::codex_heartbeat`]), and a file citation becomes a Markdown link
//! ([`super::codex_file_citations`]), in this order. Plans and reasoning keep
//! their text.
//!
//! The Codex parser applies both to the messages of a rollout. The live driver
//! takes them from here: [`AgentMessageTextStream`] for the deltas and
//! [`render_agent_message_text`] for the completed message, the adapter's
//! `src/agent-message-text/AgentMessageText.ts` (2.17.0).

use super::codex_file_citations::{render_file_citations, FileCitationStream};
use super::codex_heartbeat::{strip_heartbeat_block, HeartbeatStream};

/// What a whole message shows, relative citations resolved against `cwd`.
pub fn render_agent_message_text(text: &str, cwd: &str) -> String {
    render_file_citations(&strip_heartbeat_block(text), cwd).into_owned()
}

/// What a message shows while it streams. Text that may still turn out to be
/// a heartbeat block or a citation waits until it is known to be one or not,
/// so what was shown is never taken back: every push extends a prefix of what
/// [`render_agent_message_text`] gives for the whole.
#[derive(Debug, Clone, Default)]
pub struct AgentMessageTextStream {
    heartbeat: HeartbeatStream,
    citations: FileCitationStream,
}

impl AgentMessageTextStream {
    /// What `delta` adds to the text shown.
    pub fn push(&mut self, delta: &str, cwd: &str) -> String {
        self.citations.push(&self.heartbeat.push(delta), cwd)
    }

    /// What the end of the message adds to it.
    pub fn flush(&mut self, cwd: &str) -> String {
        let mut rest = self.citations.push(&self.heartbeat.flush(), cwd);
        rest.push_str(&self.citations.flush());
        rest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CWD: &str = "/work";
    const CITATION: &str = ":codex-file-citation{path=\"/docs/a b.txt\" purpose=\"source\"}";
    const LINK: &str = "[/docs/a b.txt](</docs/a b.txt>)";
    const BLOCK: &str = "<heartbeat>\n<automation_id>daily</automation_id>\n\
        <decision>NOTIFY</decision>\n<message>Done.</message>\n</heartbeat>";

    /// What the reader sees after each delta, and at the end.
    fn streamed<'a>(deltas: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut stream = AgentMessageTextStream::default();
        let mut shown = String::new();
        let mut seen = Vec::new();
        for delta in deltas {
            shown.push_str(&stream.push(delta, CWD));
            seen.push(shown.clone());
        }
        shown.push_str(&stream.flush(CWD));
        seen.push(shown);
        seen
    }

    #[test]
    fn a_message_shows_links_and_no_heartbeat() {
        let text = format!("See {CITATION}.\n\n{BLOCK}\n");
        assert_eq!(
            render_agent_message_text(&text, CWD),
            format!("See {LINK}.\n\n")
        );
        assert_eq!(render_agent_message_text(BLOCK, CWD), "");
        assert_eq!(render_agent_message_text("plain", CWD), "plain");
    }

    /// Wherever the deltas split, the end is what the whole message gives, and
    /// nothing shown on the way is taken back.
    #[test]
    fn a_stream_never_shows_what_the_whole_does_not() {
        for text in [
            format!("See {CITATION}.\n\n{BLOCK}\n"),
            format!("Quoted {BLOCK} and é😀 `{CITATION}` then ::{CITATION}"),
            format!("In code ```\n{CITATION}\n``` and \\{CITATION} out {CITATION}`"),
            // Neither: cut off, or not of the form.
            "a :codex-file-citation{path=\"x\"".to_owned(),
            "a :codex-file-citation{purpose=\"x\"} :codex-file: <heart <heartbeat>x".to_owned(),
            "a <heartbeat><automation_id>daily</automation_id>".to_owned(),
            "a <heartb".to_owned(),
        ] {
            let whole = render_agent_message_text(&text, CWD);
            let chars: Vec<&str> = text
                .char_indices()
                .map(|(at, char)| &text[at..at + char.len_utf8()])
                .collect();
            let mut runs = vec![streamed(chars)];
            for (at, _) in text.char_indices() {
                let (head, tail) = text.split_at(at);
                runs.push(streamed([head, tail]));
            }
            for seen in runs {
                assert_eq!(seen.last(), Some(&whole), "{text:?}");
                for shown in seen {
                    assert!(whole.starts_with(&shown), "{shown:?} of {text:?}");
                }
            }
        }
    }
}
