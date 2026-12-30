//! codex driver: `suggestions`.
//!
//! The predicted next prompt. Codex offers none by itself, so once a turn the
//! user sent has ended well, and nothing else is asked of them, the driver
//! asks for one (when that turn left sub-agents at work, after the turn Codex
//! starts for their results): `thread/sample`, one answer on a copy of the thread, which
//! has nothing of it afterwards. It goes out as the `session.patch`
//! `prompt_suggestion` (the composer's gray text), unless the thread went on
//! meanwhile. Best effort: a refusal, a failed request and an answer that is
//! no single line only mean that none is offered. The user can turn it off
//! ([`SUGGESTIONS_VAR`]).

use std::time::Duration;

use codeg_protocol::agent::ResolvedLaunch;

use super::types::ThreadSampleParams;

/// The user's switch: `false` in the environment of a launch, and Codex is
/// never asked. A variable of codex-acp's, the adapter Codex ran through
/// before, so what was set for that one still holds; Codex doesn't read it.
pub const SUGGESTIONS_VAR: &str = "CODEX_ACP_PROMPT_SUGGESTIONS";

/// How long the answer may take. Codex gives up on it after 30 s itself.
pub const SAMPLE_WAIT: Duration = Duration::from_secs(45);
/// A longer line is no message the user would have typed.
const MAX_CHARS: usize = 200;
/// The answer when there is nothing to offer.
const NOTHING: &str = "NONE";
const INSTRUCTION: &str = "Write the message the user is most likely to send you next in this \
    conversation, exactly as they would type it: one short line of at most 20 words, in the \
    language they write in, without quotes, a label or an explanation. Use no tools and don't go \
    on with the task. If nothing is likely to come next, answer NONE.";

/// Whether the user leaves suggestions on for `launch` ([`SUGGESTIONS_VAR`]).
pub fn turned_on(launch: &ResolvedLaunch) -> bool {
    turned_on_with(launch, std::env::var(SUGGESTIONS_VAR).ok())
}

/// [`turned_on`], with what Codeg's own environment has for the variable.
fn turned_on_with(launch: &ResolvedLaunch, inherited: Option<String>) -> bool {
    let removed = launch.env_remove.iter().any(|name| name == SUGGESTIONS_VAR);
    let inherited = inherited.filter(|_| !removed);
    let value = launch.env_set.get(SUGGESTIONS_VAR).cloned().or(inherited);
    !value.is_some_and(|value| value.trim().eq_ignore_ascii_case("false"))
}

/// Which turn to ask after, and which answers still count.
#[derive(Debug, Default)]
pub struct Suggestions {
    /// Somebody types into the session
    /// ([`OpenSession::suggest_prompts`](crate::driver::OpenSession::suggest_prompts)),
    /// and the user has them on ([`turned_on`]).
    pub wanted: bool,
    /// The turn that just ended, until Codex is asked.
    ended: Option<String>,
    /// The user's last turn left work to come back to: sub-agents, or a
    /// command that has ended since.
    waits: bool,
    /// How often the thread went on: an answer from before that is late.
    round: u64,
    /// One was offered since.
    offered: bool,
}

impl Suggestions {
    /// The turn `native` ended well, one the user sent or not: Codex is to be
    /// asked once that is delivered, unless sub-agents are still at work.
    pub fn turn_ended(&mut self, native: &str, sent: bool, at_work: bool) {
        let asks = sent || self.waits;
        self.waits = asks && at_work;
        if self.wanted && asks && !at_work {
            self.ended = Some(native.to_owned());
        }
    }

    /// The thread goes on, or goes back. Whether what was offered has to be
    /// taken back.
    pub fn went_on(&mut self) -> bool {
        self.ended = None;
        self.round += 1;
        std::mem::take(&mut self.offered)
    }

    /// The agent is about to go on by itself with the user's work: the turn
    /// that starts is asked after like theirs.
    pub fn goes_on(&mut self) {
        self.waits = true;
    }

    /// The turn to ask after now, and the round its answer counts in.
    pub fn take(&mut self) -> Option<(String, u64)> {
        Some((self.ended.take()?, self.round))
    }

    /// Whether an answer asked for in `round` still counts: it is offered.
    pub fn offer(&mut self, round: u64) -> bool {
        self.offered |= self.round == round;
        self.round == round
    }
}

/// The question about the next message of `thread`, whose latest turn is
/// `native`.
pub fn question(thread: String, native: String) -> ThreadSampleParams {
    ThreadSampleParams {
        thread_id: thread,
        expected_turn_id: native,
        prompt: INSTRUCTION.to_owned(),
        effort: Some("low".to_owned()),
        disable_mcp: true,
    }
}

/// What Codex answered, as the composer shows it: a single line, without
/// quotes around it.
pub fn suggestion_of(answer: &str) -> Option<String> {
    let mut lines = answer.lines().map(str::trim).filter(|line| !line.is_empty());
    let line = lines.next()?;
    if lines.next().is_some() {
        return None;
    }
    let line = [('"', '"'), ('“', '”'), ('「', '」'), ('`', '`')]
        .into_iter()
        .find_map(|(open, close)| line.strip_prefix(open)?.strip_suffix(close))
        .unwrap_or(line)
        .trim();
    let nothing = line.trim_end_matches('.').eq_ignore_ascii_case(NOTHING);
    let says_something = line.chars().any(char::is_alphanumeric);
    (says_something && !nothing && line.chars().count() <= MAX_CHARS).then(|| line.to_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use codeg_protocol::models::agent::AgentType;

    use super::*;

    #[test]
    fn only_false_turns_them_off() {
        let mut launch = ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Codex),
            program: PathBuf::from("codex"),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::new(),
            credential_binding: CredentialBinding::new("codex:suggestions"),
            provider_binding: None,
        };
        let inherits = |value: &str| Some(value.to_owned());
        assert!(turned_on_with(&launch, None));
        assert!(!turned_on_with(&launch, inherits("false")));

        // The agent's own settings go before what Codeg was started with.
        for (value, on) in [("false", false), (" False ", false), ("true", true), ("", true)] {
            launch.env_set.insert(SUGGESTIONS_VAR.to_owned(), value.to_owned());
            assert_eq!(turned_on_with(&launch, None), on, "{value:?}");
        }
        launch.env_set.insert(SUGGESTIONS_VAR.to_owned(), "true".to_owned());
        assert!(turned_on_with(&launch, inherits("false")));

        launch.env_set.clear();
        launch.env_remove.push(SUGGESTIONS_VAR.to_owned());
        assert!(turned_on_with(&launch, inherits("false")));
    }

    #[test]
    fn a_suggestion_is_one_line_the_user_would_type() {
        let offered = |answer: &str| suggestion_of(answer);
        assert_eq!(offered("Run the tests\n").as_deref(), Some("Run the tests"));
        assert_eq!(offered("“把测试也跑一下”").as_deref(), Some("把测试也跑一下"));
        assert_eq!(offered("\"\"Yes\" is right\"").as_deref(), Some("\"Yes\" is right"));
        for nothing in ["", " \n", "NONE", "None.", "\"NONE\"", "…", "-", "\""] {
            assert_eq!(offered(nothing), None, "{nothing:?}");
        }
        assert_eq!(offered("I'll run them.\n\nAll 12 pass."), None);
        assert_eq!(offered(&"go on ".repeat(40)), None);
    }

    #[test]
    fn only_a_turn_nothing_followed_is_asked_after() {
        let mut suggestions = Suggestions::default();
        suggestions.turn_ended("t1", true, false);
        assert_eq!(suggestions.take(), None, "nobody types into it");

        suggestions.wanted = true;
        suggestions.turn_ended("t2", true, false);
        let (native, round) = suggestions.take().expect("asked");
        assert_eq!(native, "t2");
        assert_eq!(suggestions.take(), None, "once");
        assert!(suggestions.offer(round));
        assert!(suggestions.went_on(), "taken back");
        assert!(!suggestions.offer(round));
        assert!(!suggestions.went_on());

        suggestions.turn_ended("t3", true, false);
        suggestions.went_on();
        assert_eq!(suggestions.take(), None);
    }

    #[test]
    fn sub_agents_at_work_are_waited_for() {
        let mut suggestions = Suggestions {
            wanted: true,
            ..Suggestions::default()
        };
        suggestions.turn_ended("own", false, false);
        assert_eq!(suggestions.take(), None, "nobody sent it");

        suggestions.turn_ended("t1", true, true);
        assert_eq!(suggestions.take(), None);
        // One of two came back.
        suggestions.went_on();
        suggestions.turn_ended("woken", false, true);
        assert_eq!(suggestions.take(), None);
        suggestions.went_on();
        suggestions.turn_ended("woken again", false, false);
        assert_eq!(suggestions.take().expect("asked").0, "woken again");
        suggestions.turn_ended("own", false, false);
        assert_eq!(suggestions.take(), None, "once");

        // A command the user's turn left running has ended.
        suggestions.goes_on();
        suggestions.went_on();
        suggestions.turn_ended("told", false, false);
        assert_eq!(suggestions.take().expect("asked").0, "told");
    }
}
