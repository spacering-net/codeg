//! Readiness, sign-in and onboarding (DESIGN §8.2, §8A, §16.2, §16.6). The
//! ReadinessService computes one snapshot per instance; settings rows, the
//! picker, the composer strip and onboarding all read the same one.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::instance::AgentInstanceId;

/// One instance's readiness: a few independent fields, each status with one
/// fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessSnapshot {
    pub instance: AgentInstanceId,
    pub launch: LaunchState,
    pub auth: AuthState,
    pub install: InstallState,
    /// Hints that can coexist with `ready`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advisories: Vec<Advisory>,
    /// The one action that fixes the current status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<ReadinessFix>,
    /// The binary in use: "Mine · path · version" or "Codeg's · version".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<BinarySource>,
    /// The user chose the copy (Codeg's, or a program of their own) instead
    /// of leaving it to detection; [`ReadinessFix::UseAutomatic`] goes back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub source_chosen: bool,
    /// Its version; of a copy too old to use, when there is no other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The oldest version Codeg supports (the version floor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    /// The version of its desktop app that one comes with, for an agent that is
    /// part of an app. The app updates itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_app_version: Option<String>,
    /// The version Codeg was tested with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_version: Option<String>,
    /// The copyable "update mine" command (`pi update`, `npm i -g …`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_command: Option<String>,
    /// The name of the runtime it needs and that isn't there ("uv"). A Codeg
    /// that only said that one was missing leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_runtime: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LaunchState {
    Ready,
    Checking,
    Blocked { reason: BlockReason },
}

/// Why an instance can't launch. Open: unknown reads as
/// [`BlockReason::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BlockReason {
    /// Switched off, and installed (or not looked at yet).
    Disabled,
    /// Not there, whether on or off: installing it turns it on.
    NotInstalled,
    /// A prerequisite runtime is missing ("Needs Node.js"):
    /// [`ReadinessSnapshot::missing_runtime`].
    NeedsRuntime,
    TooOld,
    NeedsSignIn,
    /// Misconfigured: a shared-folder conflict, a provider endpoint that
    /// doesn't match, a version marked broken.
    Broken,
    #[serde(other)]
    Unknown,
}

/// Tri-state sign-in. `Unknown` (an ACP agent without `auth/status`, a
/// credential source the probe can't read) is never shown as signed out and
/// never blocks launch; an auth failure on launch flips it to `SignedOut`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    SignedIn,
    SignedOut,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InstallState {
    Idle,
    /// It is upgraded once the agents before it are.
    Queued,
    Installing {
        /// Percent done, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<u8>,
        /// Bytes downloaded. Like the percentage it never goes back within
        /// one install, also when the file starts over.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        done: Option<u64>,
        /// The download's size, when the release or the server says.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
        /// The connection was lost; the next try is about to start.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        retrying: bool,
        /// It can still be cancelled: not once the new version is being put
        /// in place, nor after it was asked to stop.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cancellable: bool,
        /// Another version takes the place of the one that is there.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        upgrading: bool,
    },
    Failed {
        /// The log "Copy log" copies.
        log: String,
    },
}

/// Open: unknown reads as [`Advisory::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Advisory {
    UpdateAvailable {
        version: String,
    },
    /// A newer version exists but the compatibility manifest holds it back.
    HeldBack {
        version: String,
    },
    /// The managed copy was rolled back.
    RolledBack {
        from: String,
        to: String,
    },
    /// `version`, npm's install of it, isn't used: an older program at `path`
    /// is found first and started. Installing or upgrading changes nothing
    /// until that one is gone.
    UnusedInstall {
        version: String,
        path: String,
    },
    /// The credential expires soon (Claude `credential_expires_at`, §16.2).
    CredentialExpiring {
        at: DateTime<Utc>,
    },
    #[serde(other)]
    Unknown,
}

/// The one action that fixes a status. Open: unknown reads as
/// [`ReadinessFix::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReadinessFix {
    Enable,
    Install,
    InstallRuntime,
    /// Too old: use Codeg's managed copy.
    UseManaged,
    /// Too old: update your own install (`update_command`).
    UpdateMine,
    SignIn,
    RepairSharedFolder,
    /// "Choose an installed binary…".
    ChooseBinary,
    /// Undo [`Self::UseManaged`] and [`Self::ChooseBinary`]: detection picks
    /// the copy again. Offered beside them, never a snapshot's `fix`.
    UseAutomatic,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinarySource {
    pub origin: BinaryOrigin,
    /// Where it is; shown for the user's own install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BinaryOrigin {
    /// The user's own install.
    Mine,
    /// Codeg's managed copy.
    Codeg,
}

/// How the user completes a sign-in. Local vs. remote is decided per request:
/// a remote client never gets `Browser`. Open: unknown reads as
/// [`SignInInteraction::Unknown`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SignInInteraction {
    /// Codeg opened the browser on this computer; `url` is shown in case.
    Browser { url: String },
    /// Open `url` anywhere and enter `user_code`.
    DeviceCode { url: String, user_code: String },
    /// Open `url` anywhere, then paste the code it shows back into Codeg.
    PasteCode { url: String },
    /// `command` runs in Codeg's terminal.
    Terminal {
        command: String,
        /// The page it asks to open, once its output shows one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        /// The code it asks to enter there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_code: Option<String>,
        /// It begins with a question: the terminal has to be seen.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        asks: bool,
    },
    #[serde(other)]
    Unknown,
}

/// A sign-in in progress, as the sign-in dialog shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInFlow {
    pub instance: AgentInstanceId,
    /// Which sign-in of `instance` this is: what is done to it names it, so a
    /// page that shows an earlier one does nothing to this. 0: not said.
    #[serde(default)]
    pub id: u64,
    pub phase: SignInPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction: Option<SignInInteraction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What `error` says, where Codeg has words for it in every language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<SignInFailure>,
    /// While it starts: the source whose sign-in to the same login it waits
    /// for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<OtherSignIn>,
    /// Codeg may not notice that it is done: the user can say so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_confirm: bool,
}

/// The sign-in that another one waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherSignIn {
    pub instance: AgentInstanceId,
    /// Its [`SignInFlow::id`].
    pub id: u64,
}

/// Why a sign-in failed, where Codeg itself found out. Open: unknown reads as
/// [`SignInFailure::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SignInFailure {
    /// It ended well, and the agent still says that it is signed out.
    StillSignedOut,
    /// The command in the terminal ended with an error.
    CommandFailed,
    /// Codeg can't run a sign-in of this agent's.
    NoSignIn,
    /// The agent only offers a browser on the computer Codeg runs on.
    NeedsLocalBrowser,
    /// There is no program of the agent's that Codeg can run.
    NotInstalled,
    /// Nobody finished it in time.
    TimedOut,
    /// It ended, and nothing says whether somebody signed in: the user does
    /// (`SignInFlow::can_confirm`).
    CannotTell,
    /// The agent signs this account in to its own folder only.
    OwnFolderOnly,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInPhase {
    Starting,
    /// Waiting for the user (`interaction` says what to do).
    Waiting,
    Verifying,
    Succeeded,
    Failed,
    Cancelled,
}

/// Onboarding progress (§8A), an app setting shared by desktop and server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OnboardingState {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    /// The section to resume at.
    pub step: OnboardingStep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStep {
    Welcome,
    Agents,
    History,
    Done,
}
