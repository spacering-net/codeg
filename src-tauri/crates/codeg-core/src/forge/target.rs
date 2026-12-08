//! The forge a task delivers to, as the board and the database services name
//! it: the provider, the delivery target, the canonical repository path, and
//! the error a forge call returns. Split out of `forge` for the crate layering
//! (the database services read these below the forge clients); `forge`
//! re-exports them.

/// The forge a host speaks. Everything provider-specific downstream — REST
/// base, auth header, the shape of a "pull request", which ref a proposed
/// change is published under, where a comment goes — hangs off this one value,
/// which is always DERIVED SERVER-SIDE from the folder's remote and the
/// configured accounts. A client never gets to say which forge it is talking
/// to: that choice picks the credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgeProvider {
    GitHub,
    GitLab,
    /// Gitea — and, by construction, Forgejo: it is a Gitea fork that keeps the
    /// same `/api/v1` surface, so an instance of either answers every request
    /// this variant makes. Nothing downstream distinguishes them, and inventing
    /// a fourth variant would only split one credential store in two.
    Gitea,
    /// CNB (cnb.cool) — Tencent's code hosting platform. Its API is its own:
    /// the REST base is a SEPARATE host (`api.cnb.cool`), authentication is a
    /// `Bearer` token, and the wire shapes are neither GitHub's nor Gitea's.
    /// It does borrow GitHub's `refs/pull/<n>/head` namespace, which is what
    /// lets a proposed change's head be fetched without adding a remote.
    Cnb,
}

impl ForgeProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            ForgeProvider::GitHub => "github",
            ForgeProvider::GitLab => "gitlab",
            ForgeProvider::Gitea => "gitea",
            ForgeProvider::Cnb => "cnb",
        }
    }

    /// Parse a stored/claimed provider name. Unknown values are an error rather
    /// than a silent fallback to GitHub — a task whose provenance says
    /// something we do not understand must not be worked with the wrong API.
    pub fn parse(value: &str) -> Result<Self, ForgeError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "github" => Ok(ForgeProvider::GitHub),
            "gitlab" => Ok(ForgeProvider::GitLab),
            "gitea" => Ok(ForgeProvider::Gitea),
            "cnb" => Ok(ForgeProvider::Cnb),
            other => Err(ForgeError::Invalid(format!("unknown provider: {other}"))),
        }
    }

    /// How this forge spells its own name in prose. [`as_str`] is the wire
    /// value (lowercase, compared and stored); putting it in front of a user
    /// reads as a typo.
    pub fn display_name(self) -> &'static str {
        match self {
            ForgeProvider::GitHub => "GitHub",
            ForgeProvider::GitLab => "GitLab",
            ForgeProvider::Gitea => "Gitea",
            ForgeProvider::Cnb => "CNB",
        }
    }

    /// What this forge calls a proposed change, for messages the user reads.
    /// GitLab users do not have "pull requests" and being told they do reads
    /// like the wrong tool answered. Gitea sides with GitHub here — its own UI
    /// says "pull request" — which is one of the several places it is easier to
    /// treat as a GitHub dialect than as its own vocabulary.
    pub fn change_noun(self) -> &'static str {
        match self {
            ForgeProvider::GitHub | ForgeProvider::Gitea => "pull request",
            ForgeProvider::GitLab => "merge request",
            // CNB's own UI and API documentation call it a 合并请求 / merge
            // request, even though the REST path is `/pulls`.
            ForgeProvider::Cnb => "merge request",
        }
    }

    /// The ref a proposed change's head is published under on the server —
    /// what makes a fork's (or any) contribution fetchable without adding a
    /// remote. Both forges publish one; they just spell it differently.
    ///
    /// Note the HYPHEN in GitLab's: its REST path is `/merge_requests` with an
    /// underscore, but the git ref namespace is `refs/merge-requests/<iid>`.
    /// The two spellings sit three lines apart in this file for a reason —
    /// using the API's spelling as a ref fetches nothing at all.
    ///
    /// Gitea publishes under GitHub's namespace exactly (`refs/pull/<index>/head`,
    /// its `git.RefNameFromPullIndex`), which is what lets a pull-request task
    /// check out a Gitea fork's head without adding a remote.
    pub fn change_head_ref(self, number: i64) -> String {
        match self {
            ForgeProvider::GitHub | ForgeProvider::Gitea | ForgeProvider::Cnb => {
                format!("refs/pull/{number}/head")
            }
            ForgeProvider::GitLab => format!("refs/merge-requests/{number}/head"),
        }
    }

    /// Canonical web URL of one work item, under `origin` (see `web_origin`
    /// — a scheme-and-port-carrying origin rather than a bare host, so a
    /// self-hosted instance on `http://` or a non-default port gets a link
    /// that actually opens).
    pub fn item_url(
        self,
        origin: &str,
        owner_repo: &str,
        kind: ForgeItemKind,
        number: i64,
    ) -> String {
        let origin = origin.trim_end_matches('/');
        match self {
            ForgeProvider::GitHub => {
                // `/issues/{n}` of a pull request redirects to `/pull/{n}`, but
                // the link is stored and shown, so it says what it is.
                let segment = match kind {
                    ForgeItemKind::Issue => "issues",
                    ForgeItemKind::Change => "pull",
                };
                format!("{origin}/{owner_repo}/{segment}/{number}")
            }
            ForgeProvider::GitLab => {
                // The `/-/` separator is what keeps a project path with
                // subgroups unambiguous against the route that follows it.
                let segment = match kind {
                    ForgeItemKind::Issue => "issues",
                    ForgeItemKind::Change => "merge_requests",
                };
                format!("{origin}/{owner_repo}/-/{segment}/{number}")
            }
            ForgeProvider::Gitea => {
                // `pulls`, PLURAL — the one letter that separates Gitea's web
                // route from GitHub's `/pull/{n}`. Gitea 404s on the singular
                // form, so borrowing GitHub's spelling here would put a dead
                // link on every proposed change.
                let segment = match kind {
                    ForgeItemKind::Issue => "issues",
                    ForgeItemKind::Change => "pulls",
                };
                format!("{origin}/{owner_repo}/{segment}/{number}")
            }
            ForgeProvider::Cnb => {
                // The `/-/` separator, as on GitLab — CNB nests both
                // collections under it and uses `pulls` for the change.
                let segment = match kind {
                    ForgeItemKind::Issue => "issues",
                    ForgeItemKind::Change => "pulls",
                };
                format!("{origin}/{owner_repo}/-/{segment}/{number}")
            }
        }
    }
}

/// Issue or proposed change. Load-bearing for GitLab, where the two have
/// SEPARATE list and comment endpoints — GitHub models a pull request as an
/// issue and serves both from `/issues`, which is exactly the assumption that
/// silently breaks against a GitLab instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForgeItemKind {
    Issue,
    /// Pull request (GitHub) / merge request (GitLab).
    Change,
}

impl ForgeItemKind {
    /// The `kind` segment of a source key — `pr` for both forges (a GitLab
    /// merge request is normalized to it) so provenance keys stay comparable.
    pub fn key_segment(self) -> &'static str {
        match self {
            ForgeItemKind::Issue => "issue",
            ForgeItemKind::Change => "pr",
        }
    }

    /// The kind a wire value names, by the same two words [`key_segment`]
    /// writes. Unknown values are refused rather than defaulted: on GitLab the
    /// kind picks the COLLECTION, and guessing it reads issue #7 for merge
    /// request !7 — a real item, belonging to somebody else's work.
    pub fn parse(value: &str) -> Result<Self, ForgeError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "issue" => Ok(ForgeItemKind::Issue),
            "pr" => Ok(ForgeItemKind::Change),
            other => Err(ForgeError::Invalid(format!(
                "unknown work item kind: {other}"
            ))),
        }
    }
}

/// i18n key for [`ForgeError::NoAccount`]. Dotted from the message root
/// because the frontend localizes it with a ROOT-scoped translator; the
/// forge page's own `useTranslations("Forge")` cannot resolve it.
pub const NO_ACCOUNT_I18N_KEY: &str = "Forge.errors.noAccount";

/// i18n key for [`ForgeError::UnsupportedHost`], dotted for the same reason.
/// The workbench also renders this message on its OWN account — it refuses to
/// spend a request on such a host at all — so the two paths say one thing.
pub const UNSUPPORTED_HOST_I18N_KEY: &str = "Forge.errors.unsupportedHost";

/// i18n key for [`ForgeError::WrongForge`]. Root-dotted for the same reason
/// [`NO_ACCOUNT_I18N_KEY`] is.
pub const WRONG_FORGE_I18N_KEY: &str = "Forge.errors.wrongForge";

#[derive(Debug, thiserror::Error)]
pub enum ForgeError {
    /// No usable account/token for the requested host (or the token is dead).
    #[error("forge auth: {0}")]
    Auth(String),
    /// Nothing is configured for this host at all — the one auth failure the
    /// user can fix themselves, so it carries an i18n key and the workbench
    /// turns it into an "add an account" action instead of a dead end. A
    /// pinned-id miss, a missing keyring token or a rejected token stay
    /// [`ForgeError::Auth`]: adding another account fixes none of them.
    #[error("no {} account for host {host}", provider.display_name())]
    NoAccount { provider: ForgeProvider, host: String },
    /// The host is not one codeg can read: nothing is configured for it and its
    /// name claims none of the forges. Distinct from [`ForgeError::NoAccount`]
    /// because the advice differs — "add a GitHub account for bitbucket.org"
    /// is advice that cannot work, while "only GitHub, GitLab, Gitea and CNB
    /// are supported" is the actual answer (with adding an account still the way
    /// in for a self-hosted instance under an unrelated name).
    #[error("unsupported forge host {host}: only GitHub, GitLab, Gitea and CNB are supported")]
    UnsupportedHost { host: String },
    /// The host answered in a way only the OTHER forge answers — codeg had it
    /// classified wrong and now knows better. Recoverable by construction: the
    /// detection cache has already been corrected by the time this is
    /// returned, so repeating the request routes it to the right client.
    #[error("{host} is a {}, not the forge it was addressed as", detected.display_name())]
    WrongForge { host: String, detected: ForgeProvider },
    /// Primary or secondary rate limit; honor `retry_after` when present.
    #[error("forge rate limited")]
    RateLimited { retry_after: Option<u64> },
    #[error("forge resource not found")]
    NotFound,
    /// Caller-supplied input failed validation (bad repo path, foreign cursor…).
    #[error("forge invalid input: {0}")]
    Invalid(String),
    #[error("forge API error {status}: {message}")]
    Api { status: u16, message: String },
    #[error("forge network error: {0}")]
    Network(String),
    /// A guard refused a WRITE before (or instead of) sending it — the change
    /// moved on since it was reviewed, the target is ambiguous, or the forge
    /// said the account may not. Carries the i18n key the panel shows, because
    /// each of these has a specific thing for the person to do next.
    #[error("{message}")]
    Refused {
        i18n_key: &'static str,
        message: String,
        /// The account lacks the right, as opposed to the request being wrong.
        forbidden: bool,
    },
}

impl From<ForgeError> for crate::app_error::AppCommandError {
    fn from(err: ForgeError) -> Self {
        use crate::app_error::AppCommandError as E;
        match &err {
            ForgeError::Auth(msg) => E::configuration_invalid(
                "the account for this repository's host is not usable",
            )
            .with_detail(msg.clone()),
            ForgeError::NoAccount { provider, host } => {
                let params = std::collections::BTreeMap::from([
                    ("host".to_string(), host.clone()),
                    ("provider".to_string(), provider.display_name().to_string()),
                ]);
                E::configuration_missing(err.to_string())
                    .with_i18n(NO_ACCOUNT_I18N_KEY, params)
            }
            ForgeError::UnsupportedHost { host } => {
                let params =
                    std::collections::BTreeMap::from([("host".to_string(), host.clone())]);
                E::configuration_invalid(err.to_string())
                    .with_i18n(UNSUPPORTED_HOST_I18N_KEY, params)
            }
            ForgeError::WrongForge { host, detected } => {
                let params = std::collections::BTreeMap::from([
                    ("host".to_string(), host.clone()),
                    ("provider".to_string(), detected.display_name().to_string()),
                ]);
                E::network(err.to_string()).with_i18n(WRONG_FORGE_I18N_KEY, params)
            }
            ForgeError::RateLimited { retry_after } => E::network("forge rate limit reached")
                .with_detail(match retry_after {
                    Some(secs) => format!("retry after {secs}s"),
                    None => "retry later".to_string(),
                }),
            ForgeError::NotFound => E::not_found("forge resource not found"),
            ForgeError::Invalid(msg) => E::invalid_input(msg.clone()),
            ForgeError::Api { .. } | ForgeError::Network(_) => {
                E::network("forge API request failed").with_detail(err.to_string())
            }
            ForgeError::Refused {
                i18n_key,
                message,
                forbidden,
            } => {
                let base = if *forbidden {
                    E::permission_denied(message.clone())
                } else {
                    E::invalid_input(message.clone())
                };
                base.with_i18n(*i18n_key, std::collections::BTreeMap::new())
            }
        }
    }
}

/// Lowercased `owner/repo` (GitLab: full subgroup path), `.git` suffix and
/// surrounding slashes stripped. `None` when the shape is not a repo path or
/// contains URL metacharacters (a client-supplied value goes into request
/// paths, so this doubles as injection hygiene).
pub fn normalize_repo(input: &str) -> Option<String> {
    let trimmed = input
        .trim()
        .trim_matches('/')
        .trim_end_matches(".git")
        .to_ascii_lowercase();
    if trimmed.is_empty() || !trimmed.contains('/') {
        return None;
    }
    let ok = trimmed.split('/').all(|seg| {
        !seg.is_empty()
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    });
    if ok {
        Some(trimmed)
    } else {
        None
    }
}

/// Where a task WITHOUT forge provenance delivers its work: the repository its
/// project folder's `origin` names, on a forge codeg speaks, and the account
/// that speaks for that host.
///
/// Resolved from the checkout at the task's first delivery and pinned from
/// then on (in `WorkTaskDelivery`) — the same rule a forge-sourced task
/// follows with the account that triggered it: a later default-account flip,
/// or an `origin` pointed somewhere else, must not quietly change who pushes,
/// or into which repository the task's pull request is updated.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeliveryTarget {
    pub provider: ForgeProvider,
    pub server_host: String,
    pub account_id: String,
    pub owner_repo: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `NoAccount` is the one forge failure the UI turns into an action, and
    /// it can only do that if the i18n key and BOTH params survive the trip to
    /// the client. Serialize as well as convert: the frontend reads the JSON,
    /// not the struct, and `skip_serializing_if` on those two fields means a
    /// conversion that forgot to set them looks identical from Rust.
    #[test]
    fn no_account_carries_i18n_key_and_params_over_the_wire() {
        let err: crate::app_error::AppCommandError = ForgeError::NoAccount {
            provider: ForgeProvider::GitHub,
            host: "github.com".into(),
        }
        .into();
        let json = serde_json::to_value(&err).unwrap();
        assert_eq!(json["code"], "configuration_missing");
        assert_eq!(json["i18n_key"], NO_ACCOUNT_I18N_KEY);
        assert_eq!(json["i18n_params"]["host"], "github.com");
        // Display name, not the lowercase wire value: this one is read by a human.
        assert_eq!(json["i18n_params"]["provider"], "GitHub");
        // The English message stands in when a locale lacks the key.
        assert_eq!(json["message"], "no GitHub account for host github.com");

        // Every OTHER auth failure stays keyless — "add an account" fixes none
        // of them, so the UI must not offer it.
        let dead_token: crate::app_error::AppCommandError =
            ForgeError::Auth("no stored token for account acc-1".into()).into();
        assert!(serde_json::to_value(&dead_token).unwrap().get("i18n_key").is_none());
    }

    /// An unknown provider is refused rather than defaulted: picking GitHub
    /// for a value we do not understand would run a task's writes against the
    /// wrong API with the wrong credentials.
    #[test]
    fn provider_parsing_refuses_what_it_does_not_know() {
        assert_eq!(ForgeProvider::parse("GitHub").unwrap(), ForgeProvider::GitHub);
        assert_eq!(ForgeProvider::parse(" gitlab ").unwrap(), ForgeProvider::GitLab);
        assert_eq!(ForgeProvider::parse("Gitea").unwrap(), ForgeProvider::Gitea);
        assert!(ForgeProvider::parse("bitbucket").is_err());
        assert!(ForgeProvider::parse("").is_err());
        // Forgejo is served by the Gitea client, but it is not a NAME this
        // accepts: what gets stored on an account and in a source key is the
        // one wire value, or provenance splits in two for one instance.
        assert!(ForgeProvider::parse("forgejo").is_err());
        // The wire form round-trips through the stored source_meta JSON.
        assert_eq!(
            serde_json::to_string(&ForgeProvider::GitLab).unwrap(),
            "\"gitlab\""
        );
        assert_eq!(
            serde_json::to_string(&ForgeProvider::Gitea).unwrap(),
            "\"gitea\""
        );
    }

    /// Item URLs and head refs are the two places the two forges disagree in a
    /// way a task cannot survive: a GitLab link with GitHub's path 404s, and a
    /// GitHub head ref simply does not exist on a GitLab server.
    #[test]
    fn provider_shapes_urls_and_head_refs_its_own_way() {
        let gh = ForgeProvider::GitHub;
        let gl = ForgeProvider::GitLab;
        assert_eq!(
            gh.item_url("https://github.com", "acme/app", ForgeItemKind::Change, 7),
            "https://github.com/acme/app/pull/7"
        );
        assert_eq!(
            gh.item_url("https://github.com", "acme/app", ForgeItemKind::Issue, 7),
            "https://github.com/acme/app/issues/7"
        );
        assert_eq!(
            gl.item_url("https://gitlab.com", "group/sub/proj", ForgeItemKind::Change, 7),
            "https://gitlab.com/group/sub/proj/-/merge_requests/7"
        );
        assert_eq!(
            gl.item_url("https://gitlab.com", "group/sub/proj", ForgeItemKind::Issue, 7),
            "https://gitlab.com/group/sub/proj/-/issues/7"
        );
        assert_eq!(gh.change_head_ref(7), "refs/pull/7/head");
        // Hyphen in the ref, underscore in the REST path — GitLab really does
        // spell it both ways, and only one of them fetches anything.
        assert_eq!(gl.change_head_ref(7), "refs/merge-requests/7/head");
        // A self-hosted instance keeps its scheme and port in the link.
        assert_eq!(
            gl.item_url("http://gitlab.corp.com:8929/", "a/b", ForgeItemKind::Issue, 7),
            "http://gitlab.corp.com:8929/a/b/-/issues/7"
        );
        assert_eq!(gh.change_noun(), "pull request");
        assert_eq!(gl.change_noun(), "merge request");
        // Both forges' changes key as "pr" so provenance keys stay comparable.
        assert_eq!(ForgeItemKind::Change.key_segment(), "pr");
        assert_eq!(ForgeItemKind::Issue.key_segment(), "issue");

        // Gitea is GitHub's dialect everywhere except the one letter in its
        // web route: `/pulls/7`, PLURAL, where GitHub says `/pull/7`. Its git
        // ref namespace IS GitHub's, which is what lets a task check out a
        // Gitea change without adding a remote.
        let gt = ForgeProvider::Gitea;
        assert_eq!(
            gt.item_url("https://gitea.corp.com", "acme/app", ForgeItemKind::Change, 7),
            "https://gitea.corp.com/acme/app/pulls/7"
        );
        assert_eq!(
            gt.item_url("https://gitea.corp.com", "acme/app", ForgeItemKind::Issue, 7),
            "https://gitea.corp.com/acme/app/issues/7"
        );
        assert_eq!(gt.change_head_ref(7), "refs/pull/7/head");
        assert_eq!(gt.change_noun(), "pull request");
    }
}
