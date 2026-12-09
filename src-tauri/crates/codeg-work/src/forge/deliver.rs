//! Delivering a reviewed task back to the forge it came from: push the work
//! branch, then adopt or open the pull request that carries it.
//!
//! This is the engine's THIRD settlement path (after "landed on the base
//! branch" and "accepted with nothing to land"), and the only one the engine
//! executes deterministically end to end — a local merge needs an agent because
//! it may have to resolve conflicts, while a push plus two REST calls has
//! nothing to decide.
//!
//! Two rules shape everything below:
//!
//! - **The identity is pinned to the account that triggered the task.** Not
//!   "the default account for this host" — a later `is_default` flip must not
//!   silently change who a branch is pushed as.
//! - **A pull request is adopted only on a four-way match** (head OID, head
//!   ref, base ref, head repo). One commit can legitimately have several pull
//!   requests open against different bases, so an OID alone would settle the
//!   task against the wrong one. Nothing short of all four is ever adopted —
//!   the task bounces back to review for a human instead of guessing. Whether
//!   a non-match licenses CREATING one is a separate question, and the reason
//!   `PrAdoption` distinguishes "the head/base pair is free" from "it is taken
//!   by another commit".

use std::path::Path;

use async_trait::async_trait;
use sea_orm::DatabaseConnection;
use serde::Deserialize;

use super::auth::ResolvedAuth;
use super::{
    cnb, gitea, github, gitlab, urlencode_query, web_origin, DeliveryTarget, ForgeError,
    ForgeItemKind, ForgeProvider,
};
use crate::app_error::AppCommandError;
use crate::models::WorkTaskExtSource;

/// Flatten a classified git failure into one line, git's own words included.
///
/// `AppCommandError`'s `Display` is `{message}` alone, and
/// `classify_remote_git_error` puts everything specific — the whole of git's
/// stderr — in `detail`. A plain `to_string()` here therefore hands the caller
/// nothing but "git push failed", and the delivery path has no second channel
/// to the failure: that one string is what a human reads. Losing the detail
/// there once cost a reader a long detour, because the caller filled the
/// silence with a guess about repository permissions when git had actually
/// said the branch was out of date.
///
/// The detail is bounded. It is arbitrary output from another program, and
/// this string does not just get read once — it is persisted on the task row
/// and rendered in the UI, so a server-side hook that answers a push with a
/// screenful of banner would otherwise all end up in the database. Git leads
/// with the part that identifies the failure and follows with hints, so a
/// prefix is the right thing to keep.
const MAX_GIT_DETAIL_CHARS: usize = 800;

fn git_failure_message(err: AppCommandError) -> String {
    match err
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        Some(detail) => format!("{}: {}", err.message, truncate_chars(&redact_userinfo(detail))),
        None => err.message,
    }
}

/// Blank out `scheme://user:secret@host` in text about to be shown and stored.
///
/// The account's token never travels in a URL — it reaches git through
/// `GIT_ASKPASS` — so this is not about that. It is about the URL git echoes
/// back in its errors: `web_origin` returns a self-hosted `server_url` verbatim,
/// so a user who typed credentials into their own forge address would have them
/// come back out here, in a string that is persisted and rendered. Cheap to
/// scrub, and this is a failure path where nothing is worth that risk.
pub fn redact_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_end) = rest.find("://") {
        let authority_start = scheme_end + "://".len();
        // The authority runs to the first character that can only follow it.
        // Quotes count: git wraps the URL in them ('https://…/repo.git/').
        let authority_end = rest[authority_start..]
            .find(|c: char| matches!(c, '/' | '?' | '#' | '\'' | '"') || c.is_whitespace())
            .map(|i| authority_start + i)
            .unwrap_or(rest.len());
        let authority = &rest[authority_start..authority_end];
        match authority.rfind('@') {
            Some(at) => {
                out.push_str(&rest[..authority_start]);
                out.push_str("***@");
                out.push_str(&authority[at + 1..]);
            }
            None => out.push_str(&rest[..authority_end]),
        }
        rest = &rest[authority_end..];
    }
    out.push_str(rest);
    out
}

/// Cut on a character boundary, never a byte one — git happily reports branch
/// names and hook banners in any encoding, and slicing those mid-codepoint
/// would panic on the failure path.
fn truncate_chars(text: &str) -> String {
    match text.char_indices().nth(MAX_GIT_DETAIL_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_string(),
    }
}

/// A pull request as far as delivery cares. Deliberately not the full API
/// object: everything here is either an adoption criterion or shown to the user.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ForgePr {
    pub number: i64,
    pub html_url: String,
    /// "open" | "closed" (GitHub has no separate "merged" state).
    pub state: String,
    pub merged: bool,
    pub head_sha: String,
    pub head_ref: String,
    /// `owner/repo` of the head — compared with `same_repo`, never `==`.
    pub head_repo: String,
    pub base_ref: String,
}

/// What to open, once we know nothing suitable exists yet.
#[derive(Debug, Clone)]
pub struct NewPullRequest<'a> {
    pub title: &'a str,
    pub head: &'a str,
    pub base: &'a str,
    pub body: &'a str,
    pub draft: bool,
}

/// Verdict of the four-way match. Only the first two settle a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrAdoption {
    /// Someone already merged it while the task sat in review — that IS the
    /// delivery, so the task settles rather than opening a duplicate.
    Merged(ForgePr),
    /// The pull request this delivery is about; settle and link to it.
    Open(ForgePr),
    /// Matches, but was closed without merging — a human decision the engine
    /// must not overrule by reopening or duplicating.
    ClosedUnmerged(ForgePr),
    /// A pull request for exactly this branch AND base exists, but its head is
    /// a different commit than the one we pushed — someone else moved the
    /// branch. Not adoptable (the anchor is the whole point), and not
    /// creatable either: GitHub refuses a second pull request for the same
    /// head/base pair. Its own verdict so the task bounces with that
    /// explanation instead of a 422.
    StaleHead(ForgePr),
    /// No pull request exists for this branch/base pair at all. The ONLY
    /// verdict that licenses creating one.
    NoMatch,
}

/// Pick the pull request this delivery may settle against.
///
/// All four criteria must hold. `head_sha` is the anchor (the OID we pushed),
/// but on its own it is not enough: the same commit can head several pull
/// requests aimed at different bases, and a fork's branch can carry the same
/// name. Ordering among matches is merged → open → closed, so a merged
/// outcome is never masked by a stale closed duplicate.
pub fn adopt_pull_request(
    prs: Vec<ForgePr>,
    expected_head: &str,
    remote_branch: &str,
    base_branch: &str,
    owner_repo: &str,
) -> PrAdoption {
    let matches: Vec<&ForgePr> = prs
        .iter()
        .filter(|pr| {
            // Git object ids are lowercase hex on both sides; compare
            // case-insensitively anyway rather than depend on that.
            pr.head_sha.eq_ignore_ascii_case(expected_head)
                && pr.head_ref == remote_branch
                && pr.base_ref == base_branch
                && super::same_repo(&pr.head_repo, owner_repo)
        })
        .collect();
    if let Some(pr) = matches.iter().find(|pr| pr.merged) {
        return PrAdoption::Merged((*pr).clone());
    }
    if let Some(pr) = matches.iter().find(|pr| pr.state == "open") {
        return PrAdoption::Open((*pr).clone());
    }
    if let Some(pr) = matches.into_iter().next() {
        return PrAdoption::ClosedUnmerged(pr.clone());
    }
    // Nothing matched all four. Before reporting "none", separate the two very
    // different reasons: a pull request already OPEN for this exact branch and
    // base but headed by another commit cannot be duplicated (GitHub answers
    // 422), while a pull request from this branch to a DIFFERENT base is no
    // obstacle at all — one branch may legitimately have several open pull
    // requests as long as each targets its own base.
    let stale_head = prs.into_iter().find(|pr| {
        pr.state == "open"
            && pr.head_ref == remote_branch
            && pr.base_ref == base_branch
            && super::same_repo(&pr.head_repo, owner_repo)
    });
    match stale_head {
        Some(pr) => PrAdoption::StaleHead(pr),
        None => PrAdoption::NoMatch,
    }
}

/// Everything a delivery step needs that is NOT operation-specific. All of it
/// is server-derived: the caller passes coordinates, never URLs or tokens.
pub struct DeliveryCtx<'a> {
    pub conn: &'a DatabaseConnection,
    /// codeg data dir — where the GIT_ASKPASS helper script lives.
    pub data_dir: &'a Path,
    /// The forge this task came from, read back from its own provenance —
    /// never "whatever this host looks like now". Every method below routes on
    /// it, and it is also what picks which credential may be spent.
    pub provider: ForgeProvider,
    pub server_host: &'a str,
    /// The account pinned at trigger time. A missing/foreign id is an error,
    /// never a fallback to some other identity.
    pub account_id: &'a str,
    pub owner_repo: &'a str,
}

/// The three forge operations a delivery performs.
///
/// A trait rather than free functions because the engine tests must exercise
/// the whole delivery state machine — every failure point, both recovery
/// branches, the reconcile race — without a network or a credential store. The
/// production implementation resolves auth from the OS keyring, which a unit
/// test must never touch. The wire shapes themselves are covered separately,
/// against a real HTTP server (see this module's tests).
#[async_trait]
pub trait ForgeDeliveryApi: Send + Sync {
    /// Publish `commit` as `remote_branch` on `repo` — the repository the
    /// push lands in: the source repository for a task's own branch, the
    /// recorded HEAD repository for a pull-request push-back (the same
    /// repository except when the pull request comes from a fork).
    /// `commit` is the work-branch tip the delivery snapshotted before its
    /// CAS — never whatever the branch points at by the time this runs (see
    /// [`push_refspec`]). Fast-forward only — a rejected push means that
    /// branch has another owner and the task must go back to a human.
    async fn push_branch(
        &self,
        ctx: &DeliveryCtx<'_>,
        worktree_path: &str,
        repo: &str,
        commit: &str,
        remote_branch: &str,
    ) -> Result<(), String>;

    /// Pull requests whose head is `head_branch` in the source repository, in
    /// ANY state — a merged or closed one is exactly what recovery must see.
    async fn find_pulls(
        &self,
        ctx: &DeliveryCtx<'_>,
        head_branch: &str,
    ) -> Result<Vec<ForgePr>, String>;

    async fn create_pull(
        &self,
        ctx: &DeliveryCtx<'_>,
        req: &NewPullRequest<'_>,
    ) -> Result<ForgePr, String>;

    /// One pull request by number — how a task that IS a pull request checks
    /// what it is delivering into. Its number is part of the task's source
    /// key, so this is a lookup, not a search. The same lookup serves a task
    /// that stayed in review after an earlier delivery: the pull request that
    /// one opened is recorded on its row by number.
    async fn get_pull(&self, ctx: &DeliveryCtx<'_>, number: i64) -> Result<ForgePr, String>;

    /// Where a task WITHOUT forge provenance delivers: the repository the
    /// project checkout at `project_path` names as its `origin` — when that is
    /// a forge codeg speaks — and the account that speaks for its host (the
    /// host's default, the one the repository panel reads with). Asked once,
    /// at such a task's first delivery; the engine pins the answer on the row
    /// (see [`DeliveryTarget`]).
    ///
    /// On the trait for the same reason as everything else here: the answer
    /// comes from the OS keyring and, for a host nothing declares, from a
    /// network probe — neither of which a unit test may touch.
    async fn local_target(
        &self,
        conn: &DatabaseConnection,
        project_path: &str,
    ) -> Result<DeliveryTarget, String>;

    /// Fetch `remote_ref` from the source repository into `local_ref` inside
    /// `repo_path`, and return the OID it landed on.
    ///
    /// This exists because a task triggered from a pull/merge request is the
    /// only setup path in the engine that needs the NETWORK, and it needs it
    /// with the account the task was triggered by. Reaching for the folder's
    /// `origin` instead would work for public repositories and fail for
    /// private ones — the folder's remote may be SSH, or HTTPS with no cached
    /// credential — which is the one case a work tool has to get right.
    async fn fetch_ref(
        &self,
        ctx: &DeliveryCtx<'_>,
        repo_path: &str,
        remote_ref: &str,
        local_ref: &str,
    ) -> Result<String, String>;

    /// Current tip of `base_branch` on the SOURCE repository, fetched into the
    /// local object store so the caller can run ancestry checks against it.
    ///
    /// `None` when it cannot be read at all (offline, no read access). The
    /// caller treats that as "cannot prove anything" and carries on — the push
    /// that follows uses the same URL and the same credentials, so it will
    /// report the real problem with a far better message than a guess here.
    async fn remote_base_tip(
        &self,
        ctx: &DeliveryCtx<'_>,
        worktree_path: &str,
        base_branch: &str,
    ) -> Option<String>;

    /// Comment on the item the task came from. Returns the comment's URL.
    /// Runs off the settlement path: a task is finished whether or not this
    /// succeeds.
    ///
    /// `kind` is not decoration — GitHub serves issue and pull-request
    /// comments from one endpoint, GitLab from two, and posting to the wrong
    /// one lands on a different item or 404s.
    async fn comment_issue(
        &self,
        ctx: &DeliveryCtx<'_>,
        kind: ForgeItemKind,
        number: i64,
        body: &str,
    ) -> Result<String, String>;
}

/// Production implementation: real keyring, real git, real forge. Each method
/// routes on `ctx.provider`; the engine holds exactly one of these, so a task
/// is never asked which API it wants — its provenance already said.
pub struct ForgeDelivery;

#[async_trait]
impl ForgeDeliveryApi for ForgeDelivery {
    async fn push_branch(
        &self,
        ctx: &DeliveryCtx<'_>,
        worktree_path: &str,
        repo: &str,
        commit: &str,
        remote_branch: &str,
    ) -> Result<(), String> {
        // Git is git: the same explicit-URL push with the same pinned
        // credentials works against both forges.
        let auth = resolve(ctx).await?;
        push_work_branch(ctx, &auth, worktree_path, repo, commit, remote_branch).await
    }

    async fn find_pulls(
        &self,
        ctx: &DeliveryCtx<'_>,
        head_branch: &str,
    ) -> Result<Vec<ForgePr>, String> {
        let auth = resolve(ctx).await?;
        match ctx.provider {
            ForgeProvider::GitHub => find_pulls(&auth, ctx.owner_repo, head_branch).await,
            ForgeProvider::GitLab => {
                gitlab::find_merge_requests(&auth, ctx.owner_repo, head_branch).await
            }
            ForgeProvider::Gitea => {
                gitea::find_pulls(&auth, ctx.owner_repo, head_branch).await
            }
            ForgeProvider::Cnb => cnb::find_pulls(&auth, ctx.owner_repo, head_branch).await,
        }
        .map_err(|e| e.to_string())
    }

    async fn create_pull(
        &self,
        ctx: &DeliveryCtx<'_>,
        req: &NewPullRequest<'_>,
    ) -> Result<ForgePr, String> {
        let auth = resolve(ctx).await?;
        match ctx.provider {
            ForgeProvider::GitHub => create_pull(&auth, ctx.owner_repo, req).await,
            ForgeProvider::GitLab => {
                gitlab::create_merge_request(&auth, ctx.owner_repo, req).await
            }
            ForgeProvider::Gitea => gitea::create_pull(&auth, ctx.owner_repo, req).await,
            ForgeProvider::Cnb => cnb::create_pull(&auth, ctx.owner_repo, req).await,
        }
        .map_err(|e| e.to_string())
    }

    async fn get_pull(&self, ctx: &DeliveryCtx<'_>, number: i64) -> Result<ForgePr, String> {
        let auth = resolve(ctx).await?;
        match ctx.provider {
            ForgeProvider::GitHub => get_pull(&auth, ctx.owner_repo, number).await,
            ForgeProvider::GitLab => {
                gitlab::get_merge_request(&auth, ctx.owner_repo, number).await
            }
            ForgeProvider::Gitea => gitea::get_pull(&auth, ctx.owner_repo, number).await,
            ForgeProvider::Cnb => cnb::get_pull(&auth, ctx.owner_repo, number).await,
        }
        .map_err(|e| e.to_string())
    }

    async fn local_target(
        &self,
        conn: &DatabaseConnection,
        project_path: &str,
    ) -> Result<DeliveryTarget, String> {
        // The repository panel's own reading of the folder — the same remote,
        // the same mount-path stripping, the same `recognized` rule — so the
        // board offers a pull request exactly where the panel can read one.
        let remote = crate::commands::forge::forge_remote_at(conn, project_path)
            .await
            .map_err(|e| e.message)?
            .ok_or_else(|| {
                "this project has no `origin` remote on GitHub, GitLab, Gitea or CNB to deliver to"
                    .to_string()
            })?;
        if !remote.supported {
            return Err(ForgeError::UnsupportedHost {
                host: remote.server_host,
            }
            .to_string());
        }
        let auth = super::resolve_forge_auth(conn, remote.provider, &remote.server_host, None)
            .await
            .map_err(|e| match e {
                ForgeError::NoAccount { provider, host } => format!(
                    "no {} account for {host} — add one under Settings → Version Control, then \
                     deliver",
                    provider.display_name()
                ),
                other => other.to_string(),
            })?;
        Ok(DeliveryTarget {
            provider: remote.provider,
            server_host: remote.server_host,
            account_id: auth.account_id,
            owner_repo: remote.owner_repo,
        })
    }

    async fn fetch_ref(
        &self,
        ctx: &DeliveryCtx<'_>,
        repo_path: &str,
        remote_ref: &str,
        local_ref: &str,
    ) -> Result<String, String> {
        let auth = resolve(ctx).await?;
        fetch_into_ref(ctx, &auth, repo_path, remote_ref, local_ref).await
    }

    async fn remote_base_tip(
        &self,
        ctx: &DeliveryCtx<'_>,
        worktree_path: &str,
        base_branch: &str,
    ) -> Option<String> {
        let auth = resolve(ctx).await.ok()?;
        fetch_base_tip(ctx, &auth, worktree_path, base_branch).await
    }

    async fn comment_issue(
        &self,
        ctx: &DeliveryCtx<'_>,
        kind: ForgeItemKind,
        number: i64,
        body: &str,
    ) -> Result<String, String> {
        let auth = resolve(ctx).await?;
        match ctx.provider {
            ForgeProvider::GitHub => create_issue_comment(&auth, ctx.owner_repo, number, body).await,
            ForgeProvider::GitLab => gitlab::create_note(&auth, ctx.owner_repo, kind, number, body)
                .await
                // The write-back wants the LINK; the composer wants the whole
                // comment. Same one request either way — and an anchor that did
                // not survive sanitizing must not fail a comment that was
                // posted (see `create_issue_comment`).
                .map(|comment| comment.html_url.unwrap_or_default()),
            // No kind here either: a pull request is an issue at Gitea, exactly
            // as at GitHub, and one collection serves both.
            ForgeProvider::Gitea => gitea::create_comment(&auth, ctx.owner_repo, number, body)
                .await
                .map(|comment| comment.html_url.unwrap_or_default()),
            ForgeProvider::Cnb => cnb::create_comment(&auth, ctx.owner_repo, kind, number, body)
                .await
                .map(|comment| comment.html_url.unwrap_or_default()),
        }
        .map_err(|e| e.to_string())
    }
}

async fn resolve(ctx: &DeliveryCtx<'_>) -> Result<ResolvedAuth, String> {
    super::resolve_forge_auth(ctx.conn, ctx.provider, ctx.server_host, Some(ctx.account_id))
        .await
        .map_err(|e| e.to_string())
}

/// `GET /repos/{o}/{r}/pulls?head={owner}:{branch}&state=all`.
///
/// Unlike `assignee`/`labels` (silently ignored by this endpoint — see
/// `github.rs`), the `head` filter IS applied; verified against the live API
/// before this was written. The four-way match still runs locally afterwards:
/// the filter is a pre-select, never the decision.
pub async fn find_pulls(
    auth: &ResolvedAuth,
    owner_repo: &str,
    head_branch: &str,
) -> Result<Vec<ForgePr>, ForgeError> {
    let repo = super::normalize_repo(owner_repo)
        .ok_or_else(|| ForgeError::Invalid(format!("bad repository path: {owner_repo}")))?;
    let owner = repo
        .split('/')
        .next()
        .ok_or_else(|| ForgeError::Invalid(format!("bad repository path: {owner_repo}")))?;
    let url = format!(
        "{}/repos/{}/pulls?head={}:{}&state=all&per_page=100",
        auth.api_base,
        repo,
        owner,
        urlencode_query(head_branch)
    );
    let raw: Vec<RawPull> = github::api_get(auth, &url)
        .await?
        .json()
        .await
        .map_err(|e| ForgeError::Network(format!("bad pulls payload: {e}")))?;
    Ok(raw.into_iter().map(ForgePr::from).collect())
}

/// `GET /repos/{o}/{r}/pulls/{n}` — one pull request by number.
///
/// The list rows the workbench shows carry no refs at all (they come from
/// `/issues`), so this is what turns "PR #12" into something checkoutable: the
/// head ref, the head OID, the repository the head lives in (fork or not) and
/// the base ref.
pub async fn get_pull(
    auth: &ResolvedAuth,
    owner_repo: &str,
    number: i64,
) -> Result<ForgePr, ForgeError> {
    let repo = super::normalize_repo(owner_repo)
        .ok_or_else(|| ForgeError::Invalid(format!("bad repository path: {owner_repo}")))?;
    if number <= 0 {
        return Err(ForgeError::Invalid(format!("bad work item number: {number}")));
    }
    let url = format!("{}/repos/{repo}/pulls/{number}", auth.api_base);
    let raw: RawPull = github::api_get(auth, &url)
        .await?
        .json()
        .await
        .map_err(|e| ForgeError::Network(format!("bad pull payload: {e}")))?;
    Ok(ForgePr::from(raw))
}

/// Whether a task may be created for this pull request — and if not, why not,
/// in the words the user gets.
///
/// Every refusal here answers ONE question: when the agent is finished, is
/// there somewhere for its commits to go? A task that cannot be delivered also
/// cannot be merged locally (that would take the pull request's changes in
/// behind its author's back, so the engine refuses it), which would leave it
/// stuck in review with no acceptance at all. Refusing at the only moment the
/// user can still choose something else is the whole point.
///
/// A change from a FORK has such a place: its own branch in the fork — the
/// checkout never needed it (both forges publish the head under a server-side
/// ref on this repository), and the delivery pushes to the fork with the same
/// pinned credentials, which the forge grants when the author allowed
/// maintainer edits. That grant cannot be read reliably up front, so it is not
/// gated here: a refused push bounces the task back to review with the reason,
/// and a review turn that added no commits settles without pushing at all.
/// What IS refused is a fork codeg cannot even name — a deleted or invisible
/// head repository — because a push there can never work for anyone.
pub fn pull_is_workable(
    provider: ForgeProvider,
    pull: &ForgePr,
    owner_repo: &str,
) -> Result<(), String> {
    let noun = provider.change_noun();
    if !super::same_repo(&pull.head_repo, owner_repo)
        && super::normalize_repo(&pull.head_repo).is_none()
    {
        return Err(format!(
            "{noun} #{} comes from a fork whose repository codeg cannot see (it may be private \
             or deleted), so there would be no way to push work back to it",
            pull.number
        ));
    }
    // A closed-but-unmerged pull request is fine: it can be reopened, and the
    // delivery says so. A MERGED one cannot be reopened by anyone.
    if pull.merged {
        return Err(format!(
            "{noun} #{} is already merged — a merged {noun} cannot be reopened, so there would \
             be nowhere to deliver the work",
            pull.number
        ));
    }
    if pull.head_ref.trim().is_empty() || pull.head_sha.trim().is_empty() {
        return Err(format!(
            "{noun} #{} does not report a head branch to work on",
            pull.number
        ));
    }
    Ok(())
}

pub async fn create_pull(
    auth: &ResolvedAuth,
    owner_repo: &str,
    req: &NewPullRequest<'_>,
) -> Result<ForgePr, ForgeError> {
    let repo = super::normalize_repo(owner_repo)
        .ok_or_else(|| ForgeError::Invalid(format!("bad repository path: {owner_repo}")))?;
    let url = format!("{}/repos/{}/pulls", auth.api_base, repo);
    let body = serde_json::json!({
        "title": req.title,
        "head": req.head,
        "base": req.base,
        "body": req.body,
        "draft": req.draft,
    });
    let raw: RawPull = github::api_post(auth, &url, &body)
        .await?
        .json()
        .await
        .map_err(|e| ForgeError::Network(format!("bad pull payload: {e}")))?;
    Ok(ForgePr::from(raw))
}

/// `POST /repos/{o}/{r}/issues/{n}/comments` — the issue-comments endpoint,
/// which is also the one that comments on a pull request (GitHub models a PR
/// as an issue; `/pulls/{n}/comments` is for review comments on a diff line,
/// which is not what this is).
pub async fn create_issue_comment(
    auth: &ResolvedAuth,
    owner_repo: &str,
    number: i64,
    body: &str,
) -> Result<String, ForgeError> {
    // One spelling of the endpoint, shared with the panel's own composer — two
    // copies of a write path are two chances for one of them to drift onto the
    // review-comment collection. The write-back only wants the link, and takes
    // an empty one over a failure: the comment IS posted at this point, and
    // failing the delivery over a URL that did not survive sanitizing would
    // report a write-back that did happen as one that did not.
    let comment = github::create_comment(auth, owner_repo, number, body).await?;
    Ok(comment.html_url.unwrap_or_default())
}

/// Push over an explicit HTTPS URL rather than the folder's configured remote:
/// the repository may well use an SSH remote (which would bypass credential
/// injection entirely), and the identity here must be the pinned account, not
/// whatever git's helper chain answers with.
///
/// `repo` — not `ctx.owner_repo` — is where the push lands: a pull request
/// from a fork pushes back to the fork, while every context-level operation
/// (comments, pull-request lookups) stays on the source repository.
async fn push_work_branch(
    ctx: &DeliveryCtx<'_>,
    auth: &ResolvedAuth,
    worktree_path: &str,
    repo: &str,
    commit: &str,
    remote_branch: &str,
) -> Result<(), String> {
    // Everything here is interpolated into a URL or a refspec. Validate
    // BEFORE building either.
    let repo = super::normalize_repo(repo)
        .ok_or_else(|| format!("bad repository path: {repo}"))?;
    let refspec = push_refspec(commit, remote_branch)?;
    let url = format!("{}/{}.git", web_origin(auth), repo);

    let mut cmd = crate::process::tokio_command("git");
    cmd.args(["push", &url, &refspec])
        .current_dir(worktree_path)
        .stdin(std::process::Stdio::null());
    with_credentials(&mut cmd, ctx, auth);

    let output = cmd
        .output()
        .await
        .map_err(|e| format!("could not run git push: {e}"))?;
    if !output.status.success() {
        return Err(git_failure_message(
            crate::commands::folders::classify_remote_git_error("push", &output.stderr),
        ));
    }
    Ok(())
}

/// `git fetch <url> +<remote_ref>:<local_ref>` with the pinned account's
/// credentials, then the OID that ref now points at.
///
/// A NAMED destination ref rather than `FETCH_HEAD`: `FETCH_HEAD` belongs to
/// whichever worktree wrote it last, and these fetches run in the shared
/// project folder where two task setups can be in flight at once.
async fn fetch_into_ref(
    ctx: &DeliveryCtx<'_>,
    auth: &ResolvedAuth,
    repo_path: &str,
    remote_ref: &str,
    local_ref: &str,
) -> Result<String, String> {
    let url = format!("{}/{}.git", web_origin(auth), ctx.owner_repo);
    let refspec = format!("+{remote_ref}:{local_ref}");
    let mut cmd = crate::process::tokio_command("git");
    cmd.args(["fetch", "--quiet", &url, &refspec])
        .current_dir(repo_path)
        .stdin(std::process::Stdio::null());
    with_credentials(&mut cmd, ctx, auth);
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("could not run git fetch: {e}"))?;
    if !out.status.success() {
        return Err(git_failure_message(
            crate::commands::folders::classify_remote_git_error("fetch", &out.stderr),
        ));
    }
    crate::work_task::git::rev_parse(repo_path, local_ref)
        .await
        .map_err(|e| e.to_string())
}

/// `git fetch <push-url> refs/heads/<base>` + `rev-parse FETCH_HEAD`, run in
/// the task worktree so the fetched commit lands in the repository's shared
/// object store — an ancestry test needs the object, not just its id.
async fn fetch_base_tip(
    ctx: &DeliveryCtx<'_>,
    auth: &ResolvedAuth,
    worktree_path: &str,
    base_branch: &str,
) -> Option<String> {
    ensure_pushable_branch(base_branch).ok()?;
    let url = format!("{}/{}.git", web_origin(auth), ctx.owner_repo);
    let mut cmd = crate::process::tokio_command("git");
    cmd.args(["fetch", "--quiet", &url, &format!("refs/heads/{base_branch}")])
        .current_dir(worktree_path)
        .stdin(std::process::Stdio::null());
    with_credentials(&mut cmd, ctx, auth);
    let fetched = cmd.output().await.ok()?;
    if !fetched.status.success() {
        tracing::info!(target: "codeg_lib::forge::deliver", 
            "[forge] could not read the remote base branch: {}",
            String::from_utf8_lossy(&fetched.stderr).trim()
        );
        return None;
    }
    crate::work_task::git::rev_parse(worktree_path, "FETCH_HEAD")
        .await
        .ok()
}

/// GIT_ASKPASS + an emptied helper chain, carrying the PINNED account's
/// token. Injection is best-effort by design: a public repository can be read
/// and (with the right remote) written without credentials, and the git
/// command itself reports the real failure when they were needed.
fn with_credentials(cmd: &mut tokio::process::Command, ctx: &DeliveryCtx<'_>, auth: &ResolvedAuth) {
    // Never let git fall back to asking a human: these commands run on the
    // engine's own task, with no terminal attached to answer on, so a prompt
    // is not a question — it is a hang that holds the delivery's in-flight
    // claim until the process dies.
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    match crate::git_credential::ensure_askpass_script(ctx.data_dir) {
        Ok(askpass) => {
            // CNB's git server takes the FIXED username `cnb` with the token
            // as the password, whatever the account's login is — see
            // `git_credential::git_username_for`.
            let username = if ctx.provider == ForgeProvider::Cnb {
                crate::git_credential::CNB_GIT_USERNAME
            } else if auth.username.trim().is_empty() {
                // No forge checks the username when the password is a token
                // (Gitea looks the token up and authenticates by it, ignoring
                // whatever name came with it), but git insists on having one;
                // these are each ecosystem's conventional placeholder — Gitea's
                // is GitHub's, which is what its own Actions runner sends.
                match ctx.provider {
                    ForgeProvider::GitHub | ForgeProvider::Gitea => "x-access-token",
                    ForgeProvider::GitLab => "oauth2",
                    ForgeProvider::Cnb => crate::git_credential::CNB_GIT_USERNAME,
                }
            } else {
                auth.username.trim()
            };
            crate::git_credential::inject_credentials(cmd, username, &auth.token, &askpass);
        }
        Err(e) => {
            tracing::warn!(target: "codeg_lib::forge::deliver", "[forge] no askpass helper for the delivery: {e}");
            cmd.env("GIT_TERMINAL_PROMPT", "0");
        }
    }
}

fn ensure_pushable_branch(branch: &str) -> Result<(), String> {
    crate::commands::folders::ensure_pushable_branch_name(branch).map_err(|e| e.to_string())
}

/// The refspec a delivery pushes with: the snapshotted COMMIT, never a branch
/// name. A branch is resolved when git runs, so anything that moves it between
/// the delivery's snapshot and the push — a commit landing in the worktree, a
/// reset — would publish a commit the delivery never decided on, and the
/// settle would then record it as this task's. Naming the commit publishes
/// exactly the one the delivery checked, and leaves whatever moved local
/// (the cleanup that follows keeps such a worktree for it).
///
/// The destination is fully qualified: git cannot infer one for a raw commit,
/// and a short name goes through git's revision resolution, where a
/// same-named tag makes it ambiguous (the project's existing push path
/// documents the same trap).
fn push_refspec(commit: &str, remote_branch: &str) -> Result<String, String> {
    let is_oid = matches!(commit.len(), 40 | 64) && commit.chars().all(|c| c.is_ascii_hexdigit());
    if !is_oid {
        return Err(format!("not a commit id: '{commit}'"));
    }
    ensure_pushable_branch(remote_branch)?;
    Ok(format!("{commit}:refs/heads/{remote_branch}"))
}

/// How a codeg task id is written into text that lands on a forge.
///
/// The number is codeg-local: it names a row in this workspace's task list,
/// not anything in the repository the text is posted to. Both halves of the
/// form below carry weight — neither is decoration:
///
/// - Dropping the `#` is what stops the ISSUE reference. `#27` is a reference
///   on both GitHub and GitLab; left bare it autolinks to whatever their own
///   issue, pull request or merge request 27 happens to be, pointing readers
///   of the thread at an unrelated page that looks authoritative.
/// - The code span is what stops the COMMIT reference. Every decimal digit is
///   also a hex digit, so a long enough id is a valid abbreviated sha:
///   GitHub linkifies a bare `5899977` when some commit in that repository
///   starts with it. Reference scanners skip code spans, which is what keeps
///   this safe once ids grow past six digits.
fn task_ref(task_id: i32) -> String {
    format!("`{task_id}`")
}

/// Body of the pull request codeg opens. `Closes #N` is what links it to the
/// issue: GitHub's native closing keyword beats an API `close` call — it fires
/// only if the pull request actually merges, and only into the right branch.
/// That reference is the intended one; the task id beside it is not, hence
/// [`task_ref`].
///
/// `free` is the description the user approved (see [`with_description`]).
pub fn pull_request_body(
    issue_url: &str,
    issue_number: i64,
    task_id: i32,
    free: Option<&str>,
) -> String {
    let task = task_ref(task_id);
    with_description(
        free,
        format!(
            "Closes #{issue_number}\n\n\
             Prepared by [codeg]({CODEG_HOME}) work task {task} \
             from {issue_url}.\n\n\
             Review the diff before merging — the task ran against issue text \
             written by an external author."
        ),
        1,
    )
}

/// Body of the pull request codeg opens for a task made from several related
/// issues: `Closes #N` for each issue its user chose to close, the rest
/// referenced, so their threads link to it without being closed by it.
///
/// ONE keyword per line, per issue. That is the only spelling every forge
/// codeg speaks closes on: a list after one keyword (`Closes #1, #2`) closes
/// both on GitLab, and only `#1` on Gitea and Forgejo. Like the one-issue
/// body, it is built from coordinates and the task id alone.
pub fn issues_pull_request_body(
    items: &[(i64, &str)],
    closes: &[i64],
    task_id: i32,
    free: Option<&str>,
) -> String {
    let task = task_ref(task_id);
    let mut out = String::new();
    for (number, _) in items.iter().filter(|(number, _)| closes.contains(number)) {
        out.push_str(&format!("Closes #{number}\n"));
    }
    let related: Vec<String> = items
        .iter()
        .filter(|(number, _)| !closes.contains(number))
        .map(|(number, _)| format!("#{number}"))
        .collect();
    if !related.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("Related to {}\n", related.join(", ")));
    }
    let urls: Vec<String> = items.iter().map(|(_, url)| url.to_string()).collect();
    // The paragraphs before the provenance line: the closing lines, then the
    // related ones — each one paragraph when present.
    let references = out.trim().split("\n\n").filter(|p| !p.is_empty()).count();
    out.push_str(&format!(
        "\nPrepared by [codeg]({CODEG_HOME}) work task {task} \
         from {}.\n\n\
         Review the diff before merging — the task ran against issue text \
         written by external authors.",
        and_list(&urls)
    ));
    with_description(free, out, references)
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(parts: &[String]) -> String {
    match parts.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// Body of the pull request codeg opens for a task WITHOUT forge provenance.
/// There is no issue to close and no external author whose text the task ran
/// against, so it says only where the change came from. Built from the task id
/// alone, like every text codeg posts on its own: nothing an agent wrote
/// reaches a forge unless its user puts it there.
///
/// `free` is the description the user approved (see [`with_description`]).
///
/// A task an extension created may name what it is about (`ext_source`): one
/// more line after the provenance, [`source_line`] — two short fields the
/// extension gateway checked, escaped, never free text.
pub fn local_pull_request_body(
    task_id: i32,
    ext_source: Option<&WorkTaskExtSource>,
    free: Option<&str>,
) -> String {
    let mut fixed = format!(
        "Prepared by [codeg]({CODEG_HOME}) work task {}.",
        task_ref(task_id)
    );
    if let Some(source) = ext_source {
        fixed.push_str("\n\n");
        fixed.push_str(&source_line(source));
    }
    with_description(free, fixed, 0)
}

/// `Source: Jira [WEB-142](https://…/browse/WEB-142)` — the line naming what
/// an extension's task is about in its pull request body (`Source: Jira
/// WEB-142` without a url). Label and key are escaped as Markdown text and
/// the url as a link destination, so neither can open a link, an image, a
/// mention or markup of its own. The delivery dialog's preview builds the
/// same line (`src/components/tasks/pr-body-preview.ts`); the two are held
/// together by `pr-source-line.fixture.json`.
pub fn source_line(source: &WorkTaskExtSource) -> String {
    let label = escape_markdown(&source.label, MARKDOWN_TEXT_SPECIALS);
    let key = escape_markdown(&source.key, MARKDOWN_TEXT_SPECIALS);
    match source.url.as_deref() {
        Some(url) => format!(
            "Source: {label} [{key}]({})",
            escape_markdown(url, MARKDOWN_URL_SPECIALS)
        ),
        None => format!("Source: {label} {key}"),
    }
}

/// What [`source_line`] escapes in text: inline Markdown (code, emphasis,
/// strikethrough, links, raw HTML, entities, tables, math) and the forges'
/// references and mentions.
const MARKDOWN_TEXT_SPECIALS: &str = "\\`*_[]<>&~|$#@";
/// What [`source_line`] escapes in a link destination.
const MARKDOWN_URL_SPECIALS: &str = "\\()<>";

/// `text` with a backslash before each of `specials`.
fn escape_markdown(text: &str, specials: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if specials.contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Most characters of description a pull request codeg opens carries. Far
/// under every forge's own limit (GitHub's is 65 536), leaving room for the
/// references and the provenance line after it.
pub const PR_BODY_CAP: usize = 20_000;

/// Most characters of a pull request title. GitHub and GitLab both stop at
/// 255–256 and refuse a longer one outright rather than cut it — and GitLab
/// counts the `Draft: ` it puts in front of a draft's title, hence the room
/// left below that.
pub const PR_TITLE_CAP: usize = 240;

/// The title the user gave a pull request, on one line and within
/// [`PR_TITLE_CAP`]. `None` = blank.
pub fn normalize_pr_title(title: &str) -> Option<String> {
    let line = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    Some(match line.char_indices().nth(PR_TITLE_CAP) {
        Some((cut, _)) => line[..cut].trim_end().to_string(),
        None => line,
    })
}

/// The description the user approved: theirs as typed, only normalized
/// (line endings, NULs, surrounding blank space) and capped at
/// [`PR_BODY_CAP`]. `None` = blank.
pub fn normalize_pr_body(body: &str) -> Option<String> {
    let text = body.replace("\r\n", "\n").replace('\r', "\n").replace('\0', "");
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(match text.char_indices().nth(PR_BODY_CAP) {
        Some((cut, _)) => format!("{}\n\n…", text[..cut].trim_end()),
        None => text.to_string(),
    })
}

/// A body codeg builds, with the user's description in front of it.
///
/// `fixed` is codeg's own part — references first, then the provenance line —
/// as paragraphs separated by blank lines; `provenance_at` is the paragraph
/// the provenance starts at. Without a description `fixed` is the whole body,
/// exactly as it always was. With one, the description leads, the references
/// follow it, and a rule sets the provenance apart, so nobody reads codeg's
/// line as part of what the author wrote.
fn with_description(free: Option<&str>, fixed: String, provenance_at: usize) -> String {
    let Some(free) = free.map(str::trim).filter(|f| !f.is_empty()) else {
        return fixed;
    };
    let paragraphs: Vec<&str> = fixed.split("\n\n").collect();
    let at = provenance_at.min(paragraphs.len());
    let (references, provenance) = paragraphs.split_at(at);
    let mut out = free.to_string();
    if !references.is_empty() {
        out.push_str("\n\n");
        out.push_str(&references.join("\n\n"));
    }
    if !provenance.is_empty() {
        out.push_str("\n\n---\n\n");
        out.push_str(&provenance.join("\n\n"));
    }
    out
}

/// Where the "Prepared by codeg" line in a pull request body, and the footer
/// of a comment, point.
const CODEG_HOME: &str = "https://github.com/spacering-net/codeg";

/// The last line of every comment codeg posts, when the forge settings keep it
/// on (`ForgePanelSettings::comment_footer`). Plain Markdown, which every
/// forge codeg speaks renders the same.
pub fn comment_footer() -> String {
    format!("🤖 Generated with [Codeg]({CODEG_HOME})")
}

/// How a task finished, in the three shapes worth telling its thread about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOutcome<'a> {
    /// Landed on the base branch of the local checkout.
    Merged { commit: &'a str, base_branch: &'a str },
    /// Published as a pull request — a new one for an issue, the item's own
    /// for a pull request (whose task always pushes back onto it).
    Delivered { pr_url: &'a str },
    /// The third settlement: accepted in codeg without anything landing.
    /// `nothing_to_land` tells the two ways that happens apart — an empty diff,
    /// versus a worktree that was already gone (whose branch may still hold
    /// real commits). Saying the task made no changes about the second would
    /// contradict the counters printed beside it.
    Accepted { nothing_to_land: bool },
}

/// The comment codeg posts in a thread when a task that came from it finishes:
/// the reply drafted for this thread, then a line saying how the work was
/// delivered, then — when `footer` — the codeg footer.
///
/// `reply` is the only free text here, and the only way any reaches a thread:
/// a draft the agent wrote and the user had in front of them when they
/// accepted the task — sanitized on the way in, editable in review (see
/// `forge::thread_reply`). Everything else is built from the outcome, the diff
/// counters and item numbers, so nothing else an agent wrote (result summary,
/// commit message, verdict note) can ride along.
///
/// The outcome line reports what happened to the TASK's work, never a verdict
/// on the item the thread is about — that is the reply's job, in the words the
/// user approved. "Accepted" is codeg's word for the user signing off on a
/// task, and a thread reads it as its own: on a pull request it says the change
/// was approved, on an issue that the report was accepted. Neither follows
/// from a task that landed nothing, so that settlement says what did NOT
/// happen to this thread's item, in the thread's own terms — and with a reply
/// beside it, which already says what the task found, it says nothing at all.
///
/// `together_with` names the other items of a task made from several related
/// issues — numbers only. Each of them gets its own comment, which says so.
/// None says whether the pull request closes it: the closing list is in the
/// pull request's description, which anyone with access can edit, and the
/// forge shows the link itself.
pub fn writeback_comment_body(
    provider: ForgeProvider,
    item: ForgeItemKind,
    outcome: &TaskOutcome<'_>,
    stats: Option<(i32, i32, i32)>,
    together_with: &[i64],
    reply: Option<&str>,
    footer: bool,
) -> String {
    let reply = reply.map(str::trim).filter(|r| !r.is_empty());
    let mut status = match (outcome, reply) {
        (TaskOutcome::Accepted { .. }, Some(_)) => String::new(),
        _ => outcome_sentence(provider, item, outcome, stats),
    };
    if !together_with.is_empty() {
        let thing = match item {
            ForgeItemKind::Issue => "This issue".to_string(),
            ForgeItemKind::Change => format!("This {}", provider.change_noun()),
        };
        let others: Vec<String> = together_with.iter().map(|n| format!("#{n}")).collect();
        if !status.is_empty() {
            status.push(' ');
        }
        status.push_str(&format!("{thing} was handled together with {}.", and_list(&others)));
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(reply) = reply {
        parts.push(reply.to_string());
    }
    if !status.is_empty() {
        parts.push(status);
    }
    if footer {
        parts.push(format!("---\n{}", comment_footer()));
    }
    parts.join("\n\n")
}

fn outcome_sentence(
    provider: ForgeProvider,
    item: ForgeItemKind,
    outcome: &TaskOutcome<'_>,
    stats: Option<(i32, i32, i32)>,
) -> String {
    let numbers = match stats {
        Some((files, additions, deletions)) => format!(
            " ({files} file{}, +{additions}/-{deletions})",
            if files == 1 { "" } else { "s" }
        ),
        None => String::new(),
    };
    let noun = provider.change_noun();
    match outcome {
        TaskOutcome::Merged { commit, base_branch } => {
            let short: String = commit.chars().take(7).collect();
            // "merged locally … not pushed yet": this landed in the triggering
            // user's own checkout, so to everyone else reading the thread the
            // branch is untouched and the sha resolves to nothing. Saying it
            // plainly is the difference between a status note and a false
            // claim that the work has shipped.
            format!(
                "The work was merged locally into `{base_branch}` as `{short}` and has not \
                 been pushed yet{numbers}."
            )
        }
        // A pull request's task delivers onto that pull request — its own
        // link, pasted into its own thread, would only point back here.
        TaskOutcome::Delivered { .. } if item == ForgeItemKind::Change => {
            format!("The changes were pushed to this {noun}{numbers}.")
        }
        // The bare URL: every forge renders a link to one of its own pull
        // requests as a reference to it.
        TaskOutcome::Delivered { pr_url } => format!("Delivered in {pr_url}{numbers}."),
        TaskOutcome::Accepted { nothing_to_land } => match (item, *nothing_to_land) {
            (ForgeItemKind::Change, true) => {
                format!("No changes were made, so nothing was pushed to this {noun}.")
            }
            (ForgeItemKind::Change, false) => {
                format!("The work was not pushed to this {noun}{numbers}.")
            }
            (ForgeItemKind::Issue, true) => "No code changes were made.".to_string(),
            (ForgeItemKind::Issue, false) => format!("The work was not merged{numbers}."),
        },
    }
}

#[derive(Debug, Deserialize)]
struct RawPull {
    number: i64,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    state: String,
    /// The LIST endpoint has no `merged` boolean — only `merged_at`. Reading
    /// `merged` here would silently make every listed pull request look
    /// unmerged, and recovery would then bounce a delivery that actually
    /// landed.
    #[serde(default)]
    merged_at: Option<String>,
    #[serde(default)]
    head: RawRef,
    #[serde(default)]
    base: RawRef,
}

#[derive(Debug, Default, Deserialize)]
struct RawRef {
    #[serde(default)]
    sha: String,
    #[serde(default, rename = "ref")]
    ref_name: String,
    #[serde(default)]
    repo: Option<RawRepo>,
}

#[derive(Debug, Deserialize)]
struct RawRepo {
    #[serde(default)]
    full_name: String,
}

impl From<RawPull> for ForgePr {
    fn from(raw: RawPull) -> Self {
        ForgePr {
            number: raw.number,
            html_url: raw.html_url,
            state: raw.state,
            merged: raw.merged_at.is_some(),
            head_sha: raw.head.sha,
            head_ref: raw.head.ref_name,
            head_repo: raw.head.repo.map(|r| r.full_name).unwrap_or_default(),
            base_ref: raw.base.ref_name,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::extract::Query;
    use axum::routing::{get, post};
    use axum::Json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// CNB's git server authenticates by a FIXED username, `cnb`. An account
    /// stored with its own login must still send `cnb`, or every push of a
    /// delivery is refused.
    #[tokio::test]
    async fn a_cnb_delivery_sends_the_fixed_git_username() {
        let conn = sea_orm::Database::connect("sqlite::memory:")
            .await
            .expect("db");
        let data_dir = tempfile::tempdir().expect("tempdir");
        let username_sent = |provider: ForgeProvider| {
            let ctx = DeliveryCtx {
                conn: &conn,
                data_dir: data_dir.path(),
                provider,
                server_host: "cnb.cool",
                account_id: "a",
                owner_repo: "acme/app",
            };
            let auth = ResolvedAuth {
                provider,
                server_host: "cnb.cool".into(),
                api_base: "https://api.cnb.cool".into(),
                account_id: "a".into(),
                username: "alice".into(),
                avatar_url: None,
                token: "t0ken".into(),
                scopes: vec![],
            };
            let mut cmd = tokio::process::Command::new("git");
            with_credentials(&mut cmd, &ctx, &auth);
            cmd.as_std()
                .get_envs()
                .find(|(key, _)| *key == "CODEG_GIT_USERNAME")
                .and_then(|(_, value)| value)
                .map(|value| value.to_string_lossy().into_owned())
        };
        assert_eq!(username_sent(ForgeProvider::Cnb).as_deref(), Some("cnb"));
        // Everyone else keeps the account's own login.
        assert_eq!(
            username_sent(ForgeProvider::Gitea).as_deref(),
            Some("alice")
        );
    }

    /// The delivery error string is the only thing a human sees when a push
    /// fails, and `classify_remote_git_error` files everything specific under
    /// `detail`. `Display` prints `message` alone, so flattening has to reach
    /// for the detail explicitly or the reader is left with "git push failed".
    #[test]
    fn a_flattened_git_failure_keeps_what_git_said() {
        let stderr = b"! [rejected]        task/57 -> feat/x (fetch first)\n\
                       error: failed to push some refs";
        let flattened = git_failure_message(crate::commands::folders::classify_remote_git_error(
            "push", stderr,
        ));
        assert!(flattened.starts_with("git push failed"), "{flattened}");
        assert!(flattened.contains("(fetch first)"), "{flattened}");
    }

    #[test]
    fn a_flattened_failure_without_detail_stays_one_clause() {
        let bare = AppCommandError::network("git push: network error");
        assert_eq!(git_failure_message(bare), "git push: network error");
        let blank = AppCommandError::network("git push: network error").with_detail("   ");
        assert_eq!(git_failure_message(blank), "git push: network error");
    }

    /// Git echoes the remote URL in its errors, and `web_origin` hands back a
    /// self-hosted `server_url` verbatim — so credentials a user typed into
    /// their own forge address would otherwise come back out in a string that
    /// is persisted and rendered.
    #[test]
    fn a_flattened_failure_blanks_credentials_git_echoed_back() {
        let echoed = "fatal: unable to access \
             'https://me:s3cret@git.example.com/team/app.git/': The requested URL returned \
             error: 403";
        let flattened = git_failure_message(
            AppCommandError::network("git push failed").with_detail(echoed),
        );
        assert!(!flattened.contains("s3cret"), "{flattened}");
        assert!(flattened.contains("https://***@git.example.com/team/app.git/"), "{flattened}");
        // The rest of git's sentence has to survive the scrub intact.
        assert!(flattened.contains("returned error: 403"), "{flattened}");
    }

    #[test]
    fn a_flattened_failure_leaves_a_credential_free_url_alone() {
        let plain = "! [rejected] a -> b (fetch first)\nerror: failed to push some refs to \
             'https://github.com/owner/repo.git'";
        let flattened =
            git_failure_message(AppCommandError::network("git push failed").with_detail(plain));
        assert!(
            flattened.contains("'https://github.com/owner/repo.git'"),
            "{flattened}"
        );
        assert!(!flattened.contains("***"), "{flattened}");
    }

    /// This string is persisted and rendered, and the detail is another
    /// program's output — a hook that answers a push with a banner must not
    /// land in the database whole. Multi-byte input is the case that would
    /// panic if the cut were taken on bytes.
    #[test]
    fn a_flattened_failure_bounds_a_runaway_detail() {
        let banner = "の".repeat(MAX_GIT_DETAIL_CHARS * 2);
        let flattened =
            git_failure_message(AppCommandError::network("git push failed").with_detail(&banner));
        assert!(flattened.starts_with("git push failed: の"), "{flattened}");
        assert!(flattened.ends_with('…'), "expected an elision marker");
        assert_eq!(
            flattened.chars().count(),
            "git push failed: ".chars().count() + MAX_GIT_DETAIL_CHARS + 1
        );
        // Exactly at the limit is kept whole, with no marker implying loss.
        let exact = "x".repeat(MAX_GIT_DETAIL_CHARS);
        let kept =
            git_failure_message(AppCommandError::network("git push failed").with_detail(&exact));
        assert!(kept.ends_with('x'), "{kept}");
    }

    fn pr(number: i64, head_sha: &str, head_ref: &str, base: &str, repo: &str) -> ForgePr {
        ForgePr {
            number,
            html_url: format!("https://github.test/acme/app/pull/{number}"),
            state: "open".into(),
            merged: false,
            head_sha: head_sha.into(),
            head_ref: head_ref.into(),
            head_repo: repo.into(),
            base_ref: base.into(),
        }
    }

    /// The whole point of the four-way match: one commit, two pull requests
    /// aimed at different bases. Settling on the OID alone would link the task
    /// to whichever came back first.
    #[test]
    fn same_head_against_another_base_is_not_adopted() {
        let wrong_base = pr(1, "abc123", "task/7", "release/1.x", "acme/app");
        assert_eq!(
            adopt_pull_request(
                vec![wrong_base],
                "abc123",
                "task/7",
                "main",
                "acme/app"
            ),
            PrAdoption::NoMatch
        );
    }

    /// GitHub answers with canonical casing, our keys are lowercase — an exact
    /// repo compare here would reject the task's own pull request as a fork's.
    #[test]
    fn canonical_casing_still_matches_the_same_repo() {
        let canonical = pr(2, "ABC123", "task/7", "main", "Acme/App");
        assert!(matches!(
            adopt_pull_request(vec![canonical], "abc123", "task/7", "main", "acme/app"),
            PrAdoption::Open(_)
        ));
    }

    /// None of these may be ADOPTED — but they split two ways for what happens
    /// next. A pull request already open on this exact branch AND base blocks
    /// creation (GitHub allows one per head/base pair), so it has to be told
    /// apart from a candidate that leaves the pair free.
    #[test]
    fn near_misses_are_never_adopted_and_a_blocked_pair_is_named() {
        let expected = ("abc123", "task/7", "main", "acme/app");
        let cases = vec![
            ("another branch", pr(4, "abc123", "task/8", "main", "acme/app"), false),
            ("a fork's branch", pr(5, "abc123", "task/7", "main", "someone/app"), false),
            ("head repo missing", pr(6, "abc123", "task/7", "main", ""), false),
            ("another base", pr(7, "abc123", "task/7", "release/1.x", "acme/app"), false),
            // Same branch, same base, different commit: the head/base pair is
            // taken, so creating would earn a 422 rather than a pull request.
            ("head OID moved", pr(3, "def456", "task/7", "main", "acme/app"), true),
        ];
        for (label, candidate, blocked) in cases {
            let verdict = adopt_pull_request(
                vec![candidate],
                expected.0,
                expected.1,
                expected.2,
                expected.3,
            );
            match (&verdict, blocked) {
                (PrAdoption::NoMatch, false) => {}
                (PrAdoption::StaleHead(_), true) => {}
                _ => panic!("{label}: unexpected verdict {verdict:?}"),
            }
        }
        // A CLOSED pull request does not hold the pair — the branch can be
        // proposed again, so this is a plain "nothing here" rather than a block.
        let mut closed = pr(8, "def456", "task/7", "main", "acme/app");
        closed.state = "closed".into();
        assert_eq!(
            adopt_pull_request(vec![closed], "abc123", "task/7", "main", "acme/app"),
            PrAdoption::NoMatch
        );
    }

    /// A merged match outranks anything else — if the pull request already
    /// landed, the delivery succeeded and must not open a duplicate.
    #[test]
    fn merged_outranks_open_and_closed() {
        let mut merged = pr(7, "abc123", "task/7", "main", "acme/app");
        merged.state = "closed".into();
        merged.merged = true;
        let mut closed = pr(8, "abc123", "task/7", "main", "acme/app");
        closed.state = "closed".into();
        let open = pr(9, "abc123", "task/7", "main", "acme/app");

        match adopt_pull_request(
            vec![closed.clone(), open, merged],
            "abc123",
            "task/7",
            "main",
            "acme/app",
        ) {
            PrAdoption::Merged(found) => assert_eq!(found.number, 7),
            other => panic!("expected the merged one, got {other:?}"),
        }
        // Closed-without-merge alone is reported as such, not as "nothing" —
        // the user gets told a human closed it.
        match adopt_pull_request(vec![closed], "abc123", "task/7", "main", "acme/app") {
            PrAdoption::ClosedUnmerged(found) => assert_eq!(found.number, 8),
            other => panic!("expected ClosedUnmerged, got {other:?}"),
        }
    }

    #[test]
    fn branch_names_that_could_forge_a_refspec_are_rejected() {
        for bad in ["--force", "a:b", "with space", "-x", ""] {
            assert!(ensure_pushable_branch(bad).is_err(), "{bad} must be rejected");
        }
        assert!(ensure_pushable_branch("task/12").is_ok());
    }

    /// The source side of a delivery's refspec is a commit id and nothing
    /// else — a branch name, a revision expression or an option would let git
    /// pick what gets published when it runs.
    #[test]
    fn a_delivery_refspec_names_the_commit_it_publishes() {
        let sha1 = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            push_refspec(sha1, "task/12").unwrap(),
            format!("{sha1}:refs/heads/task/12")
        );
        let sha256 = "a".repeat(64);
        assert!(
            push_refspec(&sha256, "task/12").is_ok(),
            "SHA-256 repositories too"
        );
        for bad in [
            "task/12",
            "refs/heads/task/12",
            "HEAD",
            "--force",
            "0123abc",
            "",
        ] {
            assert!(
                push_refspec(bad, "task/12").is_err(),
                "{bad} must be rejected"
            );
        }
        assert!(push_refspec(&sha1[..39], "task/12").is_err());
        assert!(
            push_refspec(sha1, "a:b").is_err(),
            "the destination is still checked"
        );
    }

    /// What that refspec does to a real repository: the remote branch lands on
    /// the commit the delivery snapshotted — created when it did not exist —
    /// even though the local branch moved on after the snapshot. Run against a
    /// local bare repository, so it is git's own answer and not a model of it.
    #[test]
    fn pushing_the_snapshot_publishes_it_even_after_the_branch_moved() {
        use std::process::Command;
        let git = |dir: &std::path::Path, args: &[&str]| -> String {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let home = tempfile::tempdir().expect("tempdir");
        let remote = home.path().join("remote.git");
        let local = home.path().join("local");
        std::fs::create_dir_all(&remote).expect("mkdir");
        std::fs::create_dir_all(&local).expect("mkdir");
        git(&remote, &["init", "-q", "--bare"]);
        git(&local, &["init", "-q", "-b", "task/7"]);
        std::fs::write(local.join("a.txt"), "reviewed\n").expect("write");
        git(&local, &["add", "-A"]);
        git(&local, &["commit", "-qm", "the reviewed work"]);
        let snapshot = git(&local, &["rev-parse", "HEAD"]);
        // The branch moves after the delivery took its snapshot.
        std::fs::write(local.join("a.txt"), "never reviewed\n").expect("write");
        git(&local, &["commit", "-qam", "landed meanwhile"]);

        let refspec = push_refspec(&snapshot, "task/7").expect("refspec");
        git(&local, &["push", "-q", remote.to_str().unwrap(), &refspec]);
        assert_eq!(
            git(&remote, &["rev-parse", "refs/heads/task/7"]),
            snapshot,
            "the remote branch is the snapshot, not the moved local tip"
        );
    }

    fn auth_for(api_base: String) -> ResolvedAuth {
        ResolvedAuth {
            provider: ForgeProvider::GitHub,
            server_host: "github.test".into(),
            api_base,
            account_id: "acc-test".into(),
            username: "alice".into(),
            avatar_url: None,
            token: "tok-test".into(),
            scopes: vec!["repo".into()],
        }
    }

    fn pull_json(number: i64, merged_at: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "number": number,
            "html_url": format!("https://github.test/acme/app/pull/{number}"),
            "state": if merged_at.is_some() { "closed" } else { "open" },
            "merged_at": merged_at,
            "head": { "sha": "abc123", "ref": "task/7", "repo": { "full_name": "Acme/App" } },
            "base": { "ref": "main" },
        })
    }

    /// `(api_base, pull-create count, pull-create bodies, comment bodies)`.
    #[allow(clippy::type_complexity)]
    async fn mock_api() -> (
        String,
        Arc<AtomicUsize>,
        Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
        Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    ) {
        let creates = Arc::new(AtomicUsize::new(0));
        let bodies: Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Default::default();
        let comments: Arc<std::sync::Mutex<Vec<serde_json::Value>>> = Default::default();
        let create_hits = creates.clone();
        let seen = bodies.clone();
        let comment_bodies = comments.clone();
        let app = axum::Router::new()
            .route(
                "/repos/acme/app/pulls",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    // The mock honors `head` the way the real endpoint does —
                    // verified against the live API before this was written.
                    let rows = match q.get("head").map(String::as_str) {
                        Some("acme:task/7") => vec![pull_json(4, None)],
                        Some("acme:merged") => vec![pull_json(5, Some("2026-08-18T00:00:00Z"))],
                        _ => vec![],
                    };
                    Json(serde_json::Value::Array(rows))
                })
                .post(move |Json(body): Json<serde_json::Value>| {
                    create_hits.fetch_add(1, Ordering::SeqCst);
                    seen.lock().unwrap().push(body);
                    async { Json(pull_json(6, None)) }
                }),
            )
            .route(
                "/conflict/repos/acme/app/pulls",
                post(|| async {
                    (
                        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
                        Json(serde_json::json!({ "message": "No commits between main and task/7" })),
                    )
                }),
            )
            .route(
                "/repos/acme/app/pulls/7",
                get(|| async { Json(pull_json(7, None)) }),
            )
            .route(
                "/repos/acme/app/issues/7/comments",
                post(move |Json(body): Json<serde_json::Value>| {
                    comment_bodies.lock().unwrap().push(body);
                    async {
                        Json(serde_json::json!({
                            "html_url": "https://github.test/acme/app/issues/7#issuecomment-1"
                        }))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), creates, bodies, comments)
    }

    /// `merged` is derived from `merged_at`, because the LIST endpoint does not
    /// send a `merged` boolean at all. Getting this wrong would make recovery
    /// bounce deliveries whose pull request had already landed.
    #[tokio::test]
    async fn listed_pulls_report_merged_from_merged_at() {
        let (api_base, _, _, _) = mock_api().await;
        let auth = auth_for(api_base);

        let open = find_pulls(&auth, "Acme/App", "task/7").await.unwrap();
        assert_eq!(open.len(), 1);
        assert!(!open[0].merged && open[0].state == "open");
        assert_eq!(open[0].head_repo, "Acme/App"); // canonical casing preserved

        let merged = find_pulls(&auth, "acme/app", "merged").await.unwrap();
        assert!(merged[0].merged, "merged_at must set the merged flag");

        assert!(find_pulls(&auth, "acme/app", "nothing").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn create_sends_the_documented_shape() {
        let (api_base, hits, bodies, _) = mock_api().await;
        let auth = auth_for(api_base);
        let created = create_pull(
            &auth,
            "acme/app",
            &NewPullRequest {
                title: "Fix #7",
                head: "task/7",
                base: "main",
                body: "Closes #7",
                draft: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(created.number, 6);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let sent = bodies.lock().unwrap().first().cloned().unwrap();
        assert_eq!(sent["head"], "task/7");
        assert_eq!(sent["base"], "main");
        assert_eq!(sent["draft"], true);
    }

    /// "No commits between…" is the 422 an empty delivery earns. It has to
    /// surface as a readable API error, not a panic or a generic network error.
    #[tokio::test]
    async fn empty_delivery_surfaces_the_422() {
        let (api_base, _, _, _) = mock_api().await;
        let auth = auth_for(format!("{api_base}/conflict"));
        match create_pull(
            &auth,
            "acme/app",
            &NewPullRequest {
                title: "t",
                head: "task/7",
                base: "main",
                body: "",
                draft: false,
            },
        )
        .await
        {
            Err(ForgeError::Api { status, message }) => {
                assert_eq!(status, 422);
                assert!(message.contains("No commits between"), "{message}");
            }
            other => panic!("expected a 422 API error, got {other:?}"),
        }
    }

    #[test]
    fn branch_names_are_url_encoded_into_the_head_filter() {
        // A query value keeps its slashes (legal there, and branch names are
        // full of them); a path segment does not — that difference is what
        // makes GitLab's `group%2Fsub%2Fproj` address the right project.
        assert_eq!(urlencode_query("task/7"), "task/7");
        assert_eq!(urlencode_query("feat/a b"), "feat/a%20b");
        assert_eq!(urlencode_query("fix#1"), "fix%231");
        assert_eq!(super::super::urlencode_path("group/sub"), "group%2Fsub");
    }

    #[test]
    fn body_carries_the_closing_keyword() {
        let body = pull_request_body("https://github.com/acme/app/issues/7", 7, 12, None);
        assert!(body.starts_with("Closes #7\n"));
        // The one reference the body is allowed to make is that closing
        // keyword. The task id sits in a code span so the forge does not
        // autolink it to its own issue 12.
        assert!(body.contains("work task `12`"), "{body}");
        assert!(!body.contains("#12"), "autolinkable task id: {body}");
    }

    /// A task with no issue behind it closes nothing and names no external
    /// author — and its id is written the same unlinkable way.
    #[test]
    fn local_body_names_the_task_and_references_nothing() {
        let body = local_pull_request_body(12, None, None);
        assert!(body.contains("work task `12`"), "{body}");
        assert!(!body.contains('#'), "no reference of any kind: {body}");
        assert!(!body.contains("Closes"), "{body}");
    }

    /// The `Source:` line of an extension's task, and the body around it,
    /// exactly as the delivery dialog's preview builds them — both sides read
    /// the same fixture (`pr-body-preview.test.ts` is the other).
    #[test]
    fn source_line_matches_the_preview_fixture() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../src/components/tasks/pr-source-line.fixture.json"
        ))
        .expect("fixture");
        let source_of = |value: &serde_json::Value| WorkTaskExtSource {
            label: value["label"].as_str().expect("label").to_string(),
            key: value["key"].as_str().expect("key").to_string(),
            url: value["url"].as_str().map(str::to_string),
        };
        let lines = fixture["lines"].as_array().expect("lines");
        assert!(!lines.is_empty());
        for case in lines {
            assert_eq!(
                source_line(&source_of(case)),
                case["line"].as_str().expect("line"),
                "{case}"
            );
        }
        let bodies = fixture["bodies"].as_array().expect("bodies");
        assert!(!bodies.is_empty());
        for case in bodies {
            let source = (!case["source"].is_null()).then(|| source_of(&case["source"]));
            let task_id = i32::try_from(case["taskId"].as_i64().expect("taskId")).expect("i32");
            let free = case["description"].as_str().expect("description");
            assert_eq!(
                local_pull_request_body(task_id, source.as_ref(), Some(free)),
                case["body"].as_str().expect("body"),
                "{case}"
            );
        }
    }

    /// The trigger gate answers one question: when the agent finishes, is
    /// there anywhere for its commits to go? A task that cannot be delivered
    /// cannot be merged locally either, so it would strand in review.
    #[test]
    fn only_pull_requests_with_somewhere_to_deliver_can_be_worked_on() {
        let gh = ForgeProvider::GitHub;
        let open = pr(7, "abc", "feature", "main", "Acme/App");
        assert!(pull_is_workable(gh, &open, "acme/app").is_ok());

        // Closed but not merged: reopening is a real path, and the delivery
        // says so — that one is NOT refused here.
        let mut closed = open.clone();
        closed.state = "closed".into();
        assert!(pull_is_workable(gh, &closed, "acme/app").is_ok());

        // Merged: nobody can reopen it, so the work would have no destination.
        let mut merged = closed.clone();
        merged.merged = true;
        let err = pull_is_workable(gh, &merged, "acme/app").expect_err("merged");
        assert!(err.contains("already merged"), "{err}");

        // A fork's branch lives in someone else's repository — a real place
        // the delivery can push to, so it is workable.
        let fork = pr(7, "abc", "feature", "main", "contributor/app");
        assert!(pull_is_workable(gh, &fork, "acme/app").is_ok());

        // ...unless that repository cannot even be named: GitHub reports a
        // deleted fork as no repository at all, and GitLab keeps a
        // `project-{id}` placeholder when the fork project is not visible to
        // this account. No name, no push URL, ever.
        let deleted_fork = pr(7, "abc", "feature", "main", "");
        let err = pull_is_workable(gh, &deleted_fork, "acme/app").expect_err("deleted fork");
        assert!(err.contains("fork") && err.contains("cannot see"), "{err}");
        let invisible_fork = pr(7, "abc", "feature", "main", "project-4711");
        let err = pull_is_workable(gh, &invisible_fork, "acme/app").expect_err("placeholder");
        assert!(err.contains("fork"), "{err}");

        // Nothing to check out or push back to.
        let mut headless = open.clone();
        headless.head_ref = " ".into();
        assert!(pull_is_workable(gh, &headless, "acme/app").is_err());
        let mut shaless = open;
        shaless.head_sha = String::new();
        assert!(pull_is_workable(gh, &shaless, "acme/app").is_err());

        // A GitLab user is told about a MERGE request — being told they have a
        // pull request reads like the wrong tool answered.
        let err = pull_is_workable(ForgeProvider::GitLab, &merged, "acme/app")
            .expect_err("merged");
        assert!(err.contains("merge request #7") && !err.contains("pull"), "{err}");
    }

    /// A pull request by number is what turns "PR #7" into something
    /// checkoutable — the list rows the workbench shows carry no refs at all.
    #[tokio::test]
    async fn a_pull_request_is_looked_up_by_number() {
        let (api_base, _, _, _) = mock_api().await;
        let auth = auth_for(api_base);
        let pr = get_pull(&auth, "Acme/App", 7).await.expect("pull");
        assert_eq!((pr.number, pr.head_ref.as_str(), pr.base_ref.as_str()), (7, "task/7", "main"));
        assert_eq!(pr.head_repo, "Acme/App");
        assert!(!pr.merged && pr.state == "open");

        assert!(get_pull(&auth, "acme/app", 0).await.is_err());
        assert!(get_pull(&auth, "not-a-repo", 7).await.is_err());
    }

    /// The write-back goes to `/issues/{n}/comments` — the endpoint that
    /// comments on issues AND pull requests. `/pulls/{n}/comments` would be a
    /// review comment on a diff line and would 422 without a position.
    #[tokio::test]
    async fn a_write_back_posts_to_the_issue_comments_endpoint() {
        let (api_base, _, _, comments) = mock_api().await;
        let auth = auth_for(api_base);
        let url = create_issue_comment(&auth, "Acme/App", 7, "done")
            .await
            .expect("comment");
        assert_eq!(url, "https://github.test/acme/app/issues/7#issuecomment-1");
        let sent = comments.lock().unwrap().first().cloned().unwrap();
        assert_eq!(sent["body"], "done");

        // A path that cannot be a repository never reaches the network.
        assert!(create_issue_comment(&auth, "not-a-repo", 7, "x").await.is_err());
        assert!(create_issue_comment(&auth, "acme/app", 0, "x").await.is_err());
    }

    /// Without a reply the comment is the outcome line alone, in numbers and
    /// links — and never names codeg's own task id, which means nothing to
    /// anyone reading the thread.
    #[test]
    fn the_outcome_line_is_numbers_and_links_only() {
        let (gh, issue) = (ForgeProvider::GitHub, ForgeItemKind::Issue);
        let body = |outcome: &TaskOutcome<'_>, stats| {
            writeback_comment_body(gh, issue, outcome, stats, &[], None, false)
        };
        let merged = body(
            &TaskOutcome::Merged {
                commit: "abc1234def5678",
                base_branch: "main",
            },
            Some((3, 42, 7)),
        );
        assert_eq!(
            merged,
            "The work was merged locally into `main` as `abc1234` and has not been pushed \
             yet (3 files, +42/-7)."
        );
        assert!(!merged.contains("task"), "{merged}");

        let delivered = body(
            &TaskOutcome::Delivered {
                pr_url: "https://github.com/acme/app/pull/42",
            },
            Some((1, 1, 0)),
        );
        assert_eq!(
            delivered,
            "Delivered in https://github.com/acme/app/pull/42 (1 file, +1/-0)."
        );
        // No recorded diff → the sentence still stands on its own.
        let bare = body(&TaskOutcome::Delivered { pr_url: "u" }, None);
        assert_eq!(bare, "Delivered in u.");

        // A pull request's own thread hears that its branch got the work,
        // not its own link pasted back at it.
        for provider in [ForgeProvider::GitHub, ForgeProvider::GitLab] {
            let onto = writeback_comment_body(
                provider,
                ForgeItemKind::Change,
                &TaskOutcome::Delivered { pr_url: "https://x/pull/7" },
                Some((2, 5, 1)),
                &[],
                None,
                false,
            );
            assert_eq!(
                onto,
                format!(
                    "The changes were pushed to this {} (2 files, +5/-1).",
                    provider.change_noun()
                )
            );
        }

        // An acceptance whose worktree was gone must NOT claim the task made
        // no changes while printing the counters that say otherwise.
        let gone = body(&TaskOutcome::Accepted { nothing_to_land: false }, Some((3, 42, 7)));
        assert_eq!(gone, "The work was not merged (3 files, +42/-7).");
        let empty = body(&TaskOutcome::Accepted { nothing_to_land: true }, None);
        assert_eq!(empty, "No code changes were made.");
    }

    /// The reply leads, the outcome line follows, the footer closes — and the
    /// footer is exactly the switch's to add.
    #[test]
    fn a_reply_leads_and_the_footer_closes() {
        let (gh, issue) = (ForgeProvider::GitHub, ForgeItemKind::Issue);
        let delivered = TaskOutcome::Delivered {
            pr_url: "https://github.com/acme/app/pull/42",
        };
        let full = writeback_comment_body(
            gh,
            issue,
            &delivered,
            Some((1, 1, 0)),
            &[],
            Some("  The cause was X.\n\nFixed in `a.rs`.  "),
            true,
        );
        assert_eq!(
            full,
            "The cause was X.\n\nFixed in `a.rs`.\n\n\
             Delivered in https://github.com/acme/app/pull/42 (1 file, +1/-0).\n\n\
             ---\n🤖 Generated with [Codeg](https://github.com/spacering-net/codeg)"
        );
        let no_footer =
            writeback_comment_body(gh, issue, &delivered, None, &[], Some("Done."), false);
        assert_eq!(no_footer, "Done.\n\nDelivered in https://github.com/acme/app/pull/42.");
        // A blank reply is no reply.
        let blank = writeback_comment_body(gh, issue, &delivered, None, &[], Some(" \n "), true);
        assert!(blank.starts_with("Delivered in"), "{blank}");
        assert!(blank.ends_with(&comment_footer()), "{blank}");
        // Without a reply, the footer still follows the outcome line.
        let alone = writeback_comment_body(gh, issue, &delivered, None, &[], None, true);
        assert_eq!(
            alone,
            format!("Delivered in https://github.com/acme/app/pull/42.\n\n---\n{}", comment_footer())
        );
    }

    /// Several issues, one pull request: a closing keyword per line for each
    /// issue picked — the one spelling every forge closes on — the rest
    /// referenced on a line of their own, and the same provenance and warning
    /// a one-issue body carries.
    #[test]
    fn a_pull_request_for_several_issues_closes_each_picked_issue_on_its_own_line() {
        let items = [
            (3, "https://github.com/acme/app/issues/3"),
            (5, "https://github.com/acme/app/issues/5"),
            (9, "https://github.com/acme/app/issues/9"),
        ];
        let body = issues_pull_request_body(&items, &[3, 9], 12, None);
        assert!(body.starts_with("Closes #3\nCloses #9\n\nRelated to #5\n\nPrepared by"), "{body}");
        assert!(body.contains("work task `12`"), "{body}");
        assert!(!body.contains("#12"), "autolinkable task id: {body}");
        assert!(
            body.contains(
                "from https://github.com/acme/app/issues/3, https://github.com/acme/app/issues/5 \
                 and https://github.com/acme/app/issues/9."
            ),
            "{body}"
        );
        assert!(body.ends_with("written by external authors."), "{body}");
        assert!(!body.contains("Closes #3, "), "never a list after one keyword");

        let all = issues_pull_request_body(&items, &[3, 5, 9], 12, None);
        assert!(all.starts_with("Closes #3\nCloses #5\nCloses #9\n\nPrepared by"), "{all}");
        assert!(!all.contains("Related to"), "{all}");
        let none = issues_pull_request_body(&items, &[], 12, None);
        assert!(none.starts_with("Related to #3, #5, #9\n\nPrepared by"), "{none}");
        assert!(!none.contains("Closes"), "{none}");
    }

    /// The user's description leads; codeg's references follow it, and a rule
    /// sets the provenance apart. A blank one is no description at all: the
    /// body is then exactly the fixed one every delivery always had.
    #[test]
    fn a_description_leads_and_the_fixed_part_follows_it() {
        let url = "https://github.com/acme/app/issues/7";
        let one = pull_request_body(url, 7, 12, Some("## Summary\n\nFixes the login loop."));
        assert_eq!(
            one,
            format!(
                "## Summary\n\nFixes the login loop.\n\nCloses #7\n\n---\n\n{}",
                pull_request_body(url, 7, 12, None)
                    .strip_prefix("Closes #7\n\n")
                    .unwrap()
            )
        );
        for blank in [None, Some(""), Some("  \n ")] {
            assert_eq!(
                pull_request_body(url, 7, 12, blank),
                pull_request_body(url, 7, 12, None)
            );
            assert_eq!(
                local_pull_request_body(12, None, blank),
                local_pull_request_body(12, None, None)
            );
        }

        let local = local_pull_request_body(12, None, Some("Adds a cache."));
        assert!(local.starts_with("Adds a cache.\n\n---\n\nPrepared by"), "{local}");

        let items = [
            (3, "https://github.com/acme/app/issues/3"),
            (5, "https://github.com/acme/app/issues/5"),
            (9, "https://github.com/acme/app/issues/9"),
        ];
        let several = issues_pull_request_body(&items, &[3, 9], 12, Some("Two fixes."));
        assert!(
            several.starts_with(
                "Two fixes.\n\nCloses #3\nCloses #9\n\nRelated to #5\n\n---\n\nPrepared by"
            ),
            "{several}"
        );
        assert!(several.ends_with("written by external authors."), "{several}");
        let related = issues_pull_request_body(&items, &[], 12, Some("Notes."));
        assert!(
            related.starts_with("Notes.\n\nRelated to #3, #5, #9\n\n---\n\nPrepared by"),
            "{related}"
        );
    }

    #[test]
    fn a_title_is_one_line_and_a_description_is_normalized_and_capped() {
        assert_eq!(
            normalize_pr_title("  Fix\nthe\tlogin   loop \r\n"),
            Some("Fix the login loop".to_string())
        );
        assert_eq!(normalize_pr_title(" \n\t "), None);
        let long = "é".repeat(PR_TITLE_CAP + 10);
        assert_eq!(
            normalize_pr_title(&long).unwrap().chars().count(),
            PR_TITLE_CAP
        );

        assert_eq!(
            normalize_pr_body("\r\n Line one\r\nLine\0 two\r \n"),
            Some("Line one\nLine two".to_string())
        );
        assert_eq!(normalize_pr_body(" \n "), None);
        let huge = "字".repeat(PR_BODY_CAP + 5);
        let capped = normalize_pr_body(&huge).unwrap();
        assert!(capped.ends_with("\n\n…"), "{capped}");
        assert_eq!(capped.chars().count(), PR_BODY_CAP + 3);
    }

    /// Each issue of a task of several hears the same outcome, plus which
    /// other issues the task handled — numbers only, and nothing about which
    /// of them the pull request closes. A one-item task's comment has no such
    /// line.
    #[test]
    fn a_task_of_several_says_which_issues_it_handled_together() {
        let gh = ForgeProvider::GitHub;
        let delivered = TaskOutcome::Delivered {
            pr_url: "https://github.com/acme/app/pull/42",
        };
        let body = |others: &[i64], reply| {
            writeback_comment_body(
                gh,
                ForgeItemKind::Issue,
                &delivered,
                Some((1, 1, 0)),
                others,
                reply,
                false,
            )
        };
        let alone = body(&[], None);
        assert!(!alone.contains("together"), "{alone}");
        let together = body(&[3, 9], None);
        assert_eq!(
            together,
            format!("{alone} This issue was handled together with #3 and #9.")
        );
        let lower = together.to_lowercase();
        assert!(!lower.contains("close") && !lower.contains("fixed"), "{together}");
        // With a reply and nothing landed, the line still says who else the
        // task handled, on its own.
        let accepted = writeback_comment_body(
            gh,
            ForgeItemKind::Issue,
            &TaskOutcome::Accepted { nothing_to_land: true },
            None,
            &[3, 5, 9],
            Some("Does not reproduce."),
            false,
        );
        assert_eq!(
            accepted,
            "Does not reproduce.\n\nThis issue was handled together with #3, #5 and #9."
        );
    }

    /// A task finished with nothing landed must not read as a verdict on the
    /// item its thread is about. "Accepted" is codeg's word for signing off on
    /// the TASK, and a thread reads it as its own: a pull request approved, an
    /// issue accepted. On a pull request whose review stopped at an unsound
    /// approach — or whose review-only task only ever delivered a report —
    /// that tells the author the opposite of what the review found.
    ///
    /// What the outcome line says instead is what did not happen to THIS
    /// thread's item, in the thread's own noun, and it still never claims "no
    /// changes" beside counters that say otherwise. Beside a reply — which
    /// says what the task found, in words the user approved — it says nothing.
    #[test]
    fn a_finish_that_landed_nothing_is_never_a_verdict_on_the_item() {
        for provider in [ForgeProvider::GitHub, ForgeProvider::GitLab, ForgeProvider::Gitea] {
            let noun = provider.change_noun();
            for item in [ForgeItemKind::Issue, ForgeItemKind::Change] {
                for nothing_to_land in [true, false] {
                    let outcome = TaskOutcome::Accepted { nothing_to_land };
                    let body = writeback_comment_body(
                        provider,
                        item,
                        &outcome,
                        Some((3, 42, 7)),
                        &[],
                        None,
                        false,
                    );
                    let at = format!("{provider:?} {item:?} nothing_to_land={nothing_to_land}");
                    let lower = body.to_lowercase();
                    for verdict in ["accept", "approv", "reject", "closed", "lgtm"] {
                        assert!(!lower.contains(verdict), "{at} reads as a verdict: {body}");
                    }

                    match (item, nothing_to_land) {
                        (ForgeItemKind::Change, true) => {
                            assert!(
                                body.contains(&format!("nothing was pushed to this {noun}.")),
                                "{at}: {body}"
                            );
                            // Git said there is nothing to land, so a stale
                            // counter from the settle must not contradict it.
                            assert!(!body.contains("(3 files"), "{at}: {body}");
                        }
                        (ForgeItemKind::Change, false) => {
                            assert_eq!(
                                body,
                                format!("The work was not pushed to this {noun} (3 files, +42/-7).")
                            );
                        }
                        (ForgeItemKind::Issue, true) => {
                            assert_eq!(body, "No code changes were made.", "{at}");
                        }
                        (ForgeItemKind::Issue, false) => {
                            assert!(body.contains("(3 files, +42/-7)."), "{at}: {body}");
                            assert!(!body.contains("no changes"), "{at}: {body}");
                        }
                    }
                    // An issue's thread has no pull request to speak of, and a
                    // merge request's thread is not a pull request's.
                    if item == ForgeItemKind::Issue {
                        assert!(!body.contains(" request"), "{at}: {body}");
                    } else if provider == ForgeProvider::GitLab {
                        assert!(!body.contains("pull request"), "{at}: {body}");
                    }

                    let with_reply = writeback_comment_body(
                        provider,
                        item,
                        &outcome,
                        Some((3, 42, 7)),
                        &[],
                        Some("Review: not ready."),
                        true,
                    );
                    assert_eq!(
                        with_reply,
                        format!("Review: not ready.\n\n---\n{}", comment_footer()),
                        "{at}"
                    );
                }
            }
        }
    }
}
