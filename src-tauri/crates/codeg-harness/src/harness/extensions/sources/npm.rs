//! npm packages (extensions plan §10.1 "npm", "凭据"; plan deltas D41).
//! Stream I2.
//!
//! - resolve: `GET <registry>/<name>` (scoped names as `@scope%2Fname`),
//!   the exact version, or the dist-tag (`latest` when none was written);
//!   gives `ResolvedSource::Npm { registry, package, version, tarball,
//!   integrity }`. A mirror missing the version is `NotFound` with a hint to
//!   switch back to the public registry. A version without a SHA-512
//!   `dist.integrity` (old packages carry only the SHA-1 `dist.shasum`) is
//!   refused: nothing is installed unchecked.
//! - fetch: downloads `dist.tarball` through `fetch::download` (bearer token
//!   of a private registry, only to its origin), checks `dist.integrity`
//!   (`fetch::check_sri`), unpacks the tarball's `package/` directory
//!   through `codeg_extension::unpack`, inspects it
//!   (`StagedPackage::inspect`, execute bits from the archive).
//! - check_update: an exact version is `Pinned`; a dist-tag is followed.
//! - The registry setting ([`NpmRegistrySettings`]) is a system setting in
//!   the database (key [`NPM_SETTINGS_KEY`]); the token is in Codeg's own
//!   secret store (`keyring_store::{set,get,delete}_secret` under
//!   `credentials::npm_registry_token_account(url)`), never in an
//!   extension's. [`DbNpmRegistry`] reads both for every request, so a
//!   change applies at once. The test override `CODEG_EXT_NPM_REGISTRY`
//!   wins over the setting.
//!
//! Inside the staging directory the tarball is downloaded to
//! `download.tgz` (removed once unpacked, or on failure) and the package is
//! unpacked into `pkg`, the package root. `CODEG_HARNESS=off` does not
//! touch this source (D39 as revised: only SRN is refused, by the installer's
//! `install::ensure_network_allowed`).

use std::cmp::Ordering;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::install::credentials::npm_registry_token_account;
use codeg_extension::install::source::is_npm_package_name;
use codeg_extension::install::{
    CredentialError, Integrity, NpmRegistryConfig, NpmRegistryProvider, NpmRegistrySettings,
    NpmSelector, ResolvedSource, Source, SourceContext, SourceError, SourceKind, SourceOverrides,
    SourceProvenance, SourceSpec, StagedPackage, UpdateCheck, NPM_PUBLIC_REGISTRY,
};
// CCR(K0b-rt-1): `NpmRegistryView` is in `codeg_extension::install::view`.
use codeg_extension::install::NpmRegistryView;
use codeg_extension::manifest::{HostCompat, PackageRules, PackageVersion};
use codeg_extension::settings::SecretValue;
use codeg_extension::tree_hash::ExecutableBits;
use codeg_extension::unpack::{unpack_archive_file, UnpackOptions};
use sea_orm::DatabaseConnection;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::super::{ExtensionsCtx, InstallError};
use super::fetch::{self, remove_quietly, run_blocking, FetchRequest};
use crate::db::service::app_metadata_service;

/// The system setting (`app_metadata`) holding [`NpmRegistrySettings`] as
/// JSON. Renaming it orphans the stored value.
pub const NPM_SETTINGS_KEY: &str = "extensions.npm_registry";

/// The directory of an npm tarball that is the package root.
const TARBALL_PACKAGE_DIR: &str = "package";

/// The download inside the staging directory.
const DOWNLOAD_FILE: &str = "download.tgz";

/// The package root inside the staging directory.
const PACKAGE_DIR: &str = "pkg";

/// The `Accept` of a packument request, as npm's own: the abbreviated
/// ("corgi") packument first, a fraction of the full one's size (no
/// readmes, no per-version manifests beyond what installing needs). It has
/// everything read here (`dist-tags`, `versions[*].dist.tarball` and
/// `.integrity`); a registry without it answers the full packument.
const PACKUMENT_ACCEPT: &str =
    "application/vnd.npm.install-v1+json; q=1.0, application/json; q=0.8, */*";

/// The npm source.
pub struct NpmSource {
    /// The registry and token to use, asked per request.
    pub registry: Arc<dyn NpmRegistryProvider>,
}

impl NpmSource {
    /// The source using `registry`.
    pub fn new(registry: Arc<dyn NpmRegistryProvider>) -> Self {
        Self { registry }
    }
}

#[async_trait]
impl Source for NpmSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Npm
    }

    async fn resolve(
        &self,
        spec: &SourceSpec,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        let SourceSpec::Npm { package, selector } = spec else {
            return Err(SourceError::InvalidSpec {
                message: format!("the npm source cannot resolve a {:?} source", spec.kind()),
            });
        };
        if !is_npm_package_name(package) {
            return Err(SourceError::InvalidSpec {
                message: format!("{package:?} is not an npm package name"),
            });
        }
        let config = self.registry.registry().await?;
        let packument = get_packument(&config, package, &ctx.cancel).await?;
        let resolved = resolve_in_packument(&packument, &config.url, package, selector)?;
        tracing::debug!(
            target: "codeg_lib::extensions::sources",
            registry = %config.url,
            package = %package,
            resolved = %resolved.label(),
            "resolved an npm package"
        );
        Ok(resolved)
    }

    async fn fetch(
        &self,
        _spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        if !matches!(resolved, ResolvedSource::Npm { .. }) {
            return Err(SourceError::InvalidSpec {
                message: format!("the npm source cannot fetch a {:?} source", resolved.kind()),
            });
        }
        let config = self.registry.registry().await?;
        let archive = staging.join(DOWNLOAD_FILE);
        let root = staging.join(PACKAGE_DIR);
        let outcome = stage(resolved, &config, &archive, &root, ctx).await;
        // The tarball is not part of the package: confirm commits the
        // unpacked tree. On failure the staging directory is left empty.
        remove_quietly(&archive).await;
        if outcome.is_err() {
            remove_quietly(&root).await;
        }
        outcome
    }

    async fn check_update(
        &self,
        provenance: &SourceProvenance,
        ctx: &SourceContext,
    ) -> Result<UpdateCheck, SourceError> {
        let SourceSpec::Npm { selector, .. } = &provenance.spec else {
            return Err(SourceError::InvalidSpec {
                message: format!(
                    "the npm source cannot check a {:?} source",
                    provenance.kind()
                ),
            });
        };
        if matches!(selector, NpmSelector::Exact { .. }) {
            return Ok(UpdateCheck::Pinned);
        }
        let ResolvedSource::Npm {
            version: installed, ..
        } = &provenance.resolved
        else {
            return Err(SourceError::InvalidSpec {
                message: "the install record of an npm package has no npm resolution".to_owned(),
            });
        };
        let now = self.resolve(&provenance.spec, ctx).await?;
        let latest = match &now {
            ResolvedSource::Npm { version, .. } => version.clone(),
            other => {
                return Err(SourceError::InvalidSpec {
                    message: format!("an npm spec resolved to a {:?} source", other.kind()),
                })
            }
        };
        if latest.cmp_precedence(installed) == Ordering::Greater {
            Ok(UpdateCheck::Available {
                version: Some(latest),
                resolved: Box::new(now),
            })
        } else {
            Ok(UpdateCheck::UpToDate)
        }
    }
}

// ---------------------------------------------------------------------------
// Resolving
// ---------------------------------------------------------------------------

/// Whether `registry` is npm's public registry.
fn is_public_registry(registry: &str) -> bool {
    registry
        .trim()
        .trim_end_matches('/')
        .eq_ignore_ascii_case(NPM_PUBLIC_REGISTRY)
}

/// `NotFound` with `message`, and on a mirror or private registry the hint
/// to switch back to the public one (mirrors may lack versions; the agent
/// installs pin the public registry for the same reason).
fn not_found(registry: &str, message: String) -> SourceError {
    if is_public_registry(registry) {
        SourceError::NotFound { message }
    } else {
        SourceError::NotFound {
            message: format!(
                "{message}. The registry {registry} may be a mirror that lacks it: \
                 switch the npm registry back to {NPM_PUBLIC_REGISTRY} in \"Extension sources\""
            ),
        }
    }
}

/// A registry's 401/403, pointing at where its token is set (E2E-A L2):
/// "Extension sources" → npm. `has_token`: one was sent and refused.
fn auth_required(error: SourceError, registry: &str, has_token: bool) -> SourceError {
    match error {
        SourceError::AuthRequired { host, .. } => SourceError::AuthRequired {
            host,
            hint: Some(if has_token {
                format!(
                    "the token set for the npm registry {registry} was refused; \
                     check it in \"Extension sources\""
                )
            } else {
                format!("set a token for the npm registry {registry} in \"Extension sources\"")
            }),
        },
        other => other,
    }
}

/// The packument's URL: `<registry>/<name>`, a scope's `/` written `%2F`.
fn packument_url(registry: &str, package: &str) -> String {
    format!(
        "{}/{}",
        registry.trim_end_matches('/'),
        package.replace('/', "%2F")
    )
}

/// `GET <registry>/<name>`, with the registry's token.
async fn get_packument(
    config: &NpmRegistryConfig,
    package: &str,
    cancel: &CancellationToken,
) -> Result<Value, SourceError> {
    // The name is appended to the base as text: a base without a host (or
    // with credentials) could turn the name into the request's host.
    validate_registry_url(&config.url).map_err(|message| SourceError::InvalidSpec { message })?;
    let url = packument_url(&config.url, package);
    fetch::get_json_accepting(
        &url,
        config.token.as_ref(),
        PACKUMENT_ACCEPT,
        fetch::METADATA_TIMEOUT,
        fetch::METADATA_CAP,
        cancel,
    )
    .await
    .map_err(|error| match error {
        SourceError::NotFound { .. } => not_found(
            &config.url,
            format!("the npm package {package} is not on {}", config.url),
        ),
        other => auth_required(other, &config.url, config.token.is_some()),
    })
}

/// The entry of `wanted` in a packument's `versions`: by its canonical text,
/// else by comparing every key parsed as a version.
fn find_version<'a>(
    versions: &'a Map<String, Value>,
    wanted: &PackageVersion,
) -> Option<(PackageVersion, &'a Value)> {
    if let Some(entry) = versions.get(&wanted.to_string()) {
        return Some((wanted.clone(), entry));
    }
    versions.iter().find_map(|(key, entry)| {
        let parsed = PackageVersion::parse(key).ok()?;
        if parsed == *wanted {
            Some((parsed, entry))
        } else {
            None
        }
    })
}

/// Whether an SRI string has a SHA-512 hash (what npm publishes for every
/// package since npm 5).
fn has_sha512(integrity: &str) -> bool {
    integrity.split_ascii_whitespace().any(|token| {
        token
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("sha512-"))
    })
}

/// Picks the version `selector` names out of `packument` and reads its
/// `dist`.
fn resolve_in_packument(
    packument: &Value,
    registry: &str,
    package: &str,
    selector: &NpmSelector,
) -> Result<ResolvedSource, SourceError> {
    let Some(versions) = packument.get("versions").and_then(Value::as_object) else {
        return Err(not_found(
            registry,
            format!("the npm package {package} has no published versions on {registry}"),
        ));
    };
    let (version, entry) = match selector {
        NpmSelector::Exact { version } => find_version(versions, version).ok_or_else(|| {
            not_found(
                registry,
                format!("{package}@{version} is not on the npm registry {registry}"),
            )
        })?,
        NpmSelector::Tag { tag } => {
            let target = packument
                .get("dist-tags")
                .and_then(|tags| tags.get(tag.as_str()))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    not_found(
                        registry,
                        format!("the npm package {package} has no dist-tag {tag:?} on {registry}"),
                    )
                })?;
            let wanted = PackageVersion::parse(target).map_err(|_| SourceError::Network {
                message: format!(
                    "the dist-tag {tag:?} of {package} on {registry} points at {target:?}, \
                     which is not a version"
                ),
            })?;
            find_version(versions, &wanted).ok_or_else(|| {
                not_found(
                    registry,
                    format!(
                        "{package}@{wanted} (dist-tag {tag:?}) is not on the npm registry {registry}"
                    ),
                )
            })?
        }
    };
    let dist = entry.get("dist");
    let tarball = dist
        .and_then(|dist| dist.get("tarball"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tarball| !tarball.is_empty())
        .ok_or_else(|| SourceError::Network {
            message: format!("{package}@{version} on {registry} has no dist.tarball"),
        })?;
    let integrity = dist
        .and_then(|dist| dist.get("integrity"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !has_sha512(integrity) {
        // An old package with only the SHA-1 `dist.shasum`: there is no
        // SHA-1 check here, and an unchecked package is never installed.
        return Err(SourceError::Integrity {
            expected: "a sha512 dist.integrity".to_owned(),
            actual: if integrity.is_empty() {
                format!("{package}@{version} has no sha512 integrity (no dist.integrity)")
            } else {
                format!("{package}@{version} has no sha512 integrity ({integrity})")
            },
        });
    }
    Ok(ResolvedSource::Npm {
        registry: registry.to_owned(),
        package: package.to_owned(),
        version,
        tarball: tarball.to_owned(),
        integrity: integrity.to_owned(),
    })
}

// ---------------------------------------------------------------------------
// Fetching
// ---------------------------------------------------------------------------

/// Whether two URLs have the same scheme, host and port.
fn same_origin(a: &str, b: &str) -> bool {
    match (Url::parse(a), Url::parse(b)) {
        (Ok(a), Ok(b)) => {
            a.scheme() == b.scheme()
                && a.host_str() == b.host_str()
                && a.port_or_known_default() == b.port_or_known_default()
        }
        _ => false,
    }
}

/// Downloads, checks and unpacks `resolved`; the caller cleans up.
async fn stage(
    resolved: &ResolvedSource,
    config: &NpmRegistryConfig,
    archive: &Path,
    root: &Path,
    ctx: &SourceContext,
) -> Result<StagedPackage, SourceError> {
    let ResolvedSource::Npm {
        registry,
        tarball,
        integrity,
        ..
    } = resolved
    else {
        return Err(SourceError::InvalidSpec {
            message: format!("the npm source cannot fetch a {:?} source", resolved.kind()),
        });
    };
    // The token goes only to the registry's own origin: a tarball on a CDN
    // elsewhere is fetched without it (and `fetch::download` drops it on a
    // redirect to another origin).
    let bearer = config
        .token
        .as_ref()
        .filter(|_| same_origin(tarball, &config.url));
    let downloaded = fetch::download(
        FetchRequest {
            url: tarball.as_str(),
            bearer,
            accept: None,
            dest: archive,
            max_bytes: None,
            stall_timeout: fetch::STALL_TIMEOUT,
            total_timeout: None,
        },
        &ctx.cancel,
    )
    .await
    .map_err(|error| match error {
        SourceError::NotFound { .. } => not_found(
            registry,
            format!("the tarball of {} is not on {registry}", resolved.label()),
        ),
        // Only the registry's own origin is the registry's token's business.
        other if same_origin(tarball, &config.url) => {
            auth_required(other, &config.url, bearer.is_some())
        }
        other => other,
    })?;
    fetch::check_sri(integrity, &downloaded)?;
    tracing::debug!(
        target: "codeg_lib::extensions::sources",
        bytes = downloaded.bytes,
        version = %resolved.label(),
        "downloaded an npm tarball"
    );
    let integrity = Integrity::NpmIntegrity {
        integrity: integrity.clone(),
    };
    let work = {
        let archive = archive.to_path_buf();
        let root = root.to_path_buf();
        let resolved = resolved.clone();
        let cancel = ctx.cancel.clone();
        let host = ctx.host.clone();
        let rules = ctx.rules.clone();
        move || unpack_and_inspect(&archive, &root, resolved, integrity, &cancel, &host, &rules)
    };
    run_blocking(root, work).await
}

/// Unpacks the tarball's `package/` directory into `root` and inspects it.
/// Blocking file I/O.
fn unpack_and_inspect(
    archive: &Path,
    root: &Path,
    resolved: ResolvedSource,
    integrity: Integrity,
    cancel: &CancellationToken,
    host: &HostCompat,
    rules: &PackageRules,
) -> Result<StagedPackage, SourceError> {
    let report = unpack_archive_file(
        archive,
        root,
        &UnpackOptions {
            subdir: Some(TARBALL_PACKAGE_DIR.to_owned()),
            cancel: Some(cancel.clone()),
            ..UnpackOptions::default()
        },
    )?;
    if cancel.is_cancelled() {
        return Err(SourceError::Cancelled);
    }
    StagedPackage::inspect(
        root,
        ExecutableBits::Listed(&report.executables),
        resolved,
        integrity,
        host,
        rules,
    )
}

// ---------------------------------------------------------------------------
// The registry setting and its token
// ---------------------------------------------------------------------------

/// The npm registry from the database setting and Codeg's secret store.
pub struct DbNpmRegistry {
    /// The database.
    pub db: DatabaseConnection,
    /// Test address overrides.
    pub overrides: SourceOverrides,
}

impl DbNpmRegistry {
    /// The registry configured in `db`.
    pub fn new(db: DatabaseConnection, overrides: SourceOverrides) -> Self {
        Self { db, overrides }
    }
}

#[async_trait]
impl NpmRegistryProvider for DbNpmRegistry {
    /// Reads the setting and the token of the registry in effect each time.
    /// A setting or a secret store that cannot be read is
    /// `CredentialError::Unreadable`, never "no token".
    async fn registry(&self) -> Result<NpmRegistryConfig, CredentialError> {
        let settings = stored_settings(&self.db)
            .await
            .map_err(|message| CredentialError::Unreadable { message })?;
        let url = settings.effective_url(&self.overrides);
        validate_registry_url(&url).map_err(|message| CredentialError::Unreadable { message })?;
        let token = read_token(&url)
            .await
            .map_err(|message| CredentialError::Unreadable { message })?;
        Ok(NpmRegistryConfig { url, token })
    }
}

/// The stored setting; the error is a message without secrets.
async fn stored_settings(db: &DatabaseConnection) -> Result<NpmRegistrySettings, String> {
    let raw = app_metadata_service::get_value(db, NPM_SETTINGS_KEY)
        .await
        .map_err(|error| format!("cannot read the npm registry setting: {error}"))?;
    match raw {
        None => Ok(NpmRegistrySettings::default()),
        Some(raw) => serde_json::from_str(&raw)
            .map_err(|error| format!("the stored npm registry setting is not valid: {error}")),
    }
}

/// The stored setting (missing = npm's public registry).
pub async fn load_settings(db: &DatabaseConnection) -> Result<NpmRegistrySettings, InstallError> {
    stored_settings(db)
        .await
        .map_err(|message| InstallError::Storage { message })
}

/// Stores the registry URL (`None`: back to the public registry). A URL
/// that is not `http(s)://` is `InvalidRequest`.
pub async fn set_registry(
    ctx: &Arc<ExtensionsCtx>,
    url: Option<String>,
) -> Result<(), InstallError> {
    set_registry_in(&ctx.db, url).await
}

/// Stores (or clears) the token of the registry in effect in Codeg's own
/// secret store (blocking keyring call off the async threads).
pub async fn set_token(
    ctx: &Arc<ExtensionsCtx>,
    token: Option<SecretValue>,
) -> Result<(), InstallError> {
    set_token_in(&ctx.db, &ctx.overrides, token).await
}

/// The registry part of the "extension sources" view.
pub async fn view(ctx: &Arc<ExtensionsCtx>) -> Result<NpmRegistryView, InstallError> {
    view_in(&ctx.db, &ctx.overrides).await
}

/// A registry URL as stored: `http(s)://host[/path]` without a trailing
/// `/`, no credentials (the token has its own field), no query or fragment
/// (the package name is appended to it).
fn check_registry_url(url: &str) -> Result<String, InstallError> {
    validate_registry_url(url).map_err(|message| InstallError::InvalidRequest { message })?;
    Ok(url.trim_end_matches('/').to_owned())
}

/// Why `url` cannot be a registry base (`None`: it can): `http(s)://` with a
/// host, no credentials, no query or fragment. Checked for every registry
/// in effect, the test override and an injected one included, before its
/// token is read or written or a package name is appended to it. The
/// message never echoes the URL (it may hold a credential).
fn validate_registry_url(url: &str) -> Result<(), String> {
    let invalid = |why: &str| format!("the npm registry must be an http(s) URL: {why}");
    let parsed = Url::parse(url).map_err(|error| invalid(&error.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(invalid(&format!("{}: is not supported", parsed.scheme())));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(invalid("it has no host"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(invalid(
            "it must not carry credentials; set the registry's token instead",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(invalid("it must not have a query or a fragment"));
    }
    Ok(())
}

async fn set_registry_in(db: &DatabaseConnection, url: Option<String>) -> Result<(), InstallError> {
    let url = match url.as_deref().map(str::trim).filter(|url| !url.is_empty()) {
        Some(url) => Some(check_registry_url(url)?),
        None => None,
    };
    let storage = |error: crate::db::error::DbError| InstallError::Storage {
        message: format!("cannot store the npm registry setting: {error}"),
    };
    match url {
        Some(url) if !is_public_registry(&url) => {
            let settings = NpmRegistrySettings {
                url: Some(url.clone()),
            };
            let json = serde_json::to_string(&settings).map_err(|error| InstallError::Storage {
                message: format!("cannot encode the npm registry setting: {error}"),
            })?;
            app_metadata_service::upsert_value(db, NPM_SETTINGS_KEY, &json)
                .await
                .map_err(storage)?;
            tracing::info!(
                target: "codeg_lib::extensions::sources",
                registry = %url,
                "npm registry set"
            );
        }
        // No URL, or the public registry written out: nothing stored.
        _ => {
            app_metadata_service::delete_value(db, NPM_SETTINGS_KEY)
                .await
                .map_err(storage)?;
            tracing::info!(
                target: "codeg_lib::extensions::sources",
                "npm registry set back to the public registry"
            );
        }
    }
    Ok(())
}

async fn set_token_in(
    db: &DatabaseConnection,
    overrides: &SourceOverrides,
    token: Option<SecretValue>,
) -> Result<(), InstallError> {
    let url = load_settings(db).await?.effective_url(overrides);
    validate_registry_url(&url).map_err(|message| InstallError::InvalidRequest { message })?;
    let account = npm_registry_token_account(&url);
    let value = token
        .map(|token| token.expose().trim().to_owned())
        .filter(|token| !token.is_empty());
    let stored = value.is_some();
    // The server's store (`tokens.json`) is rewritten whole by
    // `set_secret`/`delete_secret`, which read an unreadable file as empty:
    // read it the checked way first and refuse, rather than replace every
    // other credential in it with this one.
    let result = secret_blocking(move || Ok(write_token(&account, value.as_deref()))).await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(SecretFailure::Unreadable(message))) | Err(message) => {
            return Err(InstallError::Credential(CredentialError::Unreadable {
                message,
            }))
        }
        Ok(Err(SecretFailure::Write(error))) => {
            return Err(InstallError::Storage {
                message: format!("cannot store the token of the npm registry {url}: {error}"),
            })
        }
    }
    tracing::info!(
        target: "codeg_lib::extensions::sources",
        registry = %url,
        stored,
        "npm registry token changed"
    );
    Ok(())
}

async fn view_in(
    db: &DatabaseConnection,
    overrides: &SourceOverrides,
) -> Result<NpmRegistryView, InstallError> {
    let settings = load_settings(db).await?;
    let effective_url = settings.effective_url(overrides);
    validate_registry_url(&effective_url)
        .map_err(|message| InstallError::InvalidRequest { message })?;
    let token_set = read_token(&effective_url)
        .await
        .map_err(|message| InstallError::Credential(CredentialError::Unreadable { message }))?
        .is_some();
    Ok(NpmRegistryView {
        url: settings.url,
        effective_url,
        token_set,
    })
}

/// The token stored for `registry_url` (`Ok(None)`: none; `Err`: the store
/// would not say, which is not the same thing).
async fn read_token(registry_url: &str) -> Result<Option<SecretValue>, String> {
    let account = npm_registry_token_account(registry_url);
    let stored = secret_blocking(move || secret_store::get(&account)).await?;
    Ok(stored
        .filter(|token| !token.trim().is_empty())
        .map(SecretValue::new))
}

/// How a token write failed inside its blocking task.
enum SecretFailure {
    /// The store could not be read first (nothing was written).
    Unreadable(String),
    /// The write itself failed.
    Write(String),
}

/// Stores (`Some`) or removes the token under `account`, after reading the
/// store the checked way. Blocking: called through [`secret_blocking`].
fn write_token(account: &str, value: Option<&str>) -> Result<(), SecretFailure> {
    // Read first, the checked way, so an unreadable store is told apart
    // from a failed write. (The server's `set_secret`/`delete_secret` also
    // refuse to write over a store they cannot read, CCR I2-1.)
    secret_store::get(account).map_err(SecretFailure::Unreadable)?;
    let written = match value {
        Some(value) => secret_store::set(account, value),
        None => secret_store::delete(account),
    };
    written.map_err(SecretFailure::Write)
}

/// Runs a blocking secret store call off the async threads (the keychain
/// may prompt, Linux goes through D-Bus).
async fn secret_blocking<T, F>(work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(error) => Err(format!("the secret store task failed: {error}")),
    }
}

/// Codeg's own secret store (`keyring_store`'s named secrets: the OS
/// keyring on the desktop, the owner-only `tokens.json` on a server).
/// Blocking: called through [`secret_blocking`].
#[cfg(not(test))]
mod secret_store {
    pub fn get(name: &str) -> Result<Option<String>, String> {
        crate::keyring_store::get_secret(name)
    }

    pub fn set(name: &str, value: &str) -> Result<(), String> {
        crate::keyring_store::set_secret(name, value)
    }

    pub fn delete(name: &str) -> Result<(), String> {
        crate::keyring_store::delete_secret(name)
    }
}

/// Tests must never reach the developer's real login keychain (macOS would
/// prompt, CI has none): the test build keeps secrets in a process-local
/// map. Names can be made unreadable one by one (a denied keychain prompt,
/// an unreadable `tokens.json`), so tests running in parallel do not see
/// each other's failures.
#[cfg(test)]
mod secret_store {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Mutex, PoisonError};

    static VALUES: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    static UNREADABLE: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

    /// Makes reading `name` fail (or work again).
    pub fn set_unreadable(name: &str, unreadable: bool) {
        let mut names = UNREADABLE.lock().unwrap_or_else(PoisonError::into_inner);
        if unreadable {
            names.insert(name.to_owned());
        } else {
            names.remove(name);
        }
    }

    pub fn get(name: &str) -> Result<Option<String>, String> {
        if UNREADABLE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(name)
        {
            return Err("simulated keyring read failure".to_owned());
        }
        Ok(VALUES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned())
    }

    pub fn set(name: &str, value: &str) -> Result<(), String> {
        VALUES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), value.to_owned());
        Ok(())
    }

    pub fn delete(name: &str) -> Result<(), String> {
        VALUES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use axum::response::Response;
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;
    use codeg_extension::install::overrides::NPM_REGISTRY_ENV;
    use codeg_extension::testing::install::{minimal_manifest_json, FakeNpmRegistry};
    use serde_json::json;
    use sha2::{Digest, Sha512};

    use super::super::fetch::test_server::{
        bytes_reply, on_loopback, status_reply, Seen, TestServer,
    };
    use super::*;

    // -----------------------------------------------------------------------
    // A fake npm registry (FX turns it into a standalone service)
    // -----------------------------------------------------------------------

    /// What the fake registry serves.
    #[derive(Default)]
    struct RegistryState {
        /// When set, every request without `Authorization: Bearer <token>`
        /// is answered 401.
        token: Option<String>,
        /// Packuments by request path (`/@scope%2Fname`).
        packuments: BTreeMap<String, Value>,
        /// Tarballs by request path.
        tarballs: BTreeMap<String, Vec<u8>>,
    }

    /// A fake npm registry on `127.0.0.1:0`: packuments at `/<name>` (a
    /// scope's `/` as `%2F`), tarballs at `/<name>/-/<base>-<version>.tgz`,
    /// 404 for anything else. It also serves as a tarball CDN on its own.
    struct FakeRegistry {
        server: TestServer,
        state: Arc<Mutex<RegistryState>>,
    }

    fn answer(state: &Mutex<RegistryState>, seen: &Seen) -> Response {
        let state = state.lock().unwrap();
        if let Some(token) = &state.token {
            let expected = format!("Bearer {token}");
            if seen.header("authorization") != Some(expected.as_str()) {
                return status_reply(401, &[]);
            }
        }
        if let Some(packument) = state.packuments.get(seen.path()) {
            return bytes_reply(serde_json::to_vec(packument).unwrap());
        }
        if let Some(tarball) = state.tarballs.get(seen.path()) {
            return bytes_reply(tarball.clone());
        }
        status_reply(404, &[])
    }

    fn packument_path(package: &str) -> String {
        format!("/{}", package.replace('/', "%2F"))
    }

    fn tarball_path(package: &str, version: &str) -> String {
        let base = package.rsplit('/').next().unwrap_or(package);
        format!("/{package}/-/{base}-{version}.tgz")
    }

    impl FakeRegistry {
        /// A registry requiring `token` when given.
        async fn start(token: Option<&str>) -> Self {
            let state = Arc::new(Mutex::new(RegistryState {
                token: token.map(str::to_owned),
                ..RegistryState::default()
            }));
            let server = TestServer::start({
                let state = state.clone();
                move |seen: &Seen| answer(&state, seen)
            })
            .await;
            Self { server, state }
        }

        fn origin(&self) -> &str {
            &self.server.origin
        }

        fn seen(&self) -> Vec<Seen> {
            self.server.seen()
        }

        /// Serves `bytes` as the tarball of `package@version`; its URL.
        fn host_tarball(&self, package: &str, version: &str, bytes: Vec<u8>) -> String {
            let path = tarball_path(package, version);
            self.state
                .lock()
                .unwrap()
                .tarballs
                .insert(path.clone(), bytes);
            format!("{}{path}", self.origin())
        }

        /// Lists `package@version` in the packument with `dist`
        /// (`integrity` left out when `None`, as old packages have it).
        fn list(&self, package: &str, version: &str, tarball: &str, integrity: Option<&str>) {
            let mut state = self.state.lock().unwrap();
            let packument = state
                .packuments
                .entry(packument_path(package))
                .or_insert_with(|| json!({ "name": package, "dist-tags": {}, "versions": {} }));
            let mut dist = json!({
                "tarball": tarball,
                "shasum": "0123456789abcdef0123456789abcdef01234567"
            });
            if let Some(integrity) = integrity {
                dist["integrity"] = json!(integrity);
            }
            packument["versions"][version] = json!({
                "name": package,
                "version": version,
                "dist": dist
            });
        }

        /// Points `tag` at `version`.
        fn tag(&self, package: &str, tag: &str, version: &str) {
            let mut state = self.state.lock().unwrap();
            let packument = state
                .packuments
                .get_mut(&packument_path(package))
                .expect("package listed first");
            packument["dist-tags"][tag] = json!(version);
        }

        /// Hosts `bytes` here and lists it with its right integrity, tagged
        /// with `tags`; the tarball URL.
        fn publish(&self, package: &str, version: &str, bytes: Vec<u8>, tags: &[&str]) -> String {
            let integrity = sri(&bytes);
            let tarball = self.host_tarball(package, version, bytes);
            self.list(package, version, &tarball, Some(&integrity));
            for tag in tags {
                self.tag(package, tag, version);
            }
            tarball
        }
    }

    // -----------------------------------------------------------------------
    // Fixtures
    // -----------------------------------------------------------------------

    fn sri(bytes: &[u8]) -> String {
        format!("sha512-{}", STANDARD.encode(Sha512::digest(bytes)))
    }

    /// A tar.gz of regular files `(path, bytes, mode)`.
    fn tgz_of(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (name, bytes, mode) in files {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(bytes.len() as u64);
            header.set_mode(*mode);
            builder
                .append_data(&mut header, name, *bytes)
                .expect("append file");
        }
        builder
            .into_inner()
            .expect("finish tar")
            .finish()
            .expect("finish gzip")
    }

    fn manifest_bytes(id: &str, version: &str) -> Vec<u8> {
        let mut manifest = minimal_manifest_json(id);
        manifest["version"] = json!(version);
        serde_json::to_vec_pretty(&manifest).expect("manifest")
    }

    /// An npm tarball of a minimal package: `package/codeg-extension.json`
    /// and `package/README.md`.
    fn package_tgz(id: &str, version: &str) -> Vec<u8> {
        let manifest = manifest_bytes(id, version);
        tgz_of(&[
            ("package/codeg-extension.json", manifest.as_slice(), 0o644),
            ("package/README.md", b"# Board\n".as_slice(), 0o644),
        ])
    }

    fn exact(version: &str) -> NpmSelector {
        NpmSelector::Exact {
            version: PackageVersion::parse(version).expect("version"),
        }
    }

    fn tagged(tag: &str) -> NpmSelector {
        NpmSelector::Tag {
            tag: tag.to_owned(),
        }
    }

    fn spec(package: &str, selector: NpmSelector) -> SourceSpec {
        SourceSpec::Npm {
            package: package.to_owned(),
            selector,
        }
    }

    fn ctx() -> SourceContext {
        SourceContext::new(CancellationToken::new())
    }

    fn source_for(registry: &str, token: Option<&str>) -> NpmSource {
        NpmSource::new(Arc::new(FakeNpmRegistry::new(registry, token)))
    }

    /// `<base>/<name>`, empty.
    fn staging_in(base: &Path, name: &str) -> PathBuf {
        let staging = base.join(name);
        std::fs::create_dir_all(&staging).expect("staging");
        staging
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    fn version_of(resolved: &ResolvedSource) -> String {
        match resolved {
            ResolvedSource::Npm { version, .. } => version.to_string(),
            other => panic!("expected an npm resolution, got {other:?}"),
        }
    }

    fn provenance(spec: &SourceSpec, resolved: ResolvedSource) -> SourceProvenance {
        SourceProvenance {
            spec: spec.clone(),
            input: spec.to_string(),
            resolved,
        }
    }

    // -----------------------------------------------------------------------
    // Tests
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn npm_exact_version_resolves_and_is_pinned() {
        // §11.10 npm "确切版本": `npm:@acme/board@1.2.0` against a local fake
        // registry: Npm { version 1.2.0 }; check_update is Pinned; the
        // preview is not movable.
        on_loopback(async {
            let registry = FakeRegistry::start(None).await;
            let package = "@acme/board";
            let bytes = package_tgz("acme.board", "1.2.0");
            let integrity = sri(&bytes);
            let tarball = registry.publish(package, "1.2.0", bytes, &[]);
            registry.publish(
                package,
                "1.3.0",
                package_tgz("acme.board", "1.3.0"),
                &["latest"],
            );
            let source = source_for(registry.origin(), None);
            let spec = spec(package, exact("1.2.0"));

            let resolved = source.resolve(&spec, &ctx()).await.expect("resolve");
            assert_eq!(
                resolved,
                ResolvedSource::Npm {
                    registry: registry.origin().to_owned(),
                    package: package.to_owned(),
                    version: PackageVersion::parse("1.2.0").expect("version"),
                    tarball,
                    integrity: integrity.clone(),
                }
            );
            assert!(!resolved.is_movable(&spec));

            let base = tempfile::tempdir().expect("tempdir");
            let staging = staging_in(base.path(), "staging");
            let staged = source
                .fetch(&spec, &resolved, &staging, &ctx())
                .await
                .expect("fetch");
            assert_eq!(staged.manifest.version.to_string(), "1.2.0");
            assert_eq!(staged.resolved, resolved);
            assert_eq!(staged.integrity, Integrity::NpmIntegrity { integrity });

            let check = source
                .check_update(&provenance(&spec, resolved), &ctx())
                .await
                .expect("check");
            assert_eq!(check, UpdateCheck::Pinned);
        })
        .await;
    }

    #[tokio::test]
    async fn npm_dist_tag_resolves_and_follows_updates() {
        // §11.10 npm "dist-tag": `npm:@acme/board@next` (and no tag =
        // latest) resolves through dist-tags; moving the tag makes
        // check_update Available.
        on_loopback(async {
            let registry = FakeRegistry::start(None).await;
            let package = "@acme/board";
            registry.publish(
                package,
                "1.0.0",
                package_tgz("acme.board", "1.0.0"),
                &["latest"],
            );
            registry.publish(
                package,
                "2.0.0-beta.1",
                package_tgz("acme.board", "2.0.0-beta.1"),
                &["next"],
            );
            let source = source_for(registry.origin(), None);

            let next = spec(package, tagged("next"));
            let resolved_next = source.resolve(&next, &ctx()).await.expect("next");
            assert_eq!(version_of(&resolved_next), "2.0.0-beta.1");
            assert!(resolved_next.is_movable(&next));

            let latest = spec(package, NpmSelector::default());
            let installed = source.resolve(&latest, &ctx()).await.expect("latest");
            assert_eq!(version_of(&installed), "1.0.0");
            assert!(installed.is_movable(&latest));

            let record = provenance(&latest, installed);
            let check = source.check_update(&record, &ctx()).await.expect("check");
            assert_eq!(check, UpdateCheck::UpToDate);

            // A new release moves `latest`.
            registry.publish(
                package,
                "1.1.0",
                package_tgz("acme.board", "1.1.0"),
                &["latest"],
            );
            let moved = source.resolve(&latest, &ctx()).await.expect("moved");
            assert_eq!(version_of(&moved), "1.1.0");
            assert!(record.resolved.drifted(&moved));
            let check = source.check_update(&record, &ctx()).await.expect("check");
            assert_eq!(
                check,
                UpdateCheck::Available {
                    version: Some(PackageVersion::parse("1.1.0").expect("version")),
                    resolved: Box::new(moved),
                }
            );

            // A tag that does not exist.
            let missing = source
                .resolve(&spec(package, tagged("canary")), &ctx())
                .await;
            assert!(
                matches!(missing, Err(SourceError::NotFound { .. })),
                "{missing:?}"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn npm_integrity_mismatch_is_refused() {
        // §11.10 npm "integrity 不符": the tarball does not match
        // dist.integrity: `Integrity`, staging left empty.
        on_loopback(async {
            let registry = FakeRegistry::start(None).await;
            let package = "@acme/board";
            let served = package_tgz("acme.board", "1.0.0");
            let other = package_tgz("acme.other", "1.0.0");
            let tarball = registry.host_tarball(package, "1.0.0", served);
            registry.list(package, "1.0.0", &tarball, Some(&sri(&other)));
            registry.tag(package, "latest", "1.0.0");
            let source = source_for(registry.origin(), None);
            let spec = spec(package, exact("1.0.0"));
            let resolved = source.resolve(&spec, &ctx()).await.expect("resolve");

            let base = tempfile::tempdir().expect("tempdir");
            let staging = staging_in(base.path(), "staging");
            let outcome = source.fetch(&spec, &resolved, &staging, &ctx()).await;
            assert!(
                matches!(outcome, Err(SourceError::Integrity { .. })),
                "{outcome:?}"
            );
            assert!(listing(&staging).is_empty(), "{:?}", listing(&staging));
        })
        .await;
    }

    #[tokio::test]
    async fn npm_package_without_sha512_integrity_is_refused() {
        // An old package with only `dist.shasum` (SHA-1): refused at
        // resolve, never installed unchecked.
        on_loopback(async {
            let registry = FakeRegistry::start(None).await;
            let package = "old-board";
            let tarball =
                registry.host_tarball(package, "0.1.0", package_tgz("acme.board", "0.1.0"));
            registry.list(package, "0.1.0", &tarball, None);
            registry.tag(package, "latest", "0.1.0");
            let source = source_for(registry.origin(), None);
            let outcome = source
                .resolve(&spec(package, NpmSelector::default()), &ctx())
                .await;
            match outcome {
                Err(SourceError::Integrity { actual, .. }) => {
                    assert!(actual.contains("sha512"), "{actual}")
                }
                other => panic!("expected Integrity, got {other:?}"),
            }
        })
        .await;
    }

    #[tokio::test]
    async fn npm_private_registry_sends_the_token() {
        // §11.10 npm "私有 registry": a registry requiring
        // `Authorization: Bearer t`: with the token set, resolve and fetch
        // succeed; without it, `AuthRequired`; the token never shows in
        // errors.
        on_loopback(async {
            let token = "npm_private_token_4f2a9c";
            let registry = FakeRegistry::start(Some(token)).await;
            let package = "@acme/board";
            registry.publish(
                package,
                "1.0.0",
                package_tgz("acme.board", "1.0.0"),
                &["latest"],
            );
            let spec = spec(package, NpmSelector::default());

            let source = source_for(registry.origin(), Some(token));
            let resolved = source.resolve(&spec, &ctx()).await.expect("resolve");
            let base = tempfile::tempdir().expect("tempdir");
            let staging = staging_in(base.path(), "with-token");
            let staged = source
                .fetch(&spec, &resolved, &staging, &ctx())
                .await
                .expect("fetch");
            assert_eq!(staged.manifest.id.to_string(), "acme.board");
            let seen = registry.seen();
            assert_eq!(seen.len(), 2, "{seen:?}");
            let bearer = format!("Bearer {token}");
            for request in &seen {
                assert_eq!(request.header("authorization"), Some(bearer.as_str()));
            }

            let anonymous = source_for(registry.origin(), None);
            let outcome = anonymous.resolve(&spec, &ctx()).await;
            assert!(
                matches!(outcome, Err(SourceError::AuthRequired { .. })),
                "{outcome:?}"
            );

            let wrong = source_for(registry.origin(), Some("npm_wrong_token_77d1"));
            match wrong.resolve(&spec, &ctx()).await {
                Err(error) => {
                    assert!(
                        matches!(error, SourceError::AuthRequired { .. }),
                        "{error:?}"
                    );
                    let shown = format!("{error} {error:?}");
                    assert!(!shown.contains("npm_wrong_token_77d1"), "{shown}");
                    assert!(!shown.contains(token), "{shown}");
                }
                Ok(resolved) => panic!("a wrong token resolved {resolved:?}"),
            }
            // A fetch with the token taken away fails the same way.
            let staging = staging_in(base.path(), "without-token");
            let outcome = anonymous.fetch(&spec, &resolved, &staging, &ctx()).await;
            assert!(
                matches!(outcome, Err(SourceError::AuthRequired { .. })),
                "{outcome:?}"
            );
            assert!(listing(&staging).is_empty(), "{:?}", listing(&staging));
        })
        .await;
    }

    #[tokio::test]
    async fn npm_auth_errors_point_to_the_token_setting() {
        // E2E-A L2: a private registry's 401 says where the token is set
        // ("Extension sources"), and a refused token says it was refused.
        on_loopback(async {
            let token = "npm_private_token_51ab0e";
            let registry = FakeRegistry::start(Some(token)).await;
            let package = "@acme/board";
            registry.publish(
                package,
                "1.0.0",
                package_tgz("acme.board", "1.0.0"),
                &["latest"],
            );
            let spec = spec(package, NpmSelector::default());

            let missing = source_for(registry.origin(), None)
                .resolve(&spec, &ctx())
                .await
                .expect_err("no token");
            assert_eq!(missing.code(), "authRequired");
            let shown = missing.to_string();
            assert!(shown.contains("needs an account"), "{shown}");
            assert!(shown.contains("set a token"), "{shown}");
            assert!(shown.contains("\"Extension sources\""), "{shown}");

            let refused = source_for(registry.origin(), Some("npm_wrong_token_0b9e"))
                .resolve(&spec, &ctx())
                .await
                .expect_err("wrong token");
            let shown = refused.to_string();
            assert!(shown.contains("was refused"), "{shown}");
            assert!(!shown.contains("npm_wrong_token_0b9e"), "{shown}");
        })
        .await;
    }

    #[tokio::test]
    async fn npm_token_is_not_sent_to_a_tarball_on_another_origin() {
        on_loopback(async {
            let token = "npm_private_token_c0ffee";
            let registry = FakeRegistry::start(Some(token)).await;
            let cdn = FakeRegistry::start(None).await;
            let package = "@acme/board";
            let bytes = package_tgz("acme.board", "1.0.0");
            let integrity = sri(&bytes);
            let tarball = cdn.host_tarball(package, "1.0.0", bytes);
            registry.list(package, "1.0.0", &tarball, Some(&integrity));
            registry.tag(package, "latest", "1.0.0");

            let source = source_for(registry.origin(), Some(token));
            let spec = spec(package, NpmSelector::default());
            let resolved = source.resolve(&spec, &ctx()).await.expect("resolve");
            let base = tempfile::tempdir().expect("tempdir");
            let staging = staging_in(base.path(), "staging");
            source
                .fetch(&spec, &resolved, &staging, &ctx())
                .await
                .expect("fetch");

            let bearer = format!("Bearer {token}");
            let to_registry = registry.seen();
            assert_eq!(to_registry.len(), 1, "{to_registry:?}");
            assert_eq!(
                to_registry[0].header("authorization"),
                Some(bearer.as_str())
            );
            let to_cdn = cdn.seen();
            assert_eq!(to_cdn.len(), 1, "{to_cdn:?}");
            assert_eq!(to_cdn[0].header("authorization"), None);
        })
        .await;
    }

    #[tokio::test]
    async fn npm_scoped_names_are_encoded() {
        on_loopback(async {
            let registry = FakeRegistry::start(None).await;
            registry.publish(
                "@acme/board",
                "1.0.0",
                package_tgz("acme.board", "1.0.0"),
                &["latest"],
            );
            let source = source_for(registry.origin(), None);
            source
                .resolve(&spec("@acme/board", NpmSelector::default()), &ctx())
                .await
                .expect("resolve");
            let paths: Vec<String> = registry
                .seen()
                .iter()
                .map(|seen| seen.path().to_owned())
                .collect();
            assert_eq!(paths, vec!["/@acme%2Fboard".to_owned()]);
            assert_eq!(
                registry.seen()[0].header("accept"),
                Some(PACKUMENT_ACCEPT),
                "the abbreviated packument is asked for"
            );

            // A name npm would not accept is refused before any request.
            let outcome = source
                .resolve(&spec("../evil", NpmSelector::default()), &ctx())
                .await;
            assert!(
                matches!(outcome, Err(SourceError::InvalidSpec { .. })),
                "{outcome:?}"
            );
            assert_eq!(registry.seen().len(), 1);
        })
        .await;
    }

    #[tokio::test]
    async fn npm_package_root_is_the_package_directory() {
        // The tarball's `package/` directory is the package root
        // (`codeg-extension.json` directly in it); other top-level entries
        // are ignored.
        on_loopback(async {
            let registry = FakeRegistry::start(None).await;
            let package = "@acme/board";
            let manifest = manifest_bytes("acme.board", "1.0.0");
            let bytes = tgz_of(&[
                ("package/codeg-extension.json", manifest.as_slice(), 0o644),
                ("package/bin/run.sh", b"#!/bin/sh\n".as_slice(), 0o755),
                ("package/README.md", b"# Board\n".as_slice(), 0o644),
                ("other/notes.txt", b"not the package".as_slice(), 0o644),
                ("stray.txt", b"not the package".as_slice(), 0o644),
            ]);
            registry.publish(package, "1.0.0", bytes, &["latest"]);
            let source = source_for(registry.origin(), None);
            let spec = spec(package, NpmSelector::default());
            let resolved = source.resolve(&spec, &ctx()).await.expect("resolve");

            let base = tempfile::tempdir().expect("tempdir");
            let staging = staging_in(base.path(), "staging");
            let staged = source
                .fetch(&spec, &resolved, &staging, &ctx())
                .await
                .expect("fetch");
            assert_eq!(staged.root, staging.join(PACKAGE_DIR));
            assert_eq!(listing(&staging), vec![PACKAGE_DIR.to_owned()]);
            assert_eq!(
                listing(&staged.root),
                vec![
                    "README.md".to_owned(),
                    "bin".to_owned(),
                    "codeg-extension.json".to_owned()
                ]
            );
            assert!(staged.executables.contains("bin/run.sh"));
            assert!(!staged.executables.contains("README.md"));
            assert_eq!(staged.manifest.id.to_string(), "acme.board");

            // A tarball without `package/` has no package root.
            let wrapped = tgz_of(&[("board/codeg-extension.json", manifest.as_slice(), 0o644)]);
            registry.publish(package, "1.0.1", wrapped, &["latest"]);
            let resolved = source.resolve(&spec, &ctx()).await.expect("resolve");
            let staging = staging_in(base.path(), "no-package-dir");
            let outcome = source.fetch(&spec, &resolved, &staging, &ctx()).await;
            assert!(
                matches!(outcome, Err(SourceError::Unpack(_))),
                "{outcome:?}"
            );
            assert!(listing(&staging).is_empty(), "{:?}", listing(&staging));
        })
        .await;
    }

    #[tokio::test]
    async fn npm_mirror_missing_version_suggests_the_public_registry() {
        // A mirror answering 404 for the version: NotFound whose message
        // names the public registry.
        on_loopback(async {
            let mirror = FakeRegistry::start(None).await;
            let package = "@acme/board";
            mirror.publish(
                package,
                "1.0.0",
                package_tgz("acme.board", "1.0.0"),
                &["latest"],
            );
            let source = source_for(mirror.origin(), None);

            // The packument lacks the version.
            match source.resolve(&spec(package, exact("1.2.0")), &ctx()).await {
                Err(SourceError::NotFound { message }) => {
                    assert!(message.contains(NPM_PUBLIC_REGISTRY), "{message}");
                    assert!(message.contains("1.2.0"), "{message}");
                }
                other => panic!("expected NotFound, got {other:?}"),
            }
            // The mirror answers 404 for the whole package.
            match source
                .resolve(&spec("@acme/missing", NpmSelector::default()), &ctx())
                .await
            {
                Err(SourceError::NotFound { message }) => {
                    assert!(message.contains(NPM_PUBLIC_REGISTRY), "{message}");
                }
                other => panic!("expected NotFound, got {other:?}"),
            }
        })
        .await;
    }

    #[tokio::test]
    async fn npm_registry_setting_round_trips_and_override_wins() {
        // set_registry(Some(mirror)) → view shows it as effective; with
        // CODEG_EXT_NPM_REGISTRY in the overrides the override is effective.
        let db = crate::db::test_helpers::fresh_in_memory_db().await.conn;
        let none = SourceOverrides::default();

        let view = view_in(&db, &none).await.expect("view");
        assert_eq!(view.url, None);
        assert_eq!(view.effective_url, NPM_PUBLIC_REGISTRY);

        let mirror = "https://npm.round-trip.example/registry";
        set_registry_in(&db, Some(format!("  {mirror}/ ")))
            .await
            .expect("set registry");
        assert_eq!(
            load_settings(&db).await.expect("load"),
            NpmRegistrySettings {
                url: Some(mirror.to_owned())
            }
        );
        let view = view_in(&db, &none).await.expect("view");
        assert_eq!(view.url.as_deref(), Some(mirror));
        assert_eq!(view.effective_url, mirror);
        assert!(!view.token_set);

        set_token_in(&db, &none, Some(SecretValue::new("npm_round_trip_token")))
            .await
            .expect("set token");
        assert!(view_in(&db, &none).await.expect("view").token_set);
        let config = DbNpmRegistry::new(db.clone(), none.clone())
            .registry()
            .await
            .expect("registry");
        assert_eq!(config.url, mirror);
        assert_eq!(
            config.token.as_ref().map(SecretValue::expose),
            Some("npm_round_trip_token")
        );

        // The override wins; the token belongs to the mirror, not to it.
        let fake = "http://127.0.0.1:9";
        let overrides = SourceOverrides::from_lookup(|name| {
            (name == NPM_REGISTRY_ENV).then(|| fake.to_owned())
        });
        let view = view_in(&db, &overrides).await.expect("view");
        assert_eq!(view.url.as_deref(), Some(mirror));
        assert_eq!(view.effective_url, fake);
        assert!(!view.token_set);
        let config = DbNpmRegistry::new(db.clone(), overrides.clone())
            .registry()
            .await
            .expect("registry");
        assert_eq!(config.url, fake);
        assert!(config.token.is_none());
        // A token set under the override is the override's, not the mirror's.
        set_token_in(
            &db,
            &overrides,
            Some(SecretValue::new("npm_override_token")),
        )
        .await
        .expect("set override token");
        assert!(view_in(&db, &overrides).await.expect("view").token_set);
        let config = DbNpmRegistry::new(db.clone(), none.clone())
            .registry()
            .await
            .expect("registry");
        assert_eq!(
            config.token.as_ref().map(SecretValue::expose),
            Some("npm_round_trip_token")
        );
        set_token_in(&db, &overrides, None)
            .await
            .expect("clear override token");
        assert!(!view_in(&db, &overrides).await.expect("view").token_set);
        assert!(view_in(&db, &none).await.expect("view").token_set);

        // An override that is not a usable registry base is refused before
        // any token is read or written.
        let unusable = SourceOverrides::from_lookup(|name| {
            (name == NPM_REGISTRY_ENV).then(|| "https://me:pw@npm.example".to_owned())
        });
        assert_eq!(
            unusable.npm_registry.as_deref(),
            Some("https://me:pw@npm.example")
        );
        let outcome = DbNpmRegistry::new(db.clone(), unusable.clone())
            .registry()
            .await;
        assert!(
            matches!(outcome, Err(CredentialError::Unreadable { .. })),
            "{outcome:?}"
        );
        let outcome = view_in(&db, &unusable).await;
        assert!(
            matches!(outcome, Err(InstallError::InvalidRequest { .. })),
            "{outcome:?}"
        );
        let outcome = set_token_in(&db, &unusable, Some(SecretValue::new("x"))).await;
        assert!(
            matches!(outcome, Err(InstallError::InvalidRequest { .. })),
            "{outcome:?}"
        );
        let source = NpmSource::new(Arc::new(FakeNpmRegistry::new("https://", None)));
        let outcome = source
            .resolve(&spec("@acme/board", NpmSelector::default()), &ctx())
            .await;
        assert!(
            matches!(outcome, Err(SourceError::InvalidSpec { .. })),
            "{outcome:?}"
        );

        // Clearing the token, then the registry.
        set_token_in(&db, &none, None).await.expect("clear token");
        assert!(!view_in(&db, &none).await.expect("view").token_set);
        set_registry_in(&db, None).await.expect("clear registry");
        let view = view_in(&db, &none).await.expect("view");
        assert_eq!(view.url, None);
        assert_eq!(view.effective_url, NPM_PUBLIC_REGISTRY);

        // The public registry written out is stored as "none".
        set_registry_in(&db, Some(format!("{NPM_PUBLIC_REGISTRY}/")))
            .await
            .expect("public");
        assert_eq!(load_settings(&db).await.expect("load").url, None);

        // Not an http(s) URL, or one carrying credentials.
        for bad in [
            "ftp://npm.example",
            "npm.example",
            "https://me:secret@npm.example",
            "https://npm.example/?token=x",
        ] {
            let outcome = set_registry_in(&db, Some(bad.to_owned())).await;
            match outcome {
                Err(InstallError::InvalidRequest { message }) => {
                    assert!(!message.contains("secret"), "{message}");
                }
                other => panic!("{bad}: expected InvalidRequest, got {other:?}"),
            }
        }
        assert_eq!(load_settings(&db).await.expect("load").url, None);
    }

    #[tokio::test]
    async fn npm_unreadable_token_store_is_an_error() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await.conn;
        let none = SourceOverrides::default();
        let registry = "https://npm.unreadable.example";
        set_registry_in(&db, Some(registry.to_owned()))
            .await
            .expect("set registry");
        let account = npm_registry_token_account(registry);
        secret_store::set_unreadable(&account, true);

        let outcome = DbNpmRegistry::new(db.clone(), none.clone())
            .registry()
            .await;
        let view = view_in(&db, &none).await;
        // A write refuses too, instead of replacing an unreadable store.
        let write = set_token_in(&db, &none, Some(SecretValue::new("npm_unwritten_token"))).await;
        let clear = set_token_in(&db, &none, None).await;
        secret_store::set_unreadable(&account, false);

        for outcome in [&write, &clear] {
            assert!(
                matches!(
                    outcome,
                    Err(InstallError::Credential(CredentialError::Unreadable { .. }))
                ),
                "{outcome:?}"
            );
        }

        assert!(
            matches!(outcome, Err(CredentialError::Unreadable { .. })),
            "{outcome:?}"
        );
        assert!(
            matches!(
                view,
                Err(InstallError::Credential(CredentialError::Unreadable { .. }))
            ),
            "{view:?}"
        );
        // Readable again: no token, not an error.
        let config = DbNpmRegistry::new(db, none)
            .registry()
            .await
            .expect("registry");
        assert!(config.token.is_none());
    }
}
