//! GitHub and GitHub Enterprise repositories (extensions plan §10.1
//! "GitHub", "凭据"; plan deltas D20, D40). Stream I3.
//!
//! - Credentials: `GitCredentialProvider::credential_for(host)` before
//!   every API request and every download. `Ok(None)` → anonymous
//!   (rate-limited; the error suggests adding an account); an `Err` (an
//!   account whose token cannot be read) fails, never falls back to
//!   anonymous (D40). A private repository without an account answers 404,
//!   reported as `AuthRequired`.
//! - API base: the credential's `api_base`, else
//!   `credentials::github_api_base(host, overrides)` (which applies the test
//!   override `CODEG_EXT_GITHUB_API_BASE` for github.com, D29). An
//!   account's token goes only to its own API's origin: the override never
//!   replaces an account's API, so a debug build never sends a stored token
//!   to it.
//! - Source tarballs: anonymous github.com downloads from
//!   `overrides.codeload_base()` (`/{owner}/{repo}/tar.gz/{sha}`, no token);
//!   with an account, or on Enterprise, from the API's
//!   `/repos/{owner}/{repo}/tarball/{sha}`, which redirects to a signed
//!   address of another origin (the token is dropped on that hop).
//! - resolve: the repository first (`GET /repos/{o}/{r}`: the default
//!   branch, and a private repository's 404); then a 40-hex ref is a commit
//!   (`git/commits/{sha}` confirms it), any other ref a branch
//!   (`git/ref/heads/…`) or else a tag (`git/ref/tags/…`, annotated tags
//!   followed to their commit); no ref → the latest release when it has a
//!   [`RELEASE_ASSET_NAME`] asset (not for a subdirectory spec), else the
//!   default branch.
//! - fetch: the source tarball of exactly that commit (top directory
//!   `<repo>-<sha>/` stripped, then the subdirectory), or the release asset
//!   (its SHA-256 computed and recorded; a single top directory holding the
//!   manifest is entered); unpacked through `codeg_extension::unpack` into
//!   `<staging>/pkg`, the download removed afterwards.
//! - check_update: tag or SHA → `Pinned` (no request); branch, default
//!   branch, latest release → resolve the spec again and compare.
//!
//! `CODEG_HARNESS=off` does not touch this source (D39 as revised: only
//! SRN is refused, by the installer's `install::ensure_network_allowed`).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::install::credentials::github_api_base;
use codeg_extension::install::source::GITHUB_HOST;
use codeg_extension::install::{
    GitCredential, GitCredentialProvider, GitRefResolution, InstallRecords, Integrity,
    ReleaseAsset, ResolvedSource, Source, SourceContext, SourceError, SourceKind, SourceOverrides,
    SourceProvenance, SourceSpec, StagedPackage, UpdateCheck,
};
// CCR(K0b-rt-1): `GithubHostView` is in `codeg_extension::install::view`.
use codeg_extension::install::GithubHostView;
use codeg_extension::manifest::MANIFEST_FILE_NAME;
use codeg_extension::settings::SecretValue;
use codeg_extension::tree_hash::ExecutableBits;
use codeg_extension::unpack::{
    common_top_dir, list_archive_entries, unpack_archive_file, UnpackOptions,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::super::store::load_records;
use super::super::{ExtensionsCtx, InstallError};
use super::fetch::{
    self, remove_quietly, run_blocking, FetchRequest, METADATA_CAP, METADATA_TIMEOUT, STALL_TIMEOUT,
};

/// The release asset preferred over the source tarball when no ref is
/// given.
pub const RELEASE_ASSET_NAME: &str = "codeg-extension.zip";

/// The package root inside the staging directory.
const PACKAGE_DIR: &str = "pkg";

/// The source tarball's download inside the staging directory (removed once
/// unpacked).
const TARBALL_FILE: &str = "download.tar.gz";

/// The release asset's download inside the staging directory (removed once
/// unpacked).
const ASSET_FILE: &str = "asset.zip";

/// The `Accept` header that makes the API's asset URL send the file instead
/// of its JSON description.
const ASSET_ACCEPT: &str = "application/octet-stream";

/// How many annotated tags are followed from a tag ref to its commit (a tag
/// of a tag is legal; a longer chain is refused).
const MAX_TAG_DEPTH: usize = 4;

/// Added to a private repository's "needs an account" without one.
const AUTH_HINT: &str = "add a GitHub account for this host in Codeg's forge settings";

/// Added to a rate limit hit without an account.
const ACCOUNT_HINT: &str =
    "GitHub limits requests without an account; add a GitHub account for this host in Codeg's forge settings";

/// The GitHub source.
pub struct GithubSource {
    /// Accounts by host.
    pub credentials: Arc<dyn GitCredentialProvider>,
    /// Test address overrides.
    pub overrides: SourceOverrides,
}

impl GithubSource {
    /// The source using `credentials`.
    pub fn new(credentials: Arc<dyn GitCredentialProvider>, overrides: SourceOverrides) -> Self {
        Self {
            credentials,
            overrides,
        }
    }

    /// The account and API base for `host` (lowercase). An account whose
    /// token cannot be read is an error, never anonymous access (D40).
    async fn access(&self, host: &str) -> Result<Access, SourceError> {
        let host = host.trim().to_ascii_lowercase();
        let credential = self.credentials.credential_for(&host).await?;
        // An account's own API base, never the test override: the token is
        // sent to that origin.
        let api_base = credential
            .as_ref()
            .map(|credential| credential.api_base.trim().trim_end_matches('/'))
            .filter(|base| !base.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| github_api_base(&host, &self.overrides));
        Ok(Access {
            host,
            api_base,
            credential,
        })
    }
}

#[async_trait]
impl Source for GithubSource {
    fn kind(&self) -> SourceKind {
        SourceKind::Github
    }

    async fn resolve(
        &self,
        spec: &SourceSpec,
        ctx: &SourceContext,
    ) -> Result<ResolvedSource, SourceError> {
        let target = Target::of(spec)?;
        let (owner, repo) = (target.owner, target.repo);
        let api = RepoApi {
            source: self,
            host: target.host.clone(),
            owner,
            repo,
            cancel: &ctx.cancel,
        };
        // The repository first: a private one answers 404 to anonymous
        // requests (told apart from a missing ref), and it names the
        // default branch.
        let default_branch = api.default_branch().await?;
        let (git_ref, commit, asset) = match target.git_ref {
            Some(git_ref) if is_commit_sha(git_ref) => {
                let commit = api.confirm_commit(&git_ref.to_ascii_lowercase()).await?;
                (GitRefResolution::Commit, commit, None)
            }
            Some(git_ref) => {
                if let Some(commit) = api.ref_commit(RefKind::Branch, git_ref).await? {
                    (
                        GitRefResolution::Branch {
                            name: git_ref.to_owned(),
                        },
                        commit,
                        None,
                    )
                } else if let Some(commit) = api.ref_commit(RefKind::Tag, git_ref).await? {
                    (
                        GitRefResolution::Tag {
                            name: git_ref.to_owned(),
                        },
                        commit,
                        None,
                    )
                } else {
                    return Err(SourceError::NotFound {
                        message: format!("{} has no branch or tag {git_ref:?}", api.name()),
                    });
                }
            }
            None => {
                // A release asset is the repository's one built package; a
                // spec naming a subdirectory asks for that directory's
                // source instead.
                let release = if target.subdir.is_none() {
                    api.latest_release().await?
                } else {
                    None
                };
                match release {
                    Some(Release {
                        tag,
                        asset: Some(asset),
                    }) => {
                        let commit = api
                            .ref_commit(RefKind::Tag, &tag)
                            .await?
                            .ok_or_else(|| SourceError::NotFound {
                                message: format!(
                                    "the latest release of {owner}/{repo} names tag {tag:?}, which does not exist"
                                ),
                            })?;
                        (GitRefResolution::LatestRelease { tag }, commit, Some(asset))
                    }
                    _ => {
                        let commit = api
                            .ref_commit(RefKind::Branch, &default_branch)
                            .await?
                            .ok_or_else(|| SourceError::NotFound {
                                message: format!(
                                    "{} has no default branch {default_branch:?}",
                                    api.name()
                                ),
                            })?;
                        (
                            GitRefResolution::DefaultBranch {
                                name: default_branch,
                            },
                            commit,
                            None,
                        )
                    }
                }
            }
        };
        tracing::debug!(
            target: "codeg_lib::extensions::sources",
            host = %api.host,
            owner = %owner,
            repo = %repo,
            commit = %commit,
            release_asset = asset.is_some(),
            "resolved a GitHub source"
        );
        Ok(ResolvedSource::Github {
            host: api.host.clone(),
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            subdir: target.subdir.cloned(),
            git_ref,
            commit,
            asset,
        })
    }

    async fn fetch(
        &self,
        spec: &SourceSpec,
        resolved: &ResolvedSource,
        staging: &Path,
        ctx: &SourceContext,
    ) -> Result<StagedPackage, SourceError> {
        if spec.kind() != SourceKind::Github {
            return Err(SourceError::InvalidSpec {
                message: format!("the GitHub source cannot fetch a {:?} source", spec.kind()),
            });
        }
        let ResolvedSource::Github {
            host,
            owner,
            repo,
            subdir,
            commit,
            asset,
            ..
        } = resolved
        else {
            return Err(SourceError::InvalidSpec {
                message: format!(
                    "the GitHub source cannot fetch a {:?} source",
                    resolved.kind()
                ),
            });
        };
        check_repository(owner, repo)?;
        if !is_commit_sha(commit) {
            return Err(SourceError::InvalidSpec {
                message: format!("{commit:?} is not a commit SHA"),
            });
        }
        // Asked right before the download (D40: an unusable account fails
        // here, nothing goes out anonymously).
        let access = self.access(host).await?;
        let root = staging.join(PACKAGE_DIR);
        let (download, outcome) = match asset {
            Some(asset) => {
                let download = staging.join(ASSET_FILE);
                let outcome = stage_asset(&access, asset, resolved, &download, &root, ctx).await;
                (download, outcome)
            }
            None => {
                let download = staging.join(TARBALL_FILE);
                let url = source_tarball_url(
                    &access.host,
                    &access.api_base,
                    access.credential.is_some(),
                    &self.overrides,
                    owner,
                    repo,
                    &commit.to_ascii_lowercase(),
                );
                let outcome = stage_source(
                    &access,
                    &url,
                    subdir.as_ref(),
                    commit,
                    resolved,
                    &download,
                    &root,
                    ctx,
                )
                .await;
                (download, outcome)
            }
        };
        // The download is not part of the package: confirm commits the
        // unpacked tree.
        remove_quietly(&download).await;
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
        let ResolvedSource::Github { git_ref, .. } = &provenance.resolved else {
            return Err(SourceError::InvalidSpec {
                message: format!(
                    "the GitHub source cannot check a {:?} source",
                    provenance.resolved.kind()
                ),
            });
        };
        match git_ref {
            GitRefResolution::Tag { .. } | GitRefResolution::Commit => Ok(UpdateCheck::Pinned),
            GitRefResolution::Branch { .. }
            | GitRefResolution::DefaultBranch { .. }
            | GitRefResolution::LatestRelease { .. } => {
                // What installing the spec again would take: a new commit on
                // the branch, a newer release (or the release asset gone).
                let now = self.resolve(&provenance.spec, ctx).await?;
                if same_target(&provenance.resolved, &now) {
                    Ok(UpdateCheck::UpToDate)
                } else {
                    Ok(UpdateCheck::Available {
                        version: None,
                        resolved: Box::new(now),
                    })
                }
            }
        }
    }
}

/// The GitHub part of the "extension sources" view: github.com and every
/// host of an installed GitHub source, each with the account the provider
/// gives (or its problem). The provider cannot list hosts that have an
/// account but no installed source (see the K0b-hc report).
pub async fn hosts_view(ctx: &Arc<ExtensionsCtx>) -> Result<Vec<GithubHostView>, InstallError> {
    let records = load_records(ctx).await?;
    let mut views = Vec::new();
    for host in installed_hosts(&records) {
        let account = ctx.git_credentials.credential_for(&host).await;
        let view = match account {
            Ok(Some(credential)) => GithubHostView {
                host,
                username: Some(credential.username),
                problem: None,
            },
            // No account: anonymous; the interface offers to add one.
            Ok(None) => GithubHostView {
                host,
                username: None,
                problem: None,
            },
            // The message names the host and the cause, never the token.
            Err(error) => GithubHostView {
                host,
                username: None,
                problem: Some(error.to_string()),
            },
        };
        views.push(view);
    }
    Ok(views)
}

/// github.com first, then the other hosts of installed GitHub sources
/// (index entries pointing at GitHub included), lowercase and sorted.
fn installed_hosts(records: &InstallRecords) -> Vec<String> {
    fn collect(spec: &SourceSpec, hosts: &mut BTreeSet<String>) {
        match spec {
            SourceSpec::Github { host, .. } => {
                hosts.insert(host.trim().to_ascii_lowercase());
            }
            SourceSpec::Index { inner, .. } => collect(inner, hosts),
            _ => {}
        }
    }
    let mut hosts = BTreeSet::new();
    for record in records.extensions.values() {
        collect(&record.source.spec, &mut hosts);
    }
    hosts.remove(GITHUB_HOST);
    std::iter::once(GITHUB_HOST.to_owned())
        .chain(hosts)
        .collect()
}

// ---------------------------------------------------------------------------
// Access and the API
// ---------------------------------------------------------------------------

/// The parts of a GitHub spec.
struct Target<'a> {
    /// Lowercase.
    host: String,
    owner: &'a str,
    repo: &'a str,
    subdir: Option<&'a String>,
    git_ref: Option<&'a str>,
}

impl<'a> Target<'a> {
    fn of(spec: &'a SourceSpec) -> Result<Self, SourceError> {
        let SourceSpec::Github {
            host,
            owner,
            repo,
            subdir,
            git_ref,
        } = spec
        else {
            return Err(SourceError::InvalidSpec {
                message: format!(
                    "the GitHub source cannot resolve a {:?} source",
                    spec.kind()
                ),
            });
        };
        check_repository(owner, repo)?;
        Ok(Self {
            host: host.trim().to_ascii_lowercase(),
            owner: owner.as_str(),
            repo: repo.as_str(),
            subdir: subdir.as_ref(),
            git_ref: git_ref.as_deref(),
        })
    }
}

/// Owner and repository go into URL paths as they are: only the characters
/// GitHub allows (specs read back from records or indexes were not
/// necessarily typed through the parser).
fn check_repository(owner: &str, repo: &str) -> Result<(), SourceError> {
    let ok = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part.len() <= 100
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if ok(owner) && ok(repo) {
        Ok(())
    } else {
        Err(SourceError::InvalidSpec {
            message: format!("{owner:?}/{repo:?} is not a GitHub repository"),
        })
    }
}

/// The account (if any) and API base used for one operation on one host.
struct Access {
    /// Lowercase.
    host: String,
    /// Without a trailing `/`.
    api_base: String,
    credential: Option<GitCredential>,
}

impl Access {
    /// The token for `url`: only when there is an account and `url` is on
    /// the API's own origin (never codeload, never a release asset's
    /// storage).
    fn bearer_for(&self, url: &str) -> Option<&SecretValue> {
        let credential = self.credential.as_ref()?;
        same_origin(url, &self.api_base).then_some(&credential.token)
    }

    /// `{api}/repos/{owner}/{repo}{tail}`.
    fn repo_url(&self, owner: &str, repo: &str, tail: &str) -> String {
        format!("{}/repos/{owner}/{repo}{tail}", self.api_base)
    }

    /// GitHub's meaning of a request's error: anonymously, the repository's
    /// 404 is a private repository (`repository_step`); a 401/403 is about
    /// this host whichever address answered; a rate limit without an
    /// account suggests adding one.
    fn explain(&self, error: SourceError, repository_step: bool) -> SourceError {
        let anonymous = self.credential.is_none();
        // Where the account goes (E2E-A L2); a refused account is the
        // account's problem, not a missing one.
        let hint = anonymous.then(|| AUTH_HINT.to_owned());
        match error {
            SourceError::NotFound { .. } if repository_step && anonymous => {
                SourceError::AuthRequired {
                    host: self.host.clone(),
                    hint,
                }
            }
            SourceError::AuthRequired { .. } => SourceError::AuthRequired {
                host: self.host.clone(),
                hint,
            },
            SourceError::RateLimited {
                retry_after_secs,
                message,
            } if anonymous => SourceError::RateLimited {
                retry_after_secs,
                message: format!("{message}; {ACCOUNT_HINT} ({})", self.host),
            },
            other => other,
        }
    }
}

/// Whether `url` has the scheme, host and port of `base`.
fn same_origin(url: &str, base: &str) -> bool {
    match (Url::parse(url), Url::parse(base)) {
        (Ok(url), Ok(base)) => {
            url.scheme() == base.scheme()
                && url.host_str() == base.host_str()
                && url.port_or_known_default() == base.port_or_known_default()
        }
        _ => false,
    }
}

/// The non-empty string at `pointer` of an API answer.
fn text_at<'v>(value: &'v Value, pointer: &str, what: &str) -> Result<&'v str, SourceError> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| SourceError::Network {
            message: format!("GitHub's answer about {what} has no {pointer}"),
        })
}

/// Whether `text` is a full commit SHA (40 hex digits, either case).
fn is_commit_sha(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `text` as a lowercase commit SHA, or an error about `what`.
fn commit_sha(text: &str, what: &str) -> Result<String, SourceError> {
    if is_commit_sha(text) {
        Ok(text.to_ascii_lowercase())
    } else {
        Err(SourceError::Network {
            message: format!("GitHub answered {what} with {text:?}, not a commit SHA"),
        })
    }
}

/// Which namespace a ref name is looked up in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefKind {
    Branch,
    Tag,
}

impl RefKind {
    fn segment(self) -> &'static str {
        match self {
            RefKind::Branch => "heads",
            RefKind::Tag => "tags",
        }
    }
}

/// A ref name in a URL path: each `/`-separated segment percent-encoded.
fn encode_ref(name: &str) -> String {
    name.split('/')
        .map(|segment| urlencoding::encode(segment).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The latest release: its tag and its [`RELEASE_ASSET_NAME`] asset.
struct Release {
    tag: String,
    asset: Option<ReleaseAsset>,
}

/// One repository's REST API. Every request first asks the provider for
/// the host's account (D40: an unusable account fails before anything goes
/// out; an account added or removed meanwhile is used from the next
/// request on).
struct RepoApi<'s> {
    source: &'s GithubSource,
    /// Lowercase.
    host: String,
    owner: &'s str,
    repo: &'s str,
    cancel: &'s CancellationToken,
}

impl RepoApi<'_> {
    /// `owner/repo on host`, for messages.
    fn name(&self) -> String {
        format!("{}/{} on {}", self.owner, self.repo, self.host)
    }

    /// `GET {api}/repos/{owner}/{repo}{tail}`: the answer, or `None` on
    /// 404. At the repository step (`repository_step`) without an account a
    /// 404 is a private repository: `AuthRequired`.
    async fn get(&self, tail: &str, repository_step: bool) -> Result<Option<Value>, SourceError> {
        let access = self.source.access(&self.host).await?;
        let url = access.repo_url(self.owner, self.repo, tail);
        let answer = fetch::get_json(
            &url,
            access.bearer_for(&url),
            METADATA_TIMEOUT,
            METADATA_CAP,
            self.cancel,
        )
        .await;
        match answer {
            Ok(value) => Ok(Some(value)),
            Err(SourceError::NotFound { .. })
                if !(repository_step && access.credential.is_none()) =>
            {
                Ok(None)
            }
            Err(error) => Err(access.explain(error, repository_step)),
        }
    }

    /// `GET /repos/{owner}/{repo}`: its default branch.
    async fn default_branch(&self) -> Result<String, SourceError> {
        let answer = self
            .get("", true)
            .await?
            .ok_or_else(|| SourceError::NotFound {
                message: format!(
                    "{} does not exist or the account cannot see it",
                    self.name()
                ),
            })?;
        Ok(text_at(&answer, "/default_branch", "the repository")?.to_owned())
    }

    /// `GET /repos/{owner}/{repo}/git/commits/{sha}`: the commit exists.
    async fn confirm_commit(&self, sha: &str) -> Result<String, SourceError> {
        let answer = self
            .get(&format!("/git/commits/{sha}"), false)
            .await?
            .ok_or_else(|| SourceError::NotFound {
                message: format!("{} has no commit {sha}", self.name()),
            })?;
        commit_sha(text_at(&answer, "/sha", "the commit")?, "the commit")
    }

    /// The commit `refs/{heads|tags}/{name}` points at, `None` when there
    /// is no such ref (`GET …/git/ref/…` answers 404, or a list of refs
    /// that merely start with the name). Annotated tags are followed to
    /// their commit (`GET …/git/tags/{sha}`).
    async fn ref_commit(&self, kind: RefKind, name: &str) -> Result<Option<String>, SourceError> {
        let what = format!("refs/{}/{name}", kind.segment());
        let tail = format!("/git/ref/{}/{}", kind.segment(), encode_ref(name));
        let Some(answer) = self.get(&tail, false).await? else {
            return Ok(None);
        };
        if !answer.is_object() {
            return Ok(None);
        }
        let mut object_type = text_at(&answer, "/object/type", &what)?.to_owned();
        let mut sha = commit_sha(text_at(&answer, "/object/sha", &what)?, &what)?;
        for _ in 0..MAX_TAG_DEPTH {
            if object_type != "tag" {
                break;
            }
            let tag = self
                .get(&format!("/git/tags/{sha}"), false)
                .await?
                .ok_or_else(|| SourceError::NotFound {
                    message: format!("{} has no tag object {sha} ({what})", self.name()),
                })?;
            object_type = text_at(&tag, "/object/type", &what)?.to_owned();
            sha = commit_sha(text_at(&tag, "/object/sha", &what)?, &what)?;
        }
        if object_type != "commit" {
            return Err(SourceError::NotFound {
                message: format!(
                    "{what} of {} points at a {object_type}, not a commit",
                    self.name()
                ),
            });
        }
        Ok(Some(sha))
    }

    /// `GET /repos/{owner}/{repo}/releases/latest` (drafts and prereleases
    /// are not "latest"); `None` when there is no release.
    async fn latest_release(&self) -> Result<Option<Release>, SourceError> {
        let Some(answer) = self.get("/releases/latest", false).await? else {
            return Ok(None);
        };
        let tag = text_at(&answer, "/tag_name", "the latest release")?.to_owned();
        let asset = answer
            .get("assets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|asset| asset.get("name").and_then(Value::as_str) == Some(RELEASE_ASSET_NAME))
            .and_then(|asset| {
                // `url` is the API's address of the asset (it sends the file
                // with `Accept: application/octet-stream`, private repositories
                // included); the browser address is the fallback.
                let url = asset
                    .get("url")
                    .and_then(Value::as_str)
                    .or_else(|| asset.get("browser_download_url").and_then(Value::as_str))
                    .filter(|url| !url.is_empty())?;
                Some(ReleaseAsset {
                    name: RELEASE_ASSET_NAME.to_owned(),
                    url: url.to_owned(),
                    size: asset.get("size").and_then(Value::as_u64),
                    sha256: None,
                })
            });
        Ok(Some(Release { tag, asset }))
    }
}

/// Where the source tarball of `commit` is downloaded from: codeload for
/// github.com without an account (no token, no API rate limit); the API's
/// `tarball` endpoint with an account (a private repository needs it) or
/// on Enterprise. The API redirects to a signed address on another origin.
fn source_tarball_url(
    host: &str,
    api_base: &str,
    has_account: bool,
    overrides: &SourceOverrides,
    owner: &str,
    repo: &str,
    commit: &str,
) -> String {
    if host == GITHUB_HOST && !has_account {
        format!(
            "{}/{owner}/{repo}/tar.gz/{commit}",
            overrides.codeload_base()
        )
    } else {
        format!("{api_base}/repos/{owner}/{repo}/tarball/{commit}")
    }
}

/// Whether two resolutions point at the same thing, the recorded asset
/// digest and size aside (the installed one has them, a fresh resolve not).
fn same_target(installed: &ResolvedSource, now: &ResolvedSource) -> bool {
    match (installed, now) {
        (
            ResolvedSource::Github {
                git_ref: installed_ref,
                commit: installed_commit,
                asset: installed_asset,
                ..
            },
            ResolvedSource::Github {
                git_ref: now_ref,
                commit: now_commit,
                asset: now_asset,
                ..
            },
        ) => {
            installed_ref == now_ref
                && installed_commit.eq_ignore_ascii_case(now_commit)
                && match (installed_asset, now_asset) {
                    (None, None) => true,
                    (Some(installed), Some(now)) => {
                        installed.name == now.name && installed.url == now.url
                    }
                    _ => false,
                }
        }
        _ => installed == now,
    }
}

// ---------------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------------

/// Downloads the source tarball from `url` and unpacks it (top directory
/// stripped, then `subdir`); the caller cleans up.
#[allow(clippy::too_many_arguments)]
async fn stage_source(
    access: &Access,
    url: &str,
    subdir: Option<&String>,
    commit: &str,
    resolved: &ResolvedSource,
    download: &Path,
    root: &Path,
    ctx: &SourceContext,
) -> Result<StagedPackage, SourceError> {
    fetch::download(
        FetchRequest {
            url,
            bearer: access.bearer_for(url),
            accept: None,
            dest: download,
            max_bytes: None,
            stall_timeout: STALL_TIMEOUT,
            total_timeout: None,
        },
        &ctx.cancel,
    )
    .await
    .map_err(|error| access.explain(error, false))?;
    let options = UnpackOptions {
        // GitHub's `<repo>-<sha>/` (or `<owner>-<repo>-<short sha>/`).
        strip_components: 1,
        subdir: subdir.cloned(),
        cancel: Some(ctx.cancel.clone()),
        ..UnpackOptions::default()
    };
    let integrity = Integrity::GitCommit {
        commit: commit.to_ascii_lowercase(),
    };
    let work = {
        let download = download.to_path_buf();
        let root = root.to_path_buf();
        let resolved = resolved.clone();
        let cancel = ctx.cancel.clone();
        let host = ctx.host.clone();
        let rules = ctx.rules.clone();
        move || -> Result<StagedPackage, SourceError> {
            let report = unpack_archive_file(&download, &root, &options)?;
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            StagedPackage::inspect(
                &root,
                ExecutableBits::Listed(&report.executables),
                resolved,
                integrity,
                &host,
                &rules,
            )
        }
    };
    run_blocking(root, work).await
}

/// Downloads the release asset, records its SHA-256 and unpacks it; the
/// caller cleans up.
async fn stage_asset(
    access: &Access,
    asset: &ReleaseAsset,
    resolved: &ResolvedSource,
    download: &Path,
    root: &Path,
    ctx: &SourceContext,
) -> Result<StagedPackage, SourceError> {
    let downloaded = fetch::download(
        FetchRequest {
            url: &asset.url,
            bearer: access.bearer_for(&asset.url),
            accept: Some(ASSET_ACCEPT),
            dest: download,
            max_bytes: None,
            stall_timeout: STALL_TIMEOUT,
            total_timeout: None,
        },
        &ctx.cancel,
    )
    .await
    .map_err(|error| access.explain(error, false))?;
    // A digest already recorded must match; otherwise this download's is
    // recorded and pinned from now on.
    let pinned = match &asset.sha256 {
        Some(expected) => {
            fetch::check_sha256(expected, &downloaded)?;
            true
        }
        None => false,
    };
    tracing::debug!(
        target: "codeg_lib::extensions::sources",
        host = %access.host,
        bytes = downloaded.bytes,
        sha256 = %downloaded.sha256,
        pinned,
        "downloaded a GitHub release asset"
    );
    let mut recorded = resolved.clone();
    if let ResolvedSource::Github {
        asset: Some(asset), ..
    } = &mut recorded
    {
        asset.sha256 = Some(downloaded.sha256.clone());
    }
    let integrity = Integrity::ArchiveSha256 {
        sha256: downloaded.sha256.clone(),
        pinned,
    };
    let work = {
        let download = download.to_path_buf();
        let root = root.to_path_buf();
        let cancel = ctx.cancel.clone();
        let host = ctx.host.clone();
        let rules = ctx.rules.clone();
        move || -> Result<StagedPackage, SourceError> {
            let names = list_archive_entries(&download)?;
            let options = UnpackOptions {
                strip_components: usize::from(wrapped_in_top_dir(&names)),
                cancel: Some(cancel.clone()),
                ..UnpackOptions::default()
            };
            let report = unpack_archive_file(&download, &root, &options)?;
            if cancel.is_cancelled() {
                return Err(SourceError::Cancelled);
            }
            StagedPackage::inspect(
                &root,
                ExecutableBits::Listed(&report.executables),
                recorded,
                integrity,
                &host,
                &rules,
            )
        }
    };
    run_blocking(root, work).await
}

/// Whether the package root is the archive's one top directory: the
/// manifest is not at the top, every entry is inside one directory, and the
/// manifest is directly in it (a zip made from a folder). As for archive
/// URLs.
fn wrapped_in_top_dir(names: &[String]) -> bool {
    let slashed: Vec<String> = names.iter().map(|name| name.replace('\\', "/")).collect();
    let normalized: Vec<String> = slashed
        .iter()
        .map(|name| {
            name.split('/')
                .filter(|segment| !segment.is_empty() && *segment != ".")
                .collect::<Vec<_>>()
                .join("/")
        })
        .collect();
    if normalized.iter().any(|name| name == MANIFEST_FILE_NAME) {
        return false;
    }
    match common_top_dir(slashed.iter().map(String::as_str)) {
        Some(top) => {
            let wanted = format!("{top}/{MANIFEST_FILE_NAME}");
            normalized.contains(&wanted)
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io::{Cursor, Write as _};
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    use axum::response::Response;
    use codeg_extension::ids::RecordGeneration;
    use codeg_extension::install::overrides::{GITHUB_API_BASE_ENV, GITHUB_CODELOAD_BASE_ENV};
    use codeg_extension::install::{
        parse_source_input, CredentialError, InstallRecord, NoGitCredentials,
    };
    use codeg_extension::layout::ExtensionsLayout;
    use codeg_extension::manifest::{HostCompat, PackageRules};
    use codeg_extension::runtime::ExtensionLifecycle;
    use codeg_extension::testing::install::{
        minimal_manifest_json, write_minimal_package, FakeGitCredentials,
    };
    use codeg_extension::testing::runtime::FakeLifecycle;
    use codeg_extension::unpack::UnpackError;
    use serde_json::json;
    use sha2::{Digest, Sha256};

    use super::super::super::secrets_index::MemorySecrets;
    use super::super::super::{ExtensionInstaller, InstallerDeps};
    use super::super::fetch::test_server::{
        bytes_reply, on_loopback, redirect_reply, status_reply, Seen, TestServer,
    };
    use super::super::Sources;
    use super::*;
    use crate::harness::test_support::harness_factory;
    use crate::web::event_bridge::EventEmitter;

    const OWNER: &str = "acme";

    // -- The fake GitHub ----------------------------------------------------

    /// A tag: lightweight (the ref points at the commit) or annotated (the
    /// ref points at a tag object, which points at the commit).
    #[derive(Debug, Clone)]
    enum FakeTag {
        Light(String),
        Annotated { object: String, commit: String },
    }

    /// The latest release: its tag and its assets (`(name, id)`).
    #[derive(Debug, Clone)]
    struct FakeRelease {
        tag: String,
        assets: Vec<(String, u64)>,
    }

    /// One repository's state, changeable while the server runs.
    #[derive(Debug, Clone, Default)]
    struct FakeRepo {
        default_branch: String,
        branches: BTreeMap<String, String>,
        tags: BTreeMap<String, FakeTag>,
        commits: BTreeSet<String>,
        release: Option<FakeRelease>,
        /// Answers 404 to requests without the token.
        private: bool,
        /// Answers every request with GitHub's rate-limit 403.
        rate_limited: bool,
    }

    /// The API and codeload, each on its own `127.0.0.1` port.
    struct FakeGithub {
        api: TestServer,
        codeload: TestServer,
        repo: Arc<Mutex<FakeRepo>>,
    }

    impl FakeGithub {
        /// `name`: the repository (of [`OWNER`]); `prefix`: the API's path
        /// prefix (`""` like api.github.com, `"/api/v3"` like Enterprise);
        /// `token`: what opens a private repository; `tarballs`: commit →
        /// source tarball (codeload); `asset`: every release asset's bytes.
        async fn start(
            name: &str,
            prefix: &str,
            token: Option<&str>,
            repo: FakeRepo,
            tarballs: BTreeMap<String, Vec<u8>>,
            asset: Vec<u8>,
        ) -> Self {
            let codeload = {
                let wanted = format!("/{OWNER}/{name}/tar.gz/");
                TestServer::start(move |seen| {
                    match seen
                        .path()
                        .strip_prefix(wanted.as_str())
                        .and_then(|sha| tarballs.get(sha))
                    {
                        Some(bytes) => bytes_reply(bytes.clone()),
                        None => status_reply(404, &[]),
                    }
                })
                .await
            };
            let state = Arc::new(Mutex::new(repo));
            let api = {
                let state = state.clone();
                let base = format!("{prefix}/repos/{OWNER}/{name}");
                let token = token.map(|token| format!("Bearer {token}"));
                let tarball_base = format!("{}/{OWNER}/{name}/tar.gz", codeload.origin);
                TestServer::start(move |seen| {
                    let repo = state.lock().unwrap().clone();
                    api_answer(&repo, seen, &base, token.as_deref(), &tarball_base, &asset)
                })
                .await
            };
            Self {
                api,
                codeload,
                repo: state,
            }
        }

        /// The API paths requested so far.
        fn api_paths(&self) -> Vec<String> {
            self.api
                .seen()
                .iter()
                .map(|seen| seen.path().to_owned())
                .collect()
        }
    }

    fn json_reply(value: serde_json::Value) -> Response {
        bytes_reply(serde_json::to_vec(&value).expect("json"))
    }

    fn not_found() -> Response {
        status_reply(404, &[])
    }

    /// GitHub's REST API for one repository (the endpoints the source uses).
    fn api_answer(
        repo: &FakeRepo,
        seen: &Seen,
        base: &str,
        token: Option<&str>,
        tarball_base: &str,
        asset: &[u8],
    ) -> Response {
        if repo.rate_limited {
            let reset = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .unwrap_or(0)
                + 120;
            return status_reply(
                403,
                &[
                    ("x-ratelimit-remaining", "0".to_owned()),
                    ("x-ratelimit-reset", reset.to_string()),
                ],
            );
        }
        let authorized = token.is_some() && seen.header("authorization") == token;
        if repo.private && !authorized {
            return not_found();
        }
        let Some(rest) = seen.path().strip_prefix(base) else {
            return not_found();
        };
        let origin = format!("http://{}", seen.header("host").unwrap_or_default());
        if rest.is_empty() {
            return json_reply(json!({
                "default_branch": repo.default_branch,
                "private": repo.private,
            }));
        }
        if let Some(branch) = rest.strip_prefix("/git/ref/heads/") {
            return match repo.branches.get(branch) {
                Some(sha) => json_reply(json!({
                    "ref": format!("refs/heads/{branch}"),
                    "object": { "type": "commit", "sha": sha },
                })),
                None => not_found(),
            };
        }
        if let Some(tag) = rest.strip_prefix("/git/ref/tags/") {
            return match repo.tags.get(tag) {
                Some(FakeTag::Light(sha)) => json_reply(json!({
                    "ref": format!("refs/tags/{tag}"),
                    "object": { "type": "commit", "sha": sha },
                })),
                Some(FakeTag::Annotated { object, .. }) => json_reply(json!({
                    "ref": format!("refs/tags/{tag}"),
                    "object": { "type": "tag", "sha": object },
                })),
                None => not_found(),
            };
        }
        if let Some(wanted) = rest.strip_prefix("/git/tags/") {
            let commit = repo.tags.values().find_map(|tag| match tag {
                FakeTag::Annotated { object, commit } if object == wanted => Some(commit.clone()),
                _ => None,
            });
            return match commit {
                Some(commit) => json_reply(json!({
                    "sha": wanted,
                    "object": { "type": "commit", "sha": commit },
                })),
                None => not_found(),
            };
        }
        if let Some(sha) = rest.strip_prefix("/git/commits/") {
            return if repo.commits.contains(sha) {
                json_reply(json!({ "sha": sha }))
            } else {
                not_found()
            };
        }
        if rest == "/releases/latest" {
            return match &repo.release {
                Some(release) => {
                    let assets: Vec<serde_json::Value> = release
                        .assets
                        .iter()
                        .map(|(name, id)| {
                            json!({
                                "name": name,
                                "url": format!("{origin}{base}/releases/assets/{id}"),
                                "browser_download_url": format!("{origin}/download/{name}"),
                                "size": asset.len(),
                            })
                        })
                        .collect();
                    json_reply(json!({ "tag_name": release.tag, "assets": assets }))
                }
                None => not_found(),
            };
        }
        if rest.starts_with("/releases/assets/") {
            // Without this Accept the API describes the asset in JSON.
            return if seen.header("accept") == Some("application/octet-stream") {
                bytes_reply(asset.to_vec())
            } else {
                status_reply(415, &[])
            };
        }
        if let Some(sha) = rest.strip_prefix("/tarball/") {
            return redirect_reply(&format!("{tarball_base}/{sha}"));
        }
        not_found()
    }

    // -- Packages -----------------------------------------------------------

    fn sha_of(digit: char) -> String {
        digit.to_string().repeat(40)
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn manifest_bytes(id: &str) -> Vec<u8> {
        serde_json::to_vec_pretty(&minimal_manifest_json(id)).expect("manifest")
    }

    /// A source tarball as GitHub makes it: everything under
    /// `<repo>-<sha>/`.
    // assumes the tar dev-dependency (cards-A report)
    fn source_tarball(name: &str, commit: &str, files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (path, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            builder
                .append_data(
                    &mut header,
                    format!("{name}-{commit}/{path}"),
                    bytes.as_slice(),
                )
                .expect("append file");
        }
        builder
            .into_inner()
            .expect("finish tar")
            .finish()
            .expect("finish gzip")
    }

    /// A repository whose root is the package `id`.
    fn package_tarball(name: &str, commit: &str, id: &str) -> Vec<u8> {
        source_tarball(
            name,
            commit,
            &[
                ("codeg-extension.json", manifest_bytes(id)),
                ("README.md", b"# board\n".to_vec()),
            ],
        )
    }

    /// A release asset made by zipping the package's folder `board/`.
    fn asset_zip(id: &str) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut out);
            let options = zip::write::SimpleFileOptions::default().unix_permissions(0o644);
            zip.start_file("board/codeg-extension.json", options)
                .expect("start file");
            zip.write_all(&manifest_bytes(id)).expect("write");
            zip.finish().expect("finish zip");
        }
        out.into_inner()
    }

    /// `acme/<name>` whose default branch `main` is at `main`.
    fn repo_at(main: &str) -> FakeRepo {
        FakeRepo {
            default_branch: "main".to_owned(),
            branches: BTreeMap::from([("main".to_owned(), main.to_owned())]),
            commits: BTreeSet::from([main.to_owned()]),
            ..FakeRepo::default()
        }
    }

    // -- The source ---------------------------------------------------------

    fn overrides_for(github: &FakeGithub) -> SourceOverrides {
        let api = github.api.origin.clone();
        let codeload = github.codeload.origin.clone();
        SourceOverrides::from_lookup(move |name| match name {
            GITHUB_API_BASE_ENV => Some(api.clone()),
            GITHUB_CODELOAD_BASE_ENV => Some(codeload.clone()),
            _ => None,
        })
    }

    fn anonymous(github: &FakeGithub) -> GithubSource {
        GithubSource::new(Arc::new(NoGitCredentials), overrides_for(github))
    }

    fn with_accounts(github: &FakeGithub, credentials: &Arc<FakeGitCredentials>) -> GithubSource {
        let credentials: Arc<dyn GitCredentialProvider> = credentials.clone();
        GithubSource::new(credentials, overrides_for(github))
    }

    /// An account for `host` whose API is the fake's (`prefix` included).
    fn account_on(
        github: &FakeGithub,
        host: &str,
        prefix: &str,
        token: &str,
    ) -> Arc<FakeGitCredentials> {
        let credentials = Arc::new(FakeGitCredentials::new());
        credentials.insert(GitCredential {
            host: host.to_owned(),
            api_base: format!("{}{prefix}", github.api.origin),
            username: "me".to_owned(),
            token: SecretValue::new(token),
        });
        credentials
    }

    fn source_ctx() -> SourceContext {
        SourceContext::new(CancellationToken::new())
    }

    fn spec(input: &str) -> SourceSpec {
        parse_source_input(input).expect("spec")
    }

    fn provenance(input: &str, resolved: &ResolvedSource) -> SourceProvenance {
        SourceProvenance {
            spec: spec(input),
            input: input.to_owned(),
            resolved: resolved.clone(),
        }
    }

    fn github_resolution(
        name: &str,
        subdir: Option<&str>,
        git_ref: GitRefResolution,
        commit: &str,
    ) -> ResolvedSource {
        ResolvedSource::Github {
            host: GITHUB_HOST.to_owned(),
            owner: OWNER.to_owned(),
            repo: name.to_owned(),
            subdir: subdir.map(str::to_owned),
            git_ref,
            commit: commit.to_owned(),
            asset: None,
        }
    }

    fn branch(name: &str) -> GitRefResolution {
        GitRefResolution::Branch {
            name: name.to_owned(),
        }
    }

    // -- Tests --------------------------------------------------------------

    #[tokio::test]
    async fn github_branch_resolves_to_commit_and_is_movable() {
        on_loopback(async {
            let first = sha_of('a');
            let second = sha_of('b');
            let github = FakeGithub::start(
                "board",
                "",
                None,
                repo_at(&first),
                BTreeMap::from([(
                    first.clone(),
                    package_tarball("board", &first, "acme.board"),
                )]),
                Vec::new(),
            )
            .await;
            let source = anonymous(&github);
            let input = "github:acme/board#main";
            let resolved = source
                .resolve(&spec(input), &source_ctx())
                .await
                .expect("resolve");
            assert_eq!(
                resolved,
                github_resolution("board", None, branch("main"), &first)
            );
            assert!(resolved.is_movable(&spec(input)));

            let staging = tempfile::tempdir().expect("staging");
            let staged = source
                .fetch(&spec(input), &resolved, staging.path(), &source_ctx())
                .await
                .expect("fetch");
            assert_eq!(staged.root, staging.path().join("pkg"));
            assert_eq!(staged.manifest.id.to_string(), "acme.board");
            assert_eq!(
                staged.integrity,
                Integrity::GitCommit {
                    commit: first.clone()
                }
            );
            assert_eq!(staged.resolved, resolved);
            assert!(staged.root.join("README.md").is_file());
            assert!(!staging.path().join("download.tar.gz").exists());
            let downloads: Vec<String> = github
                .codeload
                .seen()
                .iter()
                .map(|seen| seen.path().to_owned())
                .collect();
            assert_eq!(downloads, vec![format!("/acme/board/tar.gz/{first}")]);

            let installed = provenance(input, &resolved);
            assert_eq!(
                source
                    .check_update(&installed, &source_ctx())
                    .await
                    .expect("check"),
                UpdateCheck::UpToDate
            );
            {
                let mut repo = github.repo.lock().unwrap();
                repo.branches.insert("main".to_owned(), second.clone());
                repo.commits.insert(second.clone());
            }
            match source
                .check_update(&installed, &source_ctx())
                .await
                .expect("check")
            {
                UpdateCheck::Available { resolved: now, .. } => assert_eq!(
                    *now,
                    github_resolution("board", None, branch("main"), &second)
                ),
                other => panic!("expected an update, got {other:?}"),
            }
        })
        .await;
    }

    #[tokio::test]
    async fn github_tag_is_pinned() {
        on_loopback(async {
            let main = sha_of('a');
            let tagged = sha_of('c');
            let annotated = sha_of('d');
            let tag_object = sha_of('e');
            let mut repo = repo_at(&main);
            repo.tags
                .insert("v1.0.0".to_owned(), FakeTag::Light(tagged.clone()));
            repo.tags.insert(
                "v2.0.0".to_owned(),
                FakeTag::Annotated {
                    object: tag_object.clone(),
                    commit: annotated.clone(),
                },
            );
            let github =
                FakeGithub::start("board", "", None, repo, BTreeMap::new(), Vec::new()).await;
            let source = anonymous(&github);

            let input = "github:acme/board#v1.0.0";
            let resolved = source
                .resolve(&spec(input), &source_ctx())
                .await
                .expect("resolve");
            let tag = |name: &str| GitRefResolution::Tag {
                name: name.to_owned(),
            };
            assert_eq!(
                resolved,
                github_resolution("board", None, tag("v1.0.0"), &tagged)
            );
            assert!(!resolved.is_movable(&spec(input)));
            let requests = github.api.seen().len();
            assert_eq!(
                source
                    .check_update(&provenance(input, &resolved), &source_ctx())
                    .await
                    .expect("check"),
                UpdateCheck::Pinned
            );
            assert_eq!(
                github.api.seen().len(),
                requests,
                "a pinned check asks nothing"
            );

            // An annotated tag is followed to its commit.
            let resolved = source
                .resolve(&spec("github:acme/board#v2.0.0"), &source_ctx())
                .await
                .expect("resolve annotated");
            assert_eq!(
                resolved,
                github_resolution("board", None, tag("v2.0.0"), &annotated)
            );
            assert!(github
                .api_paths()
                .contains(&format!("/repos/acme/board/git/tags/{tag_object}")));

            // Neither a branch nor a tag.
            let missing = source
                .resolve(&spec("github:acme/board#nope"), &source_ctx())
                .await
                .expect_err("no such ref");
            assert!(
                matches!(missing, SourceError::NotFound { .. }),
                "{missing:?}"
            );
        })
        .await;
    }

    #[tokio::test]
    async fn github_sha_is_pinned() {
        on_loopback(async {
            let main = sha_of('a');
            let pinned = "0123456789abcdef0123456789abcdef01234567".to_owned();
            let mut repo = repo_at(&main);
            repo.commits.insert(pinned.clone());
            let github =
                FakeGithub::start("board", "", None, repo, BTreeMap::new(), Vec::new()).await;
            let source = anonymous(&github);

            // Written in capitals; GitHub's SHAs are lowercase.
            let input = format!("github:acme/board#{}", pinned.to_ascii_uppercase());
            let resolved = source
                .resolve(&spec(&input), &source_ctx())
                .await
                .expect("resolve");
            assert_eq!(
                resolved,
                github_resolution("board", None, GitRefResolution::Commit, &pinned)
            );
            assert!(!resolved.is_movable(&spec(&input)));
            assert!(github
                .api_paths()
                .contains(&format!("/repos/acme/board/git/commits/{pinned}")));
            assert_eq!(
                source
                    .check_update(&provenance(&input, &resolved), &source_ctx())
                    .await
                    .expect("check"),
                UpdateCheck::Pinned
            );

            // A SHA GitHub does not know.
            let unknown = sha_of('f');
            let error = source
                .resolve(
                    &spec(&format!("github:acme/board#{unknown}")),
                    &source_ctx(),
                )
                .await
                .expect_err("unknown commit");
            assert!(matches!(error, SourceError::NotFound { .. }), "{error:?}");
        })
        .await;
    }

    #[tokio::test]
    async fn github_subdirectory_is_the_package_root() {
        on_loopback(async {
            let main = sha_of('a');
            let tarball = source_tarball(
                "mono",
                &main,
                &[
                    ("README.md", b"# mono\n".to_vec()),
                    (
                        "packages/board/codeg-extension.json",
                        manifest_bytes("acme.board"),
                    ),
                    ("packages/board/notes.txt", b"notes\n".to_vec()),
                    (
                        "packages/other/codeg-extension.json",
                        manifest_bytes("acme.other"),
                    ),
                ],
            );
            let github = FakeGithub::start(
                "mono",
                "",
                None,
                repo_at(&main),
                BTreeMap::from([(main.clone(), tarball)]),
                Vec::new(),
            )
            .await;
            let source = anonymous(&github);

            let input = "github:acme/mono/packages/board#main";
            let resolved = source
                .resolve(&spec(input), &source_ctx())
                .await
                .expect("resolve");
            assert_eq!(
                resolved,
                github_resolution("mono", Some("packages/board"), branch("main"), &main)
            );
            let staging = tempfile::tempdir().expect("staging");
            let staged = source
                .fetch(&spec(input), &resolved, staging.path(), &source_ctx())
                .await
                .expect("fetch");
            assert_eq!(staged.manifest.id.to_string(), "acme.board");
            assert!(staged.root.join("codeg-extension.json").is_file());
            assert!(staged.root.join("notes.txt").is_file());
            assert!(!staged.root.join("README.md").exists());
            assert!(!staged.root.join("packages").exists());

            // A subdirectory the commit does not have.
            let input = "github:acme/mono/packages/missing#main";
            let resolved = source
                .resolve(&spec(input), &source_ctx())
                .await
                .expect("resolve");
            let staging = tempfile::tempdir().expect("staging");
            let error = source
                .fetch(&spec(input), &resolved, staging.path(), &source_ctx())
                .await
                .expect_err("no such subdirectory");
            assert!(
                matches!(
                    error,
                    SourceError::Unpack(UnpackError::SubdirMissing { .. })
                ),
                "{error:?}"
            );
            assert!(!staging.path().join("pkg").exists());
        })
        .await;
    }

    #[tokio::test]
    async fn github_release_asset_preferred_without_ref() {
        on_loopback(async {
            let main = sha_of('a');
            let released = sha_of('c');
            let newer = sha_of('d');
            let zip = asset_zip("acme.board");
            let mut repo = repo_at(&main);
            repo.tags
                .insert("v1.2.0".to_owned(), FakeTag::Light(released.clone()));
            repo.release = Some(FakeRelease {
                tag: "v1.2.0".to_owned(),
                assets: vec![
                    ("notes.txt".to_owned(), 6),
                    (RELEASE_ASSET_NAME.to_owned(), 7),
                ],
            });
            let github =
                FakeGithub::start("board", "", None, repo, BTreeMap::new(), zip.clone()).await;
            let source = anonymous(&github);

            let input = "github:acme/board";
            let resolved = source
                .resolve(&spec(input), &source_ctx())
                .await
                .expect("resolve");
            let asset_url = format!("{}/repos/acme/board/releases/assets/7", github.api.origin);
            let expected = ResolvedSource::Github {
                host: GITHUB_HOST.to_owned(),
                owner: OWNER.to_owned(),
                repo: "board".to_owned(),
                subdir: None,
                git_ref: GitRefResolution::LatestRelease {
                    tag: "v1.2.0".to_owned(),
                },
                commit: released.clone(),
                asset: Some(ReleaseAsset {
                    name: RELEASE_ASSET_NAME.to_owned(),
                    url: asset_url.clone(),
                    size: Some(zip.len() as u64),
                    sha256: None,
                }),
            };
            assert_eq!(resolved, expected);
            assert!(resolved.is_movable(&spec(input)));

            let staging = tempfile::tempdir().expect("staging");
            let staged = source
                .fetch(&spec(input), &resolved, staging.path(), &source_ctx())
                .await
                .expect("fetch");
            let digest = sha256_hex(&zip);
            assert_eq!(
                staged.integrity,
                Integrity::ArchiveSha256 {
                    sha256: digest.clone(),
                    pinned: false
                }
            );
            match &staged.resolved {
                ResolvedSource::Github {
                    asset: Some(asset), ..
                } => assert_eq!(asset.sha256.as_deref(), Some(digest.as_str())),
                other => panic!("expected the asset recorded, got {other:?}"),
            }
            assert_eq!(staged.manifest.id.to_string(), "acme.board");
            assert!(staged.root.join("codeg-extension.json").is_file());
            assert!(!staging.path().join("asset.zip").exists());
            assert!(github.codeload.seen().is_empty(), "no source tarball");
            let asset_request = github
                .api
                .seen()
                .into_iter()
                .find(|seen| seen.path() == "/repos/acme/board/releases/assets/7")
                .expect("asset downloaded through the API");
            assert_eq!(
                asset_request.header("accept"),
                Some("application/octet-stream")
            );

            let installed = provenance(input, &staged.resolved);
            assert_eq!(
                source
                    .check_update(&installed, &source_ctx())
                    .await
                    .expect("check"),
                UpdateCheck::UpToDate
            );
            {
                let mut repo = github.repo.lock().unwrap();
                repo.tags
                    .insert("v1.3.0".to_owned(), FakeTag::Light(newer.clone()));
                repo.release = Some(FakeRelease {
                    tag: "v1.3.0".to_owned(),
                    assets: vec![(RELEASE_ASSET_NAME.to_owned(), 8)],
                });
            }
            match source
                .check_update(&installed, &source_ctx())
                .await
                .expect("check")
            {
                UpdateCheck::Available { resolved: now, .. } => match *now {
                    ResolvedSource::Github {
                        git_ref, commit, ..
                    } => {
                        assert_eq!(
                            git_ref,
                            GitRefResolution::LatestRelease {
                                tag: "v1.3.0".to_owned()
                            }
                        );
                        assert_eq!(commit, newer);
                    }
                    other => panic!("expected a GitHub resolution, got {other:?}"),
                },
                other => panic!("expected an update, got {other:?}"),
            }
        })
        .await;
    }

    #[tokio::test]
    async fn github_private_repository_needs_an_account() {
        on_loopback(async {
            let main = sha_of('a');
            let mut repo = repo_at(&main);
            repo.private = true;
            let github = FakeGithub::start(
                "board",
                "",
                Some("ghp_private"),
                repo,
                BTreeMap::from([(main.clone(), package_tarball("board", &main, "acme.board"))]),
                Vec::new(),
            )
            .await;
            let input = "github:acme/board#main";

            let error = anonymous(&github)
                .resolve(&spec(input), &source_ctx())
                .await
                .expect_err("private without an account");
            let shown = error.to_string();
            match error {
                SourceError::AuthRequired { host, hint } => {
                    assert_eq!(host, GITHUB_HOST);
                    assert_eq!(hint.as_deref(), Some(AUTH_HINT));
                    assert!(shown.contains("forge settings"), "{shown}");
                }
                other => panic!("expected AuthRequired, got {other:?}"),
            }

            let anonymous_requests = github.api.seen().len();
            let credentials = account_on(&github, GITHUB_HOST, "", "ghp_private");
            let source = with_accounts(&github, &credentials);
            let resolved = source
                .resolve(&spec(input), &source_ctx())
                .await
                .expect("resolve with the account");
            assert_eq!(
                resolved,
                github_resolution("board", None, branch("main"), &main)
            );
            let staging = tempfile::tempdir().expect("staging");
            let staged = source
                .fetch(&spec(input), &resolved, staging.path(), &source_ctx())
                .await
                .expect("fetch with the account");
            assert_eq!(staged.manifest.id.to_string(), "acme.board");
            let seen = github.api.seen();
            let with_account = &seen[anonymous_requests..];
            assert!(!with_account.is_empty());
            for seen in with_account {
                assert_eq!(
                    seen.header("authorization"),
                    Some("Bearer ghp_private"),
                    "{}",
                    seen.target
                );
            }
            assert!(with_account
                .iter()
                .any(|seen| seen.path() == format!("/repos/acme/board/tarball/{main}")));
            // The provider is asked before every request (D40).
            let asked = credentials.asked();
            assert_eq!(asked.len(), with_account.len(), "{asked:?}");
            assert!(asked.iter().all(|host| host == GITHUB_HOST));
        })
        .await;
    }

    #[tokio::test]
    async fn github_anonymous_rate_limit_is_reported() {
        on_loopback(async {
            let mut repo = repo_at(&sha_of('a'));
            repo.rate_limited = true;
            let github =
                FakeGithub::start("board", "", None, repo, BTreeMap::new(), Vec::new()).await;
            let error = anonymous(&github)
                .resolve(&spec("github:acme/board#main"), &source_ctx())
                .await
                .expect_err("rate limited");
            match error {
                SourceError::RateLimited {
                    retry_after_secs,
                    message,
                } => {
                    let wait = retry_after_secs.expect("a reset time");
                    assert!((1..=120).contains(&wait), "{wait}");
                    assert!(message.contains("GitHub account"), "{message}");
                }
                other => panic!("expected RateLimited, got {other:?}"),
            }
        })
        .await;
    }

    #[tokio::test]
    async fn github_unusable_account_does_not_fall_back_to_anonymous() {
        on_loopback(async {
            let main = sha_of('a');
            let github = FakeGithub::start(
                "board",
                "",
                None,
                repo_at(&main),
                BTreeMap::from([(main.clone(), package_tarball("board", &main, "acme.board"))]),
                Vec::new(),
            )
            .await;
            let credentials = Arc::new(FakeGitCredentials::new());
            credentials.make_unusable(GITHUB_HOST, "the keychain is locked");
            let source = with_accounts(&github, &credentials);
            let input = "github:acme/board#main";

            let error = source
                .resolve(&spec(input), &source_ctx())
                .await
                .expect_err("unusable account");
            match error {
                SourceError::Credential(CredentialError::Unusable { host, .. }) => {
                    assert_eq!(host, GITHUB_HOST);
                }
                other => panic!("expected Credential, got {other:?}"),
            }

            let resolved = github_resolution("board", None, branch("main"), &main);
            let staging = tempfile::tempdir().expect("staging");
            let error = source
                .fetch(&spec(input), &resolved, staging.path(), &source_ctx())
                .await
                .expect_err("unusable account");
            assert!(matches!(error, SourceError::Credential(_)), "{error:?}");

            assert!(github.api.seen().is_empty(), "no anonymous API request");
            assert!(github.codeload.seen().is_empty(), "no anonymous download");
            assert_eq!(
                credentials.asked(),
                vec![GITHUB_HOST.to_owned(), GITHUB_HOST.to_owned()]
            );
        })
        .await;
    }

    #[tokio::test]
    async fn github_enterprise_uses_its_api_base() {
        // Without an account, Enterprise is `https://<host>/api/v3` and its
        // tarballs come from the API too.
        let none = SourceOverrides::default();
        let sha = sha_of('a');
        assert_eq!(
            source_tarball_url(
                "ghe.example",
                &github_api_base("ghe.example", &none),
                false,
                &none,
                "acme",
                "board",
                &sha,
            ),
            format!("https://ghe.example/api/v3/repos/acme/board/tarball/{sha}")
        );
        assert_eq!(
            source_tarball_url(
                GITHUB_HOST,
                "https://api.github.com",
                false,
                &none,
                "acme",
                "board",
                &sha,
            ),
            format!("https://codeload.github.com/acme/board/tar.gz/{sha}")
        );

        on_loopback(async {
            let main = sha_of('a');
            let mut repo = repo_at(&main);
            repo.private = true;
            let github = FakeGithub::start(
                "board",
                "/api/v3",
                Some("ghe_token"),
                repo,
                BTreeMap::from([(main.clone(), package_tarball("board", &main, "acme.board"))]),
                Vec::new(),
            )
            .await;
            let credentials = account_on(&github, "ghe.example", "/api/v3", "ghe_token");
            // The github.com overrides point at the same server without the
            // prefix: used for Enterprise, every request would miss.
            let source = with_accounts(&github, &credentials);
            let input = "https://ghe.example/acme/board/tree/main";
            let resolved = source
                .resolve(&spec(input), &source_ctx())
                .await
                .expect("resolve");
            assert_eq!(
                resolved,
                ResolvedSource::Github {
                    host: "ghe.example".to_owned(),
                    owner: OWNER.to_owned(),
                    repo: "board".to_owned(),
                    subdir: None,
                    git_ref: branch("main"),
                    commit: main.clone(),
                    asset: None,
                }
            );
            let staging = tempfile::tempdir().expect("staging");
            let staged = source
                .fetch(&spec(input), &resolved, staging.path(), &source_ctx())
                .await
                .expect("fetch");
            assert_eq!(staged.manifest.id.to_string(), "acme.board");
            let paths = github.api_paths();
            assert!(!paths.is_empty());
            assert!(
                paths
                    .iter()
                    .all(|path| path.starts_with("/api/v3/repos/acme/board")),
                "{paths:?}"
            );
            assert!(paths.contains(&format!("/api/v3/repos/acme/board/tarball/{main}")));
            assert!(credentials.asked().iter().all(|host| host == "ghe.example"));
        })
        .await;
    }

    #[tokio::test]
    async fn github_token_is_not_sent_to_codeload() {
        on_loopback(async {
            let main = sha_of('a');
            let github = FakeGithub::start(
                "board",
                "",
                Some("ghp_public"),
                repo_at(&main),
                BTreeMap::from([(main.clone(), package_tarball("board", &main, "acme.board"))]),
                Vec::new(),
            )
            .await;
            let credentials = account_on(&github, GITHUB_HOST, "", "ghp_public");
            let source = with_accounts(&github, &credentials);
            let input = "github:acme/board#main";
            let resolved = source
                .resolve(&spec(input), &source_ctx())
                .await
                .expect("resolve");
            let staging = tempfile::tempdir().expect("staging");
            source
                .fetch(&spec(input), &resolved, staging.path(), &source_ctx())
                .await
                .expect("fetch");

            let tarball = github
                .api
                .seen()
                .into_iter()
                .find(|seen| seen.path() == format!("/repos/acme/board/tarball/{main}"))
                .expect("the API's tarball endpoint");
            assert_eq!(tarball.header("authorization"), Some("Bearer ghp_public"));
            let downloads = github.codeload.seen();
            assert_eq!(downloads.len(), 1);
            assert_eq!(downloads[0].path(), format!("/acme/board/tar.gz/{main}"));
            assert_eq!(downloads[0].header("authorization"), None);

            // The test override never replaces an account's own API: a
            // stored github.com token is not sent to the override's host.
            let real = Arc::new(FakeGitCredentials::with_token(
                GITHUB_HOST,
                "me",
                "ghp_real",
            ));
            let access = with_accounts(&github, &real)
                .access(GITHUB_HOST)
                .await
                .expect("access");
            assert_eq!(access.api_base, "https://api.github.com");
            assert!(access
                .bearer_for(&format!("{}/repos/acme/board", github.api.origin))
                .is_none());
            let anonymous_access = anonymous(&github)
                .access(GITHUB_HOST)
                .await
                .expect("access");
            assert_eq!(anonymous_access.api_base, github.api.origin);
        })
        .await;
    }

    #[tokio::test]
    async fn github_default_branch_without_release_asset() {
        on_loopback(async {
            let trunk = sha_of('a');
            let released = sha_of('c');
            let mut repo = FakeRepo {
                default_branch: "trunk".to_owned(),
                branches: BTreeMap::from([("trunk".to_owned(), trunk.clone())]),
                commits: BTreeSet::from([trunk.clone()]),
                ..FakeRepo::default()
            };
            repo.tags
                .insert("v1.0.0".to_owned(), FakeTag::Light(released.clone()));
            let github =
                FakeGithub::start("board", "", None, repo, BTreeMap::new(), Vec::new()).await;
            let source = anonymous(&github);
            let default_branch = GitRefResolution::DefaultBranch {
                name: "trunk".to_owned(),
            };

            // No release at all (404).
            let resolved = source
                .resolve(&spec("github:acme/board"), &source_ctx())
                .await
                .expect("resolve");
            assert_eq!(
                resolved,
                github_resolution("board", None, default_branch.clone(), &trunk)
            );
            assert!(resolved.is_movable(&spec("github:acme/board")));

            // A release without codeg-extension.zip.
            github.repo.lock().unwrap().release = Some(FakeRelease {
                tag: "v1.0.0".to_owned(),
                assets: vec![("other.zip".to_owned(), 3)],
            });
            let resolved = source
                .resolve(&spec("github:acme/board"), &source_ctx())
                .await
                .expect("resolve");
            assert_eq!(
                resolved,
                github_resolution("board", None, default_branch.clone(), &trunk)
            );

            // A subdirectory spec takes the source even when the release
            // has the asset (the asset is the repository's one package).
            github.repo.lock().unwrap().release = Some(FakeRelease {
                tag: "v1.0.0".to_owned(),
                assets: vec![(RELEASE_ASSET_NAME.to_owned(), 4)],
            });
            let releases_asked = github
                .api_paths()
                .iter()
                .filter(|path| path.ends_with("/releases/latest"))
                .count();
            let resolved = source
                .resolve(&spec("github:acme/board/ext"), &source_ctx())
                .await
                .expect("resolve");
            assert_eq!(
                resolved,
                github_resolution("board", Some("ext"), default_branch, &trunk)
            );
            assert_eq!(
                github
                    .api_paths()
                    .iter()
                    .filter(|path| path.ends_with("/releases/latest"))
                    .count(),
                releases_asked
            );
        })
        .await;
    }

    /// An install record of the minimal package `id` from `spec`.
    fn record_of(
        dir: &Path,
        id: &str,
        spec: SourceSpec,
        resolved: ResolvedSource,
    ) -> InstallRecord {
        let package = dir.join(id);
        write_minimal_package(&package, id).expect("package");
        let staged = StagedPackage::inspect(
            &package,
            ExecutableBits::FromDisk,
            resolved.clone(),
            Integrity::LocalCopy,
            &HostCompat::current(),
            &PackageRules::self_installed(),
        )
        .expect("inspect");
        InstallRecord {
            id: staged.manifest.id.clone(),
            generation: RecordGeneration::new(1),
            version: staged.manifest.version.clone(),
            content_sha256: staged.content_sha256.clone(),
            consent_sha256: staged.consent_sha256.clone(),
            grants: staged.grants.clone(),
            executables: BTreeSet::new(),
            source: SourceProvenance {
                input: spec.to_string(),
                spec,
                resolved,
            },
            enabled: true,
            auto_answer_permissions: true,
            open_url_origins: Default::default(),
            keep_pages_alive: None,
            stop_intent: None,
            settings: None,
            settings_repair: None,
            previous: None,
            installed_at_ms: 1,
            updated_at_ms: 1,
            extra: serde_json::Map::new(),
        }
    }

    fn github_record(dir: &Path, id: &str, host: &str) -> InstallRecord {
        let spec = SourceSpec::Github {
            host: host.to_owned(),
            owner: OWNER.to_owned(),
            repo: "board".to_owned(),
            subdir: None,
            git_ref: Some("main".to_owned()),
        };
        let resolved = ResolvedSource::Github {
            host: host.to_ascii_lowercase(),
            owner: OWNER.to_owned(),
            repo: "board".to_owned(),
            subdir: None,
            git_ref: branch("main"),
            commit: sha_of('a'),
            asset: None,
        };
        record_of(dir, id, spec, resolved)
    }

    /// The installer's state over `dir`, with `credentials` (nothing is
    /// started).
    async fn installer_ctx(
        dir: &Path,
        credentials: Arc<dyn GitCredentialProvider>,
    ) -> Arc<ExtensionsCtx> {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let lifecycle: Arc<dyn ExtensionLifecycle> = FakeLifecycle::new();
        let installer = ExtensionInstaller::new(InstallerDeps {
            layout: ExtensionsLayout::new(dir.join("extensions")),
            data_dir: dir.to_path_buf(),
            db: db.conn,
            emitter: EventEmitter::Noop,
            harness: harness_factory("http://127.0.0.1:9", dir),
            lifecycle,
            sources: Arc::new(Sources::default()),
            git_credentials: credentials,
            secrets: Arc::new(MemorySecrets::default()),
            overrides: SourceOverrides::default(),
            host: HostCompat::current(),
        });
        installer.ctx().clone()
    }

    #[tokio::test]
    async fn github_hosts_view_lists_github_and_installed_hosts() {
        let dir = tempfile::tempdir().expect("dir");
        let credentials = Arc::new(FakeGitCredentials::with_token(
            "ghe.one.example",
            "one-user",
            "ghe_one_token",
        ));
        credentials.make_unusable("ghe.two.example", "the keychain is locked");
        let provider: Arc<dyn GitCredentialProvider> = credentials.clone();
        let ctx = installer_ctx(dir.path(), provider).await;

        let packages = dir.path().join("packages");
        let mut records = InstallRecords::empty();
        let local = packages.join("local-src");
        let local_path = local.to_string_lossy().into_owned();
        for record in [
            github_record(&packages, "acme.gh", GITHUB_HOST),
            github_record(&packages, "acme.one", "GHE.One.Example"),
            github_record(&packages, "acme.two", "ghe.two.example"),
            github_record(&packages, "acme.again", "ghe.one.example"),
            record_of(
                &packages,
                "acme.local",
                SourceSpec::Dir {
                    path: local_path.clone(),
                },
                ResolvedSource::Dir { path: local_path },
            ),
        ] {
            records.extensions.insert(record.id.clone(), record);
        }
        std::fs::create_dir_all(ctx.layout.root()).expect("extensions root");
        std::fs::write(
            ctx.layout.records_file(),
            serde_json::to_vec_pretty(&records).expect("records"),
        )
        .expect("write records");

        let views = hosts_view(&ctx).await.expect("hosts view");
        assert_eq!(views.len(), 3, "{views:?}");
        assert_eq!(
            views[0],
            GithubHostView {
                host: GITHUB_HOST.to_owned(),
                username: None,
                problem: None,
            }
        );
        assert_eq!(
            views[1],
            GithubHostView {
                host: "ghe.one.example".to_owned(),
                username: Some("one-user".to_owned()),
                problem: None,
            }
        );
        assert_eq!(views[2].host, "ghe.two.example");
        assert_eq!(views[2].username, None);
        let problem = views[2].problem.as_deref().expect("a problem");
        assert!(problem.contains("the keychain is locked"), "{problem}");
        assert!(!problem.contains("ghe_one_token"));
        assert_eq!(
            credentials.asked(),
            vec![
                GITHUB_HOST.to_owned(),
                "ghe.one.example".to_owned(),
                "ghe.two.example".to_owned()
            ]
        );
    }
}
