//! The install side's contract (plan §10, §11.4.1 "安装", "备份接口").
//!
//! The installer itself lives in `codeg-harness` (`harness/extensions`,
//! stream I0) and the sources next to it (I1–I5); the root crate injects the
//! GitHub credentials. What they agree on is here:
//!
//! - [`record`]: the install records file (`records.json`), its states (stop
//!   intent, suspension, "settings need repair"), the development link record
//!   and the status a list row shows;
//! - [`source`]: [`SourceSpec`] and the parsing of what the user types,
//!   [`ResolvedSource`], [`StagedPackage`], and the [`Source`] and
//!   [`SourceRegistry`] traits;
//! - [`credentials`]: [`GitCredentialProvider`] and the npm registry's
//!   configuration;
//! - [`srn`]: the extension fields of SRN's answers;
//! - [`index`]: the HTTPS index file format;
//! - [`backup`]: what backup and restore (stream BK) need from the installer;
//! - [`overrides`]: test-only source address overrides;
//! - [`view`]: what the management interface shows (list rows, detail page,
//!   update checks, the "extension sources" settings, index listings).

pub mod backup;
pub mod credentials;
pub mod index;
pub mod overrides;
pub mod record;
pub mod source;
pub mod srn;
pub mod view;

pub use backup::{
    BackupError, CleanupFailure, CleanupReplay, ExtensionsBackup, ExtensionsLockGuard,
    SnapshotEntry, SnapshotEntryKind, SnapshotManifest,
};
pub use credentials::{
    CredentialError, GitCredential, GitCredentialProvider, NoGitCredentials, NpmRegistryConfig,
    NpmRegistryProvider, NpmRegistrySettings, PublicNpmRegistry, NPM_PUBLIC_REGISTRY,
};
pub use index::{
    entry_spec, parse_index, IndexEntry, IndexError, IndexFile, IndexSource, IndexSubscription,
    IndexVersion, INDEX_FORMAT,
};
pub use overrides::SourceOverrides;
pub use record::{
    now_ms, web_origin, DevLinkRecord, ExtensionStatus, InstallChannel, InstallRecord,
    InstallRecords, PreviousRevision, SettingsBinding, SettingsRepair, StopIntent, Suspension,
    SuspensionReason, RECORDS_FORMAT,
};
pub use source::{
    parse_source_input, GitRefResolution, IndexExpectation, Integrity, NpmSelector, ReleaseAsset,
    ResolvedSource, Source, SourceContext, SourceError, SourceKind, SourceParseError,
    SourceProvenance, SourceRegistry, SourceSpec, StagedPackage, UpdateCheck,
};
pub use srn::{
    extensions_config, official_consent_agrees, PackageSize, SrnExtensionInfo, SrnExtensionState,
    SrnExtensionsConfig, EXTENSION_LIMIT_CEILINGS,
};
pub use view::{
    DevLinkView, ExtensionDetail, ExtensionListItem, ExtensionSourcesView, ExtensionUpdateStatus,
    GithubHostView, IndexListing, IndexListingEntry, IndexStatus, IntegrityView, NpmRegistryView,
    SrnItemView,
};
