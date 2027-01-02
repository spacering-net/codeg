//! The native CLIs, what the catalog says about them, the compatibility seam
//! and the source setting.

use serde::{Deserialize, Serialize};

use crate::agents::catalog::{self, AgentRecord, InstallRoute, Version};
use crate::models::agent::AgentType;

/// Where each vendor publishes releases, when the catalog names nothing.
const CLAUDE_RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";
const CODEX_RELEASES: &str = "https://releases.openai.com/codex";
const CODEX_GITHUB_RELEASES: &str = "https://github.com/openai/codex/releases";
const PI_RELEASES: &str = "https://github.com/earendil-works/pi/releases";
const OPENCODE_RELEASES: &str = "https://github.com/anomalyco/opencode/releases";

/// The auto-upgrade range of the CLIs with a fixed one (§4): `[low, high)`.
const CLAUDE_AUTO_RANGE: (&str, &str) = ("2.1.0", "2.2.0");
const PI_AUTO_RANGE: (&str, &str) = ("1.0.0", "2.0.0");

/// A native CLI Codeg drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cli {
    Claude,
    Codex,
    Pi,
    OpenCode,
}

impl Cli {
    pub const ALL: [Cli; 4] = [Cli::Claude, Cli::Codex, Cli::Pi, Cli::OpenCode];

    /// The CLI an agent kind runs; `None` for an ACP agent, which is what the
    /// catalog's protocol says.
    pub fn from_agent_type(agent_type: AgentType) -> Option<Self> {
        let cli = match agent_type {
            AgentType::ClaudeCode => Cli::Claude,
            AgentType::Codex => Cli::Codex,
            AgentType::Pi => Cli::Pi,
            AgentType::OpenCode => Cli::OpenCode,
            _ => return None,
        };
        cli.record()
            .is_some_and(|record| record.protocol.is_native())
            .then_some(cli)
    }

    pub fn agent_type(self) -> AgentType {
        match self {
            Cli::Claude => AgentType::ClaudeCode,
            Cli::Codex => AgentType::Codex,
            Cli::Pi => AgentType::Pi,
            Cli::OpenCode => AgentType::OpenCode,
        }
    }

    /// The command name; also the CLI's folder under `agent-runtimes/`.
    pub fn name(self) -> &'static str {
        match self {
            Cli::Claude => "claude",
            Cli::Codex => "codex",
            Cli::Pi => "pi",
            Cli::OpenCode => "opencode",
        }
    }

    /// The variables naming an explicit program, first set one wins: Codeg's
    /// own name, then the one the vendor or the old adapter reads.
    pub fn path_vars(self) -> &'static [&'static str] {
        match self {
            Cli::Claude => &["CODEG_CLAUDE_PATH", "CLAUDE_CODE_EXECUTABLE"],
            Cli::Codex => &["CODEG_CODEX_PATH", "CODEX_PATH"],
            Cli::Pi => &["CODEG_PI_PATH", "PI_ACP_PI_COMMAND"],
            Cli::OpenCode => &["CODEG_OPENCODE_PATH"],
        }
    }

    /// The variables every launch sets so the CLI never replaces itself
    /// (§4 "disable self-updaters"). Also set for `--version`.
    pub fn launch_env(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Cli::Claude => &[("DISABLE_AUTOUPDATER", "1")],
            // The app-server Codeg runs doesn't update itself.
            Cli::Codex => &[],
            Cli::Pi => &[("PI_SKIP_VERSION_CHECK", "1")],
            Cli::OpenCode => &[("OPENCODE_DISABLE_AUTOUPDATE", "1")],
        }
    }

    pub fn record(self) -> Option<&'static AgentRecord> {
        catalog::record(self.agent_type())
    }

    /// The oldest version Codeg launches.
    pub fn floor_version(self) -> Option<&'static str> {
        self.record()?.floor_version.as_deref()
    }

    /// The version Codeg is tested with and installs by default.
    pub fn tested_version(self) -> Option<&'static str> {
        self.record()?.tested_version.as_deref()
    }

    /// Whether `version` meets the catalog floor. A version that doesn't
    /// parse doesn't; without a floor every parsed version does.
    pub fn meets_floor(self, version: &str) -> bool {
        let Some(parsed) = Version::parse(version) else {
            return false;
        };
        match self.floor_version().and_then(Version::parse) {
            Some(floor) => parsed >= floor,
            None => true,
        }
    }

    /// Whether auto-upgrade may move Codeg's copy to `version` (§4 table):
    /// Claude 2.1.x, Pi 1.x, Codex and OpenCode only what the compatibility
    /// manifest marks supported. Never a pre-release, never below the floor.
    pub(crate) fn in_auto_range(self, version: &str, compat: &dyn CompatPolicy) -> bool {
        let Some(parsed) = Version::parse(version) else {
            return false;
        };
        if is_prerelease(version) || !self.meets_floor(version) {
            return false;
        }
        match self {
            Cli::Claude => within(&parsed, CLAUDE_AUTO_RANGE),
            Cli::Pi => within(&parsed, PI_AUTO_RANGE),
            Cli::Codex | Cli::OpenCode => compat.is_supported(self, version) == Some(true),
        }
    }

    /// The release channel Codeg's copy comes from (the catalog's
    /// `managed_download` route).
    pub(crate) fn release_sources(self) -> ReleaseSources {
        let route = self.record().and_then(|record| {
            record.install.iter().find_map(|route| match route {
                InstallRoute::ManagedDownload {
                    source,
                    fallback,
                    signing_key,
                    ..
                } => Some(ReleaseSources {
                    primary: source.trim_end_matches('/').to_owned(),
                    fallback: fallback
                        .as_deref()
                        .map(|url| url.trim_end_matches('/').to_owned()),
                    signing_key: signing_key.clone(),
                }),
                _ => None,
            })
        });
        route.unwrap_or_else(|| match self {
            Cli::Claude => ReleaseSources {
                primary: CLAUDE_RELEASES.to_owned(),
                fallback: None,
                signing_key: None,
            },
            Cli::Codex => ReleaseSources {
                primary: CODEX_RELEASES.to_owned(),
                fallback: Some(CODEX_GITHUB_RELEASES.to_owned()),
                signing_key: None,
            },
            Cli::Pi => ReleaseSources {
                primary: PI_RELEASES.to_owned(),
                fallback: None,
                signing_key: None,
            },
            Cli::OpenCode => ReleaseSources {
                primary: OPENCODE_RELEASES.to_owned(),
                fallback: None,
                signing_key: None,
            },
        })
    }

    /// The catalog's npm route, used where the managed download has no build
    /// (Pi on musl): the package and the oldest Node it needs.
    pub(crate) fn npm_route(self) -> Option<(&'static str, Option<&'static str>)> {
        self.record()?.install.iter().find_map(|route| match route {
            InstallRoute::Npm {
                package, min_node, ..
            } => Some((package.as_str(), min_node.as_deref())),
            _ => None,
        })
    }
}

impl std::fmt::Display for Cli {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Where Codeg's copy of a CLI is published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReleaseSources {
    pub primary: String,
    /// Tried when `primary` fails (Codex: GitHub releases).
    pub fallback: Option<String>,
    /// The fingerprint of the key that signs the release manifest (Claude).
    pub signing_key: Option<String>,
}

/// Whether `version` has a pre-release part (`1.2.3-beta.1`).
pub(crate) fn is_prerelease(version: &str) -> bool {
    version
        .split('+')
        .next()
        .is_some_and(|core| core.contains('-'))
}

fn within(version: &Version, (low, high): (&str, &str)) -> bool {
    Version::parse(low).is_some_and(|low| *version >= low)
        && Version::parse(high).is_some_and(|high| *version < high)
}

/// What the compatibility manifest (B10) says about a version. Detection
/// skips a broken version, install refuses one, auto-upgrade moves only into
/// a version this allows.
pub trait CompatPolicy: Send + Sync {
    /// A version known to break Codeg: never used, installed or upgraded to.
    fn is_broken(&self, cli: Cli, version: &str) -> bool;

    /// `Some(true)` when the manifest marks `version` supported, `Some(false)`
    /// when it marks it unsupported, `None` when it says nothing. Codex and
    /// OpenCode auto-upgrade only into `Some(true)`.
    fn is_supported(&self, cli: Cli, version: &str) -> Option<bool> {
        let _ = (cli, version);
        None
    }

    /// The version Codeg installs when none is asked for.
    fn tested_version(&self, cli: Cli) -> Option<String> {
        cli.tested_version().map(str::to_owned)
    }
}

/// The catalog alone, without a compatibility manifest: nothing is broken,
/// the catalog's tested version is the one supported version.
#[derive(Debug, Clone, Copy, Default)]
pub struct CatalogCompat;

impl CompatPolicy for CatalogCompat {
    fn is_broken(&self, _cli: Cli, _version: &str) -> bool {
        false
    }

    fn is_supported(&self, cli: Cli, version: &str) -> Option<bool> {
        (cli.tested_version() == Some(version)).then_some(true)
    }
}

/// Which copy a launch may use (§4 "source setting").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceSetting {
    /// The user's own install, else Codeg's.
    #[default]
    Auto,
    /// Only the user's own install.
    Mine,
    /// Only Codeg's managed copy.
    Codeg,
}

impl SourceSetting {
    pub(crate) fn allows_user(self) -> bool {
        matches!(self, SourceSetting::Auto | SourceSetting::Mine)
    }

    pub(crate) fn allows_managed(self) -> bool {
        matches!(self, SourceSetting::Auto | SourceSetting::Codeg)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            SourceSetting::Auto => "auto",
            SourceSetting::Mine => "mine",
            SourceSetting::Codeg => "codeg",
        }
    }
}
