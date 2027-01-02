//! Sources (the interface's 「接入方式」): what an agent kind can run on, how
//! one is picked, and what happens when the one in use stops working.
//!
//! A source is an agent instance ([`AgentInstanceId`]); the two words name the
//! same thing, "instance" where the id is meant. The bare kind is the source
//! the CLI's own settings make: Codeg passes it nothing, so it is whatever a
//! terminal on this computer would use.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::failure::Failure;
use super::instance::{AccountMode, AgentInstanceId};
use super::moves::HandoffReason;
use super::readiness::SignInPhase;
use crate::models::agent::AgentType;

/// What a source runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceType {
    /// The CLI's own settings: the bare kind's, and only its.
    Own,
    /// A login, or the key of an agent that only takes its vendor's.
    Login,
    /// A model provider of Codeg's list.
    Provider,
    /// One of the providers the CLI itself keeps (OpenCode, Pi).
    BuiltIn,
}

impl SourceType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Own => "own",
            Self::Login => "login",
            Self::Provider => "provider",
            Self::BuiltIn => "built_in",
        }
    }

    /// The stored form; `None` for a value this build doesn't know.
    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Own, Self::Login, Self::Provider, Self::BuiltIn]
            .into_iter()
            .find(|source_type| source_type.as_str() == raw)
    }
}

/// A source as lists and menus show it. Never carries a key: of one, only the
/// last characters ([`Self::key_hint`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSummary {
    pub id: AgentInstanceId,
    pub source_type: SourceType,
    /// The user's name for it; empty = shown by what it is.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enabled: bool,
    /// "Use automatically": picked without the user.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_use: bool,
    /// It is what a terminal on this computer uses now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_terminal: bool,
    /// The agent's own settings can be made this one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_use_in_terminal: bool,
    /// Codeg can sign it out: a login with a folder of its own, which nothing
    /// else runs in.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_sign_out: bool,
    /// The account it is signed in to, when known (an e-mail address).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The host of the endpoint it talks to, when that is not the vendor's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The last characters of the key it uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_hint: Option<String>,
    /// A login or the CLI's own settings that run on a key or an endpoint, not
    /// on an account signed in to. There may be no [`Self::key_hint`] then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_key: bool,
    /// Its model provider has no address in a format the agent talks: it can't
    /// start.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_address: bool,
    /// Why it can't be used just now, beside its usage and its sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out: Option<SourceOut>,
    /// How a login keeps its account; absent for the other types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_mode: Option<AccountMode>,
    /// The folder with its settings, its login and its conversations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<SourceFolder>,
    /// Its model provider (`provider` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<SourceProvider>,
    /// The CLI's id of its provider (`built_in` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_provider: Option<String>,
    /// The model new sessions on it start with; absent = the CLI's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// The model a conversation goes on with here when this source doesn't
    /// have the one it was on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_model: Option<String>,
    /// Where the CLI's own settings were found (`own` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found_in: Option<FoundIn>,
    /// Set once deleted: the row stays as a tombstone, its id never reused,
    /// its conversations still readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<DateTime<Utc>>,
}

/// Where a source keeps its settings, its login and its conversations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFolder {
    pub place: FolderPlace,
    /// As a launch has it; absent for an agent whose folder Codeg doesn't
    /// know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// [`Self::path`] with `~` for the home of whoever runs Codeg.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderPlace {
    /// The agent's own, which a terminal uses too.
    Default,
    /// One Codeg made.
    Made,
    /// One the user chose.
    Chosen,
}

/// What a source is out for that neither its usage report nor its readiness
/// says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceOut {
    /// Nothing is left of what its account paid.
    NoBalance,
    /// Its service is overloaded or can't be reached.
    ServiceDown,
}

/// The model provider behind a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceProvider {
    pub id: i32,
    pub name: String,
    /// The preset it was made from: its icon, and how it charges by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    /// How it charges, where the user said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing: Option<Billing>,
    /// The format this source talks to it in (a `ProviderProtocol` name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    /// The models it is used with, in the form the kind's settings edit them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// It is used with a key, one too short for a hint too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_key: bool,
}

/// How a provider charges. Only shown ("pay as you go").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    /// By use.
    Metered,
    /// A subscription.
    Plan,
}

impl Billing {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metered => "metered",
            Self::Plan => "plan",
        }
    }

    /// The stored form; `None` for a value this build doesn't know.
    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Metered, Self::Plan]
            .into_iter()
            .find(|billing| billing.as_str() == raw)
    }
}

/// Where a CLI's own settings were read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum FoundIn {
    File {
        path: String,
    },
    /// A variable of the environment: the shell's profile, a container's.
    Variable {
        name: String,
    },
    #[serde(other)]
    Unknown,
}

/// What a CLI's own settings make it use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum OwnSettings {
    /// Nothing is set up: the agent can't run on them.
    Nothing,
    /// Signed in.
    Login {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    /// A key, an endpoint, or both.
    Key {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_hint: Option<String>,
        found_in: FoundIn,
    },
    /// They can't be told (an agent of the user's own, a check that didn't
    /// finish). Never taken for nothing: the agent may well run.
    #[serde(other)]
    Unknown,
}

/// A kind's sources as its settings and menus show them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindSources {
    pub kind: AgentType,
    pub policy: SourcePolicy,
    /// In the order they are picked in. The kind's own settings are left out
    /// while another one is the same account or key ([`Self::own_as`]).
    pub sources: Vec<SourceSummary>,
    /// The removed ones: what old conversations are shown on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<SourceSummary>,
    /// The listed source that stands for the kind's own settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_as: Option<AgentInstanceId>,
    /// What a new conversation would start on now.
    pub next: PickOutcome,
    /// The listed ones that are turned on, the one with the most left first:
    /// whether one can be used now is not looked at.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_left: Vec<AgentInstanceId>,
    /// What this computer is set up with that is not in the list: one click
    /// adds it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub found: Vec<FoundSource>,
    /// Sign-ins going on, or failed a moment ago, of logins that aren't in the
    /// list yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signing_in: Vec<SigningIn>,
    pub add: AddWays,
}

/// A login that is being added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningIn {
    pub id: AgentInstanceId,
    /// The user's name for it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub phase: SignInPhase,
    /// [`SignInFlow::id`](super::SignInFlow::id).
    pub flow: u64,
    /// It uses the browser of the computer Codeg runs on, which another one
    /// that does ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_browser_here: bool,
}

/// Something a CLI is set up with that isn't in its list of sources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundSource {
    pub which: FoundWhich,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found_in: Option<FoundIn>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoundWhich {
    /// What the CLI's own settings make it use: the bare kind.
    Own,
    /// A login that is there beside a key or an endpoint those settings
    /// prefer.
    Login,
    /// A key only the user's login shell exports, beside what those settings
    /// use.
    Key,
}

/// How a source can be added to a kind.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddWays {
    /// How another login can be kept; empty: the kind keeps one login only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_modes: Vec<AccountMode>,
    /// The kind has a login at all.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub login: bool,
    /// Codeg can tell whether it is signed in, by its files or by asking it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tells_sign_in: bool,
    /// The provider formats the kind can talk (`ProviderProtocol` names);
    /// empty: it takes no model provider.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protocols: Vec<String>,
    /// The kind takes a key of its vendor's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<KeyForm>,
    /// The agent's own folder, for a login; absent for a kind without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_folder: Option<DefaultFolder>,
}

/// The agent's own folder as somewhere to sign in to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultFolder {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short: Option<String>,
    /// Why no login goes there; absent: one can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken: Option<FolderTaken>,
}

/// Why the agent's own folder takes no login: it would replace what is there,
/// or not be used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FolderTaken {
    /// A login is in it.
    Login {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
    /// Its sign-in files hold something: a key, or what can't be read.
    Something,
    /// A sign-in to it is going on.
    SigningIn,
    /// It is set up with another provider, which the agent would go on using.
    OtherProvider,
    #[serde(other)]
    Unknown,
}

/// The variables a vendor's key and what goes with it are passed in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyForm {
    /// The key's.
    pub env: String,
    /// The rest, none of them required: a region, a company address.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra: Vec<String>,
}

/// What removing a source touches, said before it is removed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoveImpact {
    /// Conversations on it; they stay readable.
    pub conversations: u32,
    /// Automations, assistants, chats and assistants' work fixed to it, by
    /// name; they go back to picking by the rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixed: Vec<String>,
    /// The kind's last one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub last: bool,
    /// Others in its folder or sharing its history: folder and login stay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_by: Vec<AgentInstanceId>,
    /// It is a login that can be signed out with it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_sign_out: bool,
}

// ---------------------------------------------------------------------------
// How one is picked
// ---------------------------------------------------------------------------

/// How a kind's sources are picked: the three questions of its settings.
/// Stored as JSON (`agent_setting.source_policy_json`); a value a build
/// doesn't know reads as that question's default ([`Self::read`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePolicy {
    /// "New conversations use".
    #[serde(default)]
    pub new_session: NewSessionRule,
    /// "When it stops working".
    #[serde(default)]
    pub when_out: WhenOut,
    /// After a switch, once the source it left is back.
    #[serde(default)]
    pub once_back: OnceBack,
    /// "Subagents and background work".
    #[serde(default)]
    pub background: BackgroundRule,
    /// Percent of a source's allowance background work leaves to the user.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub keep_for_me: u8,
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

impl SourcePolicy {
    /// The policy stored as `raw`, each question on its own: one this build
    /// can't read is its default, and the others stay.
    pub fn read(raw: Option<&str>) -> Self {
        let Some(serde_json::Value::Object(mut map)) =
            raw.and_then(|raw| serde_json::from_str(raw).ok())
        else {
            return Self::default();
        };
        fn take<T: Default + for<'de> Deserialize<'de>>(
            map: &mut serde_json::Map<String, serde_json::Value>,
            key: &str,
        ) -> T {
            map.remove(key)
                .and_then(|value| serde_json::from_value(value).ok())
                .unwrap_or_default()
        }
        Self {
            new_session: take(&mut map, "new_session"),
            when_out: take(&mut map, "when_out"),
            once_back: take(&mut map, "once_back"),
            background: take(&mut map, "background"),
            keep_for_me: take::<u8>(&mut map, "keep_for_me").min(100),
        }
    }
}

/// Which source a new conversation starts on. Whatever can't be used now is
/// passed over, and the list's order settles a tie.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewSessionRule {
    /// The first of the list.
    #[default]
    InOrder,
    /// The one the user last started a conversation on or picked.
    LastUsed,
    /// The one with most of its tightest window left.
    MostLeft,
    /// The one whose longest window resets first.
    SoonestReset,
    /// The one no conversation has started on for the longest time.
    TakeTurns,
}

/// What happens when the source in use can't be used any more: a usage limit,
/// no balance, a login or key refused, a service that is down.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenOut {
    /// A card, and a push to the phone.
    #[default]
    Ask,
    /// Go on with the first of the list that can be used.
    SwitchInOrder,
    /// Go on with the one that has most left.
    SwitchMostLeft,
    /// Wait for the reset, then go on; ask where there is none.
    WaitForReset,
    /// End the turn and say so.
    Stop,
}

impl WhenOut {
    pub fn switches(self) -> bool {
        matches!(self, Self::SwitchInOrder | Self::SwitchMostLeft)
    }
}

/// After an automatic switch, once the source it left can be used again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnceBack {
    #[default]
    Stay,
    /// The next message goes back to it.
    GoBack,
}

/// What subagents and background work run on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BackgroundRule {
    /// The rule of new conversations; under a parent whose source the user
    /// picked, the parent's.
    #[default]
    AsNewSessions,
    /// The parent's; without a parent, as new conversations.
    AsParent,
    /// This one and no other.
    Fixed { instance: AgentInstanceId },
}

/// What the picker answers. Open: unknown reads as [`Self::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum PickOutcome {
    Picked(Picked),
    /// Sources could be used, but none may be used without the user.
    AskUser {
        candidates: Vec<AgentInstanceId>,
    },
    NoSource {
        why: NoSource,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picked {
    pub instance: AgentInstanceId,
    /// The model to go on with there; absent = the source's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub reason: PickReason,
}

/// Why a conversation is on the source it is on. Open: unknown reads as
/// [`Self::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum PickReason {
    /// The user picked it.
    ByHand,
    /// What started the conversation names it (an automation, an assistant,
    /// "always this one").
    Fixed,
    /// There is no other.
    Only,
    Rule {
        rule: NewSessionRule,
    },
    /// Its parent runs on it.
    AsParent,
    /// The one before stopped working.
    Switched {
        from: AgentInstanceId,
        because: OutReason,
    },
    /// Back on the source an earlier switch had left.
    WentBack {
        from: AgentInstanceId,
    },
    #[serde(other)]
    Unknown,
}

impl PickReason {
    /// The user's own choice: a subagent follows it, and nothing but a stop
    /// changes it.
    pub fn by_hand(&self) -> bool {
        matches!(self, Self::ByHand)
    }
}

/// Why there is nothing to pick. Open: unknown reads as [`Self::Other`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum NoSource {
    /// The agent has none.
    NotSetUp,
    /// Every one is turned off.
    AllOff,
    /// The folder allows none of them.
    NotInThisFolder,
    /// The ones there are need signing in.
    SignInNeeded,
    /// None can be used now.
    AllOut {
        /// The one that is back first; the first of the list where none says
        /// when.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance: Option<AgentInstanceId>,
        /// When that is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        earliest: Option<DateTime<Utc>>,
    },
    /// None has the conversation's model, nor one to use instead.
    NoModel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// The one that stopped is the only one.
    NoOther,
    /// The one it is fixed to can't be used: removed, turned off, signed out,
    /// not allowed in the folder.
    Fixed {
        instance: AgentInstanceId,
        because: OutReason,
    },
    #[serde(other)]
    Other,
}

// ---------------------------------------------------------------------------
// One that stops working
// ---------------------------------------------------------------------------

/// Why a source is out: a conversation can't go on with it. Open: unknown reads
/// as [`Self::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum OutReason {
    UsageLimit,
    NoBalance,
    SignedOut,
    KeyRefused,
    /// The service is overloaded or can't be reached, after the CLI's own
    /// retries.
    ServiceDown,
    Removed,
    TurnedOff,
    /// The folder doesn't allow it any more.
    NotInThisFolder,
    #[serde(other)]
    Other,
}

/// Where a stop stands, as clients see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopPhase {
    /// The card asks.
    Asking,
    /// Goes on by itself at `until`.
    Waiting,
    /// Someone is acting on it.
    Taken,
}

/// What a stopped conversation belongs to, so its work ends or goes on with
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum StopOwner {
    AutomationRun {
        run_id: i32,
        /// When the automation is due again: a wait never reaches past it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_at: Option<DateTime<Utc>>,
    },
    WorkTask {
        task_id: i32,
    },
    /// A delegated child of `parent`.
    Delegation {
        parent: i32,
    },
    #[serde(other)]
    Unknown,
}

/// A conversation stopped by its source, as the card shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationStop {
    pub conversation_id: i32,
    /// The attempt that stopped; an answer names it.
    pub attempt_id: String,
    pub instance: AgentInstanceId,
    pub reason: OutReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    pub phase: StopPhase,
    /// What was answered, while it is taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<StopAction>,
    /// What the agent said as it stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
    /// Why the last answer didn't work; it asks again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<StopOwner>,
    /// What to go on with, best first; empty when nothing can take it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offers: Vec<StopOffer>,
    /// Background work still running, which a switch waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running_tasks: Vec<String>,
}

/// A source the card offers to go on with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopOffer {
    pub instance: AgentInstanceId,
    pub carried: Carried,
    /// As in [`SwitchOption::why`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<HandoffReason>,
    /// As in [`SwitchOption::can_keep_all`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_keep_all: bool,
    /// The model it goes on with, when that is another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Other conversations stopped on the same source that could go on with it
    /// too, while it asks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub others: Vec<StopRef>,
}

/// One stop of one conversation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StopRef {
    pub conversation_id: i32,
    pub attempt_id: String,
}

/// An answer to the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StopAction {
    /// Go on with another source.
    Switch {
        to: AgentInstanceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// Stop the background work still running instead of waiting for it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stop_background_work: bool,
        /// Copy the whole conversation there, where that can be done.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        keep_all: bool,
        /// What another agent starts with.
        #[serde(default, skip_serializing_if = "SwitchStart::is_empty")]
        start: SwitchStart,
    },
    /// Go on by itself after the reset.
    Wait,
    /// Try again on the same source now.
    Retry,
    /// Leave it.
    Cancel,
}

/// What became of one conversation an answer was for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopAnswered {
    pub conversation_id: i32,
    /// `false`: it had been answered, or went on, meanwhile.
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Changing the source of a conversation
// ---------------------------------------------------------------------------

/// How much of a conversation another source goes on with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Carried {
    /// The agent's own session, resumed.
    Native,
    /// A new session told the latest of it.
    Recent,
    /// The agent's own earlier session, told what happened since.
    SinceThen,
}

impl Carried {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Recent => "recent",
            Self::SinceThen => "since_then",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Native, Self::Recent, Self::SinceThen]
            .into_iter()
            .find(|carried| carried.as_str() == raw)
    }
}

/// Where requests go and with what: of a source as it is now, or of what a
/// conversation's last turn really ran on. Two are told apart by comparing
/// them: whether a terminal was set up with something else since, whether two
/// sources are the same one, whether a session can go on as it is. Holds no
/// key, only a one-way fingerprint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRoute {
    /// The provider's id as the CLI has it (Codex `model_provider`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// The account signed in to, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The start of the SHA-256 of the key. Absent for a login: its tokens
    /// change, `account` names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// One row of a conversation's source menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchOption {
    pub instance: AgentInstanceId,
    /// How it would go on; absent when it can't be picked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried: Option<Carried>,
    /// Why only the latest would go along ([`Carried::Recent`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<HandoffReason>,
    /// It keeps its sessions in another folder, and the conversation can be
    /// copied there whole: then it goes on as [`Carried::Native`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_keep_all: bool,
    /// The model it would go on with, when that is another one; the user is
    /// asked when neither this nor `same_model` says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// It has the conversation's model.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub same_model: bool,
    /// Why it can't be picked, or can't be used right now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<OutReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
}

/// What a conversation runs on, for the menu beside the model menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSource {
    pub conversation_id: i32,
    pub instance: AgentInstanceId,
    /// Picked for the next message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<NextPick>,
    /// Why it is on the one it is on, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<PickReason>,
    /// The user doesn't want it switched automatically.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stays: bool,
    /// Why it can't go on where it is, until the user picks another one or
    /// turns this one on again: `Removed`, `TurnedOff`, `NotInThisFolder`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone: Option<OutReason>,
    /// What it last ran with, on `instance`; absent when that was never
    /// recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<ConversationSettings>,
    /// A message went out to another agent, picked for it, and nobody knows
    /// whether it arrived: nothing goes on until the user says which of the two
    /// does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsettled: Option<AgentInstanceId>,
}

/// The settings a conversation last ran with and goes on with, so a client
/// can show them before its session is up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Picked for the next message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_mode: Option<String>,
    /// By option id: a choice's value, `"true"` or `"false"` for a switch.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
}

/// A source picked for the next message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextPick {
    pub instance: AgentInstanceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The whole conversation is copied there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_all: bool,
    /// What another agent starts with.
    #[serde(default, skip_serializing_if = "SwitchStart::is_empty")]
    pub start: SwitchStart,
}

/// What a conversation starts with on another agent, beside the model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchStart {
    /// The mode the user set for this switch; absent: the one that lets the
    /// agent do no more without asking than the one before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The user agreed that nobody knows what the agent does without asking,
    /// or that it always does more than the one before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlisted_ok: bool,
    /// By option id, as in [`ConversationSettings::options`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, String>,
}

impl SwitchStart {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The other agents a conversation can go on with (`agent_switch_options`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSwitchOptions {
    /// Why this conversation stays with its agent; `agents` is empty then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<CannotSwitch>,
    /// Every other agent that is turned on, in the order of the agents list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<AgentOption>,
}

/// The answer to the user's word on a message nobody knew the fate of
/// (`agent_switch_settle`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSwitchSettled {
    pub source: ConversationSource,
    /// The message, for the one request that took it back: it is to be sent
    /// again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<SettledMessage>,
}

/// A message that was taken back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledMessage {
    /// What it was sent under.
    pub id: String,
    /// The user's own words.
    pub text: String,
}

/// Why a conversation stays with its agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CannotSwitch {
    /// A subagent's: it goes with its parent.
    SubAgent,
    /// An assistant's: its profile says which agent it runs on.
    Assistant,
    #[serde(other)]
    Other,
}

/// How a conversation would go on with another agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentOption {
    pub agent: AgentType,
    /// The source it would go on with; absent when the agent has none that can
    /// be used now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<AgentInstanceId>,
    /// How much of the conversation goes along.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carried: Option<Carried>,
    /// What it would start with: what the conversation last had there, and the
    /// mode that goes with the permissions it has now.
    #[serde(default, skip_serializing_if = "SwitchStart::is_empty")]
    pub start: SwitchStart,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// No mode of the agent is known to do no more without asking than the
    /// one before: the user picks one, or agrees
    /// ([`SwitchStart::unlisted_ok`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asks_mode: bool,
}

/// When a pick in a conversation takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwitchWhen {
    Now,
    /// With the next message the user sends.
    NextMessage,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_policy_reads_question_by_question() {
        assert_eq!(SourcePolicy::read(None), SourcePolicy::default());
        assert_eq!(SourcePolicy::read(Some("not json")), SourcePolicy::default());
        assert_eq!(
            SourcePolicy::read(Some(r#"{"when_out":"switch_in_order"}"#)),
            SourcePolicy {
                when_out: WhenOut::SwitchInOrder,
                ..SourcePolicy::default()
            }
        );
        // One value from a later version leaves the others as they are.
        let read = SourcePolicy::read(Some(
            r#"{"new_session":"by_the_moon","when_out":"stop",
                "background":{"type":"fixed","instance":"codex@work"},"keep_for_me":20}"#,
        ));
        assert_eq!(read.new_session, NewSessionRule::InOrder);
        assert_eq!(read.when_out, WhenOut::Stop);
        assert_eq!(
            read.background,
            BackgroundRule::Fixed {
                instance: AgentInstanceId::new(AgentType::Codex, "work").unwrap()
            }
        );
        assert_eq!(read.keep_for_me, 20);
        // One about an agent that is gone, too.
        let read = SourcePolicy::read(Some(
            r#"{"background":{"type":"fixed","instance":"no_such@x"}}"#,
        ));
        assert_eq!(read.background, BackgroundRule::AsNewSessions);
    }

    #[test]
    fn a_policy_writes_what_it_reads() {
        let policy = SourcePolicy {
            new_session: NewSessionRule::MostLeft,
            when_out: WhenOut::SwitchMostLeft,
            once_back: OnceBack::GoBack,
            background: BackgroundRule::AsParent,
            keep_for_me: 50,
        };
        let raw = serde_json::to_string(&policy).unwrap();
        assert_eq!(SourcePolicy::read(Some(&raw)), policy);
    }

    #[test]
    fn stored_names_round_trip() {
        for source_type in [
            SourceType::Own,
            SourceType::Login,
            SourceType::Provider,
            SourceType::BuiltIn,
        ] {
            assert_eq!(SourceType::parse(source_type.as_str()), Some(source_type));
            assert_eq!(serde_json::to_value(source_type).unwrap(), source_type.as_str());
        }
        for billing in [Billing::Metered, Billing::Plan] {
            assert_eq!(Billing::parse(billing.as_str()), Some(billing));
            assert_eq!(serde_json::to_value(billing).unwrap(), billing.as_str());
        }
        for carried in [Carried::Native, Carried::Recent, Carried::SinceThen] {
            assert_eq!(Carried::parse(carried.as_str()), Some(carried));
            assert_eq!(serde_json::to_value(carried).unwrap(), carried.as_str());
        }
    }

    #[test]
    fn a_stop_names_only_what_there_is_to_say() {
        let mut stop = ConversationStop {
            conversation_id: 7,
            attempt_id: "t1/1".to_owned(),
            instance: AgentInstanceId::default_for(AgentType::Codex),
            reason: OutReason::UsageLimit,
            until: None,
            phase: StopPhase::Asking,
            answer: None,
            failure: None,
            error: None,
            owner: None,
            offers: Vec::new(),
            running_tasks: Vec::new(),
        };
        let asking = json!({
            "conversation_id": 7,
            "attempt_id": "t1/1",
            "instance": "codex",
            "reason": "usage_limit",
            "phase": "asking",
        });
        assert_eq!(serde_json::to_value(&stop).unwrap(), asking);
        assert_eq!(
            serde_json::from_value::<ConversationStop>(asking).unwrap(),
            stop
        );
        stop.phase = StopPhase::Taken;
        stop.answer = Some(StopAction::Switch {
            to: AgentInstanceId::new(AgentType::Codex, "work").unwrap(),
            model: None,
            stop_background_work: false,
            keep_all: false,
            start: SwitchStart::default(),
        });
        assert_eq!(
            serde_json::to_value(&stop).unwrap()["answer"],
            json!({"type": "switch", "to": "codex@work"})
        );
    }

    #[test]
    fn a_settled_switch_says_which_message_was_taken_back() {
        let source = json!({"conversation_id": 7, "instance": "claude_code"});
        for settled in [
            json!({"source": source}),
            json!({"source": source, "message": {"id": "message-1", "text": "go on"}}),
        ] {
            let read: AgentSwitchSettled = serde_json::from_value(settled.clone()).unwrap();
            assert_eq!(serde_json::to_value(&read).unwrap(), settled);
        }
    }

    #[test]
    fn a_pick_carries_its_type_beside_its_fields() {
        let picked = PickOutcome::Picked(Picked {
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            model: None,
            reason: PickReason::Rule {
                rule: NewSessionRule::InOrder,
            },
        });
        assert_eq!(
            serde_json::to_value(&picked).unwrap(),
            json!({
                "type": "picked",
                "instance": "claude_code",
                "reason": {"type": "rule", "rule": "in_order"},
            })
        );
        let later: PickOutcome =
            serde_json::from_value(json!({"type": "from_a_later_version"})).unwrap();
        assert_eq!(later, PickOutcome::Unknown);
    }
}
