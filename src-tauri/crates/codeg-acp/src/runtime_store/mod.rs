//! Managed CLI runtimes for the native agents (DESIGN §4, §16.6, §16.9; task
//! B6): which `claude` / `codex` / `pi` / `opencode` a launch runs, Codeg's own
//! copies installed side by side under `agent-runtimes/`, and the "update mine"
//! reminder for the user's own install.
//!
//! Readiness (B7) and the install commands (F3) call in here; the settings
//! diagnostics panel (C6) shows what it reports. Nothing here registers a
//! command, runs on a timer, spawns an app-server or touches the network by
//! itself: every network read goes through the caller's [`Fetch`].
//!
//! # Finding the CLI: [`detect`]
//!
//! One [`DetectRequest`] gives one [`Detection`]: every candidate in the §4
//! order with its strictly parsed version, origin and verdict
//! ([`CliCandidate`], the diagnostics panel's rows), and the one a launch runs
//! ([`Resolved`]: program, extra env, version, [`BinarySource`]).
//!
//! 1. **Explicit**: the instance's "Program" setting, else the first set
//!    variable of [`Cli::path_vars`]: `CODEG_CLAUDE_PATH` /
//!    `CLAUDE_CODE_EXECUTABLE`, `CODEG_CODEX_PATH` / `CODEX_PATH`,
//!    `CODEG_PI_PATH` / `PI_ACP_PI_COMMAND`, `CODEG_OPENCODE_PATH`. The
//!    `CODEG_*` names are Codeg's own and win; `PI_ACP_PI_COMMAND` is the
//!    pi-acp-era name, still read so an old setup keeps working (migrating it
//!    to `CODEG_PI_PATH` is the caller's one-shot step). An explicit program
//!    is used as it is: too old, broken or missing leaves nothing chosen,
//!    never a silent substitute.
//! 2. **Source setting** ([`SourceSetting`]): `auto` takes the user's copy and
//!    falls back to Codeg's, `mine` only the user's, `codeg` only Codeg's. The
//!    ruled-out side is still listed, as `excluded_by_source`.
//! 3. **PATH**, then the **login shell's PATH** ([`login_shell_path`];
//!    the caller captures it once and passes it in [`HostEnv`]).
//! 4. **Vendor folders**: `~/.local/bin`, Claude's
//!    `~/.local/share/claude/versions` and its macOS `.app` bundle
//!    (`versions/bundles/<v>/claude.app/Contents/MacOS/claude`), Codex's
//!    standalone install and the Codex binary inside the ChatGPT / Codex
//!    desktop app, `~/.pi/agent/bin`, `~/.opencode/bin`, Homebrew, WinGet
//!    links.
//! 5. **Version- and package-manager folders**: nvm, fnm, volta, mise / asdf
//!    shims, pnpm, bun, yarn, Nix, Codeg's npm prefix.
//! 6. **Codeg's managed copy**, the active version.
//!
//! The first candidate that runs, prints a version, meets the catalog floor
//! and isn't marked broken is `used`; later ones are listed as `superseded`
//! without being run. A file already seen under another path is a
//! `duplicate`. Windows `.cmd` shims are followed to the program they run;
//! npm's `codex.js` is replaced by the native binary it would start (with the
//! two variables it would set, so no Node is needed). Per-cwd shims (mise,
//! asdf, volta, …) are probed in the request's `cwd` and flagged on
//! [`Resolved::cwd_sensitive`]: their version can differ per folder.
//! The npm Codex platform packages are aliases of `@openai/codex` and are
//! found the way `codex.js` finds them.
//!
//! `--version` runs only on candidates being evaluated, with a time limit,
//! and its result is cached per file (path, mtime, size, cwd), except for a
//! per-cwd shim, which is asked every time: picking another version changes
//! what the shim runs, not the shim. Only when it doesn't answer in time does
//! its last answer count. The output is read strictly
//! ([`parse_version_output`]).
//!
//! # Codeg's copies: [`RuntimeStore`]
//!
//! ```text
//! agent-runtimes/<cli>/<version>/                          one folder per version, never overwritten
//! agent-runtimes/<cli>/<version>/.install-complete.json    its receipt
//! agent-runtimes/<cli>/active.json                         {version, previous}
//! agent-runtimes/<cli>/state.json                          started / failed / asked-for versions, last rollback, first-seen and inactive-since times
//! agent-runtimes/<cli>/last-install.log                    the last failed install's log
//! agent-runtimes/<cli>/.staging-<id>/                      an install in progress
//! agent-runtimes/<cli>/.aside-<version>-<id>/              a copy being replaced
//! ```
//!
//! The root is [`RuntimeStore::default_root`]: `agent-runtimes/` beside the
//! ACP binary cache, so on a server it is on the data volume.
//!
//! - [`RuntimeStore::install`]: resolve (Claude's signed manifest, Codex's
//!   release JSON with GitHub as the fallback, Pi's and OpenCode's
//!   `SHA256SUMS`) → download → verify sha256 and size → unpack →
//!   `--version` must print the version → rename into place → switch
//!   `active.json`. Any failure leaves the
//!   previously active version in place and nothing half-installed; the log
//!   is kept for "Copy log" ([`RuntimeStore::last_install_log`]). A download
//!   that breaks off goes on where it stopped ([`HttpFetch`]) and moves to
//!   the fallback address only once that is hopeless; a disk that can't take
//!   the file ends the install at once. Cancelling
//!   ([`InstallContext::cancel`]) works until the new version is put in
//!   place and leaves nothing behind either, not even a log. Pi has no
//!   musl build: there it installs the release's lockfile with
//!   `npm ci --ignore-scripts`. [`RuntimeStore::install_plan`] says
//!   beforehand what an install will do (C6's install dialog); it has no
//!   copyable command for that route. Versions marked broken or below the
//!   catalog floor are refused before anything is fetched.
//! - Unpacking refuses absolute and `..` paths, devices, and links leading
//!   out of the package; the executables must be regular files inside it
//!   before they are made executable or run.
//! - The receipt records the executable's sha256. A version installed
//!   already is used again only while its executable still matches, and
//!   only if, under the store's lock, it is still the copy that was hashed
//!   (same receipt; executable of the same size, modification time and
//!   mode, still executable: GC or another install may have removed or
//!   replaced it meanwhile, and then it is installed the normal way). A damaged copy is installed
//!   again and replaced: the old folder is renamed aside, the new one
//!   renamed in, and only then the old one deleted (put back if the second
//!   rename fails; an interrupted swap is finished by the next commit or
//!   GC). A receipt or executable that can't be read is an error, not
//!   damage. No folder of a version a running session uses
//!   ([`RuntimeStore::set_in_use`], which waits for a commit or GC in
//!   progress) is replaced: [`StoreError::InUse`]. Two installs of one version racing
//!   keep the copy committed first, and both report its receipt.
//! - Switching only rewrites the pointer, so running sessions keep the
//!   version they started with. Whatever can fail (reading `state.json` and
//!   `active.json`, writing `state.json`) happens first; replacing
//!   `active.json` is the last step. [`RuntimeStore::gc`] goes by
//!   [`RuntimeStore::read_active`] and deletes nothing when the pointer
//!   can't be read.
//! - [`RuntimeStore::report_start_success`] /
//!   [`RuntimeStore::report_start_failure`]: the driver reports each start of
//!   a managed copy; a version that fails its very first start is rolled back
//!   to the previous one ([`StartFailure::RolledBack`], readiness shows
//!   `Advisory::RolledBack`) and is not offered again by auto-upgrade.
//! - [`RuntimeStore::gc`] removes the versions that stopped being active more
//!   than 7 days ago and are neither the rollback target, in the caller's
//!   "in use" list, nor registered with [`RuntimeStore::set_in_use`]. It runs
//!   after an install or uninstall and once after startup
//!   ([`RuntimeStore::gc_in_background`]).
//! - [`RuntimeStore::uninstall`] removes the pointer, then every version no
//!   running session uses.
//! - [`RuntimeStore::check_auto_upgrade`] / [`RuntimeStore::auto_upgrade`]:
//!   the managed copy follows the vendor's newest release once it has been
//!   out 24 h, within the §4 range (Claude 2.1.x, Pi 1.x, Codex and OpenCode
//!   only versions the compatibility manifest marks supported), never into a
//!   broken version or one that failed before. While that release can't be
//!   taken, the manifest's tested version is weighed by the same rules. Never a
//!   first install, never a downgrade, and never away from a version the user
//!   asked for by its number, until they install the recommended or the newest
//!   one. The caller decides when to ask: readiness does, shortly after
//!   startup and then every six hours (`ReadinessService::spawn_upgrade_loop`).
//!   Right before switching, under the store's lock, the upgrade checks that
//!   the version it started from is still active and the target hasn't
//!   failed since; if not (a newer activation or a rollback happened while
//!   it downloaded), nothing is committed and it reports `HeldBack`.
//! - [`RuntimeStore::adopt_claude`]: an old claude-agent-acp install carries
//!   a release binary; when its sha256 matches the release manifest it becomes
//!   the managed copy without a download ([`claude_adapter_binaries`] finds
//!   them). Codex and Pi adapters carry nothing the vendors publish a
//!   checksum for, so they are downloaded.
//! - [`RuntimeStore::adopt_opencode`]: the OpenCode Codeg downloaded itself to
//!   run it over ACP ([`downloaded_opencode`]) becomes the managed copy as it
//!   is, unless OpenCode is removed meanwhile. [`detect_or_adopt`] is
//!   [`detect`] with that step before it answers that there is nothing to run.
//!
//! # Seams the caller fills
//!
//! - [`Fetch`]: every network read ([`HttpFetch`] in production, fixture
//!   bytes in tests). [`Remembered`] asks for a document once for everybody
//!   who looks for a newer version.
//! - [`CompatPolicy`]: "is this version broken / supported" and the tested
//!   version. The signed compatibility manifest (B10) implements it;
//!   [`CatalogCompat`] is the catalog-only stand-in.
//! - [`SignatureVerifier`]: the OpenPGP check of Claude's `manifest.json.sig`
//!   against the catalog's pinned fingerprint (`ReleaseKey` in production).
//!   A release that doesn't pass isn't installed ([`SignatureError`]).
//!   Without one, an install verifies the sha256 only and its receipt says
//!   [`SignatureState::Unchecked`].
//!
//! # The user's own install
//!
//! Never changed here. [`update_command`] gives the "update mine" command
//! that matches how it was installed ([`install_method`]): `claude update`,
//! `brew upgrade …`, `winget upgrade …`, `npm install -g …` (Codex before
//! 0.126), `codex update`, `pi update` (Pi always, or Nix's command); none
//! for Nix otherwise or the Codex inside a desktop app, which update
//! elsewhere. [`RuntimeStore::available_update`] says whether a newer
//! release is out for it, by auto-upgrade's policy (readiness's
//! `Advisory::UpdateAvailable`); it needs no managed copy.
//!
//! Every launch of these CLIs should set [`Cli::launch_env`] (Claude's
//! `DISABLE_AUTOUPDATER=1`, Pi's `PI_SKIP_VERSION_CHECK=1`, OpenCode's
//! `OPENCODE_DISABLE_AUTOUPDATE=1`; Codex's app-server doesn't update itself)
//! so no copy replaces itself.
//!
//! [`BinarySource`]: codeg_protocol::agent::BinarySource

mod cli;
mod detect;
mod error;
mod fetch;
mod install;
mod openpgp;
mod platform;
mod remembered;
mod reminder;
mod shim;
mod store;
mod vendor;
mod version;

#[cfg(test)]
mod tests;

pub use cli::{CatalogCompat, Cli, CompatPolicy, SourceSetting};
#[cfg(not(windows))]
pub(crate) use detect::ask_login_shell_path;
pub use detect::{
    detect, forget_login_shell_path, login_shell_path, AgentDiagnostics, CliCandidate, CliOrigin,
    CliVerdict, DetectRequest, Detection, HostEnv, Resolved,
};
pub use error::StoreError;
pub(crate) use fetch::{client as download_client, error_chain};
pub use fetch::{Downloaded, Fetch, FetchError, HttpFetch, Transfer};
pub use install::{
    claude_adapter_binaries, detect_or_adopt, downloaded_opencode, has_old_adapter, AdapterBinary,
    ClaudeChannel, HeldBackReason, InstallContext, InstallPhase, InstallPlan, InstallPlanRoute,
    InstallPrerequisite, Installed, SignatureError, SignatureVerifier, UpgradeDecision,
};
pub(crate) use openpgp::ReleaseKey;
pub use platform::{Arch, Os, Platform};
pub use remembered::Remembered;
pub use reminder::{install_method, update_command, InstallMethod};
pub use store::{
    ActivePointer, FailedStart, GcReport, Receipt, RollBack, RuntimeStore, SignatureState,
    StartFailure,
};
pub use version::{parse_version_output, probe_version, VersionProbe};
