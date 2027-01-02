//! The optional ACP client capabilities a custom agent's settings can turn on
//! or off.
//!
//! An agent holds back what the client does not claim on `initialize`, and what
//! that costs differs per agent: some fall back to something plainer, some
//! cancel their own question. Every capability here is one codeg can act on;
//! one it has no consumer for (`plan`, `subagents`, `elicitation.url`,
//! `auth.terminal`) is not, because the agent would then send something that
//! vanishes. `fs` and `terminal` have a switch of their own for every agent
//! (`host_tools_policy` in `codeg-acp`).

/// See the module docs. [`Self::key`] is the path under `clientCapabilities`,
/// and what is stored and sent to the settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientCapability {
    /// Questions as `elicitation/create` forms.
    FormQuestions,
    /// Advisories as `notice` updates instead of as text in the reply.
    Notices,
    /// Compactions as `compaction_update` instead of the agent's own signal.
    Compaction,
    /// The tokens of each model call as `token_usage` updates.
    TokenUsage,
    /// A suggested next message after each turn. Costs the agent a model call.
    PromptSuggestions,
    /// Session options of type `boolean`.
    BooleanOptions,
}

impl ClientCapability {
    /// In the order the settings page lists them.
    pub const ALL: [Self; 6] = [
        Self::FormQuestions,
        Self::Notices,
        Self::Compaction,
        Self::BooleanOptions,
        Self::TokenUsage,
        Self::PromptSuggestions,
    ];

    pub const fn key(self) -> &'static str {
        match self {
            Self::FormQuestions => "elicitation.form",
            Self::Notices => "session.notices",
            Self::Compaction => "session.compaction",
            Self::TokenUsage => "session.tokenUsage",
            Self::PromptSuggestions => "session.promptSuggestions",
            Self::BooleanOptions => "session.configOptions.boolean",
        }
    }
}
