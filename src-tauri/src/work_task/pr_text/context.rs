//! Everything a pull request's title and description are written from,
//! gathered from what codeg already holds about the task: its own row and
//! config, the forge items it came from, its event log, and its worktree.
//!
//! Every piece is bounded on its own, and the whole is fitted to
//! [`CONTEXT_BUDGET`] afterwards (see [`PrContext::fit`]). Gathering never
//! fails over a piece that is merely unavailable — a forge that does not
//! answer, an envelope an old row lacks — it records a [`Note`] instead,
//! which the prompt mentions and the dialog shows. Only the diff, which the
//! description is mostly about, is a hard requirement.

use std::time::Duration;

use serde::Serialize;

use crate::commit_message::scope::{self, CommitScope};
use crate::db::entities::work_task::Model as TaskRow;
use crate::db::service::work_task_service;
use crate::forge::WorkTaskDelivery;
use crate::forge::{ForgeItemKind, ForgeProvider, ForgeSourceMeta};
use crate::models::WorkTaskConfig;

/// Characters of prompt material, all pieces together, before the trimming
/// order of [`PrContext::fit`] kicks in.
pub(crate) const CONTEXT_BUDGET: usize = 90_000;
const WORK_ORDER_CAP: usize = 6_000;
const TASK_TITLE_CAP: usize = 400;
const ISSUE_CONTENT_CAP: usize = 12_000;
const COMMENT_CAP: usize = 1_000;
const COMMENTS_PER_ITEM_CAP: usize = 4_000;
const COMMENTS_PER_ITEM: usize = 10;
/// Forges list a thread oldest first, so its newest comments are on its last
/// page: pages are read in turn (50 a page, at or under every forge's
/// ceiling), up to [`MAX_COMMENT_PAGES`], keeping the newest seen.
const COMMENTS_PAGE: u32 = 50;
const MAX_COMMENT_PAGES: u32 = 10;
const COMMENTS_TIMEOUT: Duration = Duration::from_secs(5);
const ROUND_CAP: usize = 1_500;
const ROUNDS_CAP: usize = 8_000;
const MAX_ROUNDS: usize = 6;
const COMMITS_CAP: usize = 6_000;
const MAX_COMMITS: usize = 50;
const TEMPLATE_CAP: usize = 4_000;
const TEMPLATE_MAX_BYTES: u64 = 256 * 1024;
const SUMMARY_CAP: usize = 4_000;

/// Where a repository keeps its pull request template, in the order the
/// forges look for one. A directory entry (trailing `/`) takes its first
/// `.md` file. Paths from the repository root, as `git ls-tree` lists them.
const TEMPLATE_PATHS: &[&str] = &[
    ".github/pull_request_template.md",
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/PULL_REQUEST_TEMPLATE/",
    "docs/pull_request_template.md",
    "docs/PULL_REQUEST_TEMPLATE.md",
    "pull_request_template.md",
    "PULL_REQUEST_TEMPLATE.md",
    ".gitlab/merge_request_templates/Default.md",
    ".gitlab/merge_request_templates/default.md",
    ".gitea/pull_request_template.md",
    ".gitea/PULL_REQUEST_TEMPLATE.md",
];

/// Something the context could not include in full. The dialog words these
/// itself (`PrTextGeneration.notes.*`); the prompt says them in English.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Note {
    /// The forge did not answer for the issues' comments in time, or at all.
    CommentsUnavailable,
    /// The diff was cut down to fit.
    DiffTrimmed,
    /// Comments or round history were cut down to fit.
    ContextTrimmed,
}

impl Note {
    pub(crate) fn sentence(self) -> &'static str {
        match self {
            Note::CommentsUnavailable => {
                "Some or all of the issues' comments could not be read; do not assume the \
                 thread ends where the comments shown do."
            }
            Note::DiffTrimmed => {
                "The diff was shortened to fit; describe the files it leaves out from their \
                 names and counts."
            }
            Note::ContextTrimmed => "Some comments or review rounds were shortened to fit.",
        }
    }
}

/// Where the pull request goes.
#[derive(Debug, Clone)]
pub(crate) struct Target {
    /// "pull request" or "merge request", in the forge's own words.
    pub noun: &'static str,
    /// The forge's name, when the target is known.
    pub forge: Option<&'static str>,
    pub owner_repo: Option<String>,
    pub base_branch: String,
    pub head_branch: Option<String>,
    pub draft: bool,
}

/// One forge issue the task handles.
#[derive(Debug, Clone)]
pub(crate) struct Issue {
    pub number: i64,
    pub title: String,
    pub url: String,
    /// The pull request closes it, rather than only referencing it.
    pub closes: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Comment {
    pub author: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Thread {
    pub number: i64,
    pub comments: Vec<Comment>,
    /// Older comments than these were left out.
    pub earlier: bool,
    /// The thread goes on past the pages read: there are newer comments
    /// than these.
    pub later_unread: bool,
}

/// One step of the task's back and forth, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Round {
    /// The agent's own account of a run (`task_complete`'s summary).
    Summary(String),
    /// What the user said sending the task back for another run.
    Feedback(String),
}

#[derive(Debug, Clone)]
pub(crate) struct PrContext {
    pub task_title: String,
    /// The work order as the user (or the forge trigger) wrote it.
    pub work_order: String,
    /// The task's original order asked for a report, not changes.
    pub report: bool,
    pub target: Target,
    pub issues: Vec<Issue>,
    /// The issues' text as the task was created with it: the untrusted-data
    /// envelopes from its prompt, already fenced.
    pub issue_content: Option<String>,
    pub threads: Vec<Thread>,
    pub rounds: Vec<Round>,
    /// The latest run's result summary, when the round history does not
    /// already end with it.
    pub latest_summary: Option<String>,
    /// `subject` (and body, indented) of each commit on the branch, oldest
    /// first.
    pub commits: Vec<String>,
    pub scope: CommitScope,
    /// `(path, content)` of the repository's pull request template.
    pub template: Option<(String, String)>,
    pub notes: Vec<Note>,
}

/// What gathering needs besides the row.
pub(crate) struct Gather<'a> {
    pub conn: &'a sea_orm::DatabaseConnection,
    pub task: &'a TaskRow,
    pub worktree: &'a str,
    /// The project checkout, where a task without forge provenance reads its
    /// `origin` from.
    pub root: &'a str,
    /// What the diff is measured from: the task's base commit, else its base
    /// branch.
    pub base: &'a str,
    pub base_branch: &'a str,
    /// The issues the dialog has ticked, before the task's first delivery
    /// fixed the list; ignored once it is.
    pub closes: Option<&'a [i64]>,
    pub include_uncommitted: bool,
    pub draft: bool,
    pub include_comments: bool,
}

pub(crate) async fn gather(
    input: Gather<'_>,
) -> Result<PrContext, crate::app_error::AppCommandError> {
    let task = input.task;
    let cfg: WorkTaskConfig = serde_json::from_str(&task.config).unwrap_or_default();
    let meta: Option<ForgeSourceMeta> = match task.source_kind.as_deref() {
        Some(crate::forge::SOURCE_KIND_ISSUE) => task
            .source_meta
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok()),
        _ => None,
    };
    let delivery: Option<WorkTaskDelivery> = task
        .delivery
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());

    let mut notes = Vec::new();
    let scope = scope::read_range(input.worktree, input.base, input.include_uncommitted).await?;

    let target = target(
        input.conn,
        meta.as_ref(),
        delivery.as_ref(),
        input.root,
        input.base_branch,
        task.work_branch.clone(),
        input.draft,
    )
    .await;
    let issues = meta
        .as_ref()
        .map(|m| issues_of(m, input.closes))
        .unwrap_or_default();
    let threads = match (&meta, input.include_comments) {
        (Some(meta), true) => {
            let deadline = tokio::time::Instant::now() + COMMENTS_TIMEOUT;
            match fetch_threads(input.conn, meta, deadline).await {
                Some((threads, complete)) => {
                    if !complete {
                        notes.push(Note::CommentsUnavailable);
                    }
                    threads
                }
                None => {
                    notes.push(Note::CommentsUnavailable);
                    Vec::new()
                }
            }
        }
        _ => Vec::new(),
    };
    let events = work_task_service::recent_events_of_kinds(
        input.conn,
        task.id,
        &["agent_verdict", "user_action"],
        200,
    )
    .await
    .unwrap_or_default();
    let rounds = rounds_of(
        events
            .into_iter()
            .rev()
            .map(|e| (e.kind, e.payload.unwrap_or_default())),
    );
    let latest_summary = task
        .result_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|s| rounds.last() != Some(&Round::Summary(s.to_string())))
        .map(|s| cap(s, SUMMARY_CAP));

    let mut ctx = PrContext {
        task_title: cap(task.title.trim(), TASK_TITLE_CAP),
        work_order: cap(cfg.display_text.trim(), WORK_ORDER_CAP),
        report: cfg.deliverable.as_deref() == Some("report"),
        target,
        issues,
        issue_content: issue_content(&cfg),
        threads,
        rounds,
        latest_summary,
        commits: commits(input.worktree, input.base).await,
        template: template(input.worktree).await,
        scope,
        notes,
    };
    ctx.fit(CONTEXT_BUDGET);
    Ok(ctx)
}

async fn target(
    conn: &sea_orm::DatabaseConnection,
    meta: Option<&ForgeSourceMeta>,
    delivery: Option<&WorkTaskDelivery>,
    root: &str,
    base_branch: &str,
    head_branch: Option<String>,
    draft: bool,
) -> Target {
    let known: Option<(ForgeProvider, String)> = match (meta, delivery) {
        (Some(meta), _) => Some((meta.provider, meta.owner_repo.clone())),
        (None, Some(d)) => Some((d.target.provider, d.target.owner_repo.clone())),
        (None, None) => crate::commands::forge::forge_remote_at(conn, root)
            .await
            .ok()
            .flatten()
            .filter(|r| r.supported)
            .map(|r| (r.provider, r.owner_repo)),
    };
    Target {
        noun: known
            .as_ref()
            .map_or("pull request", |(p, _)| p.change_noun()),
        forge: known.as_ref().map(|(p, _)| p.display_name()),
        owner_repo: known.map(|(_, repo)| repo),
        base_branch: base_branch.to_string(),
        head_branch,
        draft,
    }
}

/// The issues, with which of them the pull request closes: the list fixed at
/// the task's first delivery, else the dialog's ticks, else all of them —
/// the same answer the delivery itself will reach (`engine::closing_list`).
pub(crate) fn issues_of(meta: &ForgeSourceMeta, ticked: Option<&[i64]>) -> Vec<Issue> {
    let items: Vec<(i64, String, String)> = if meta.items.is_empty() {
        vec![(meta.number, meta.title.clone(), meta.url.clone())]
    } else {
        meta.items
            .iter()
            .map(|i| (i.number, i.title.clone(), i.url.clone()))
            .collect()
    };
    let closes: Option<Vec<i64>> = if items.len() > 1 {
        meta.pr_closes
            .clone()
            .or_else(|| ticked.map(<[i64]>::to_vec))
    } else {
        None
    };
    items
        .into_iter()
        .map(|(number, title, url)| Issue {
            number,
            closes: closes.as_ref().is_none_or(|c| c.contains(&number)),
            title,
            url,
        })
        .collect()
}

/// The untrusted-data envelopes the task's prompt was created with — the
/// issues' title, labels and body, fenced as data.
pub(crate) fn issue_content(cfg: &WorkTaskConfig) -> Option<String> {
    let parts: Vec<&str> = cfg
        .prompt_blocks
        .iter()
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .filter(|t| crate::forge::envelope::is_envelope(t))
        .map(str::trim)
        .collect();
    if parts.is_empty() {
        return None;
    }
    Some(cap(&parts.join("\n\n"), ISSUE_CONTENT_CAP))
}

/// The latest comments in each issue's thread, as the account the task was
/// triggered with reads them, by `deadline`: what was read by then is kept
/// (a thread cut short says its newest comments were not read), so a slow
/// forge costs the rest, not everything. `None` = the forge could not be
/// asked at all; otherwise the threads read, and whether every issue's
/// thread was read through to its newest comment.
async fn fetch_threads(
    conn: &sea_orm::DatabaseConnection,
    meta: &ForgeSourceMeta,
    deadline: tokio::time::Instant,
) -> Option<(Vec<Thread>, bool)> {
    let auth = tokio::time::timeout_at(
        deadline,
        crate::forge::resolve_forge_auth(
            conn,
            meta.provider,
            &meta.server_host,
            Some(meta.account_id.as_str()),
        ),
    )
    .await
    .ok()?
    .ok()?;
    // Gitea answers with the whole thread whatever page is asked for (codeg
    // pages it locally), so one request is all of it there.
    let page_size = match meta.provider {
        ForgeProvider::Gitea => u32::MAX / 2,
        _ => COMMENTS_PAGE,
    };
    let mut threads = Vec::new();
    for number in meta.item_numbers() {
        let mut newest: std::collections::VecDeque<Comment> = Default::default();
        let mut dropped = false;
        let mut page = 1;
        let mut read_any = false;
        let later_unread = loop {
            let answer = tokio::time::timeout_at(
                deadline,
                crate::commands::forge::comments_on(
                    &auth,
                    &meta.owner_repo,
                    ForgeItemKind::Issue,
                    number,
                    page,
                    page_size,
                ),
            )
            .await;
            let list = match answer {
                Ok(Ok(list)) => list,
                // Out of time, or the forge refused: keep what this thread
                // has, and stop asking.
                _ if read_any => break true,
                _ => return Some((threads, false)),
            };
            read_any = true;
            for c in list.comments {
                newest.push_back(Comment {
                    author: c.author,
                    body: c.body,
                });
                if newest.len() > COMMENTS_PER_ITEM {
                    newest.pop_front();
                    dropped = true;
                }
            }
            if !list.has_next {
                break false;
            }
            if page >= MAX_COMMENT_PAGES {
                break true;
            }
            page += 1;
        };
        let mut thread = thread_of(number, newest.into_iter().collect(), dropped);
        thread.later_unread = later_unread;
        threads.push(thread);
    }
    let complete = threads.iter().all(|t| !t.later_unread);
    Some((threads, complete))
}

/// The newest [`COMMENTS_PER_ITEM`] comments of a thread, each and all
/// bounded, oldest first. `earlier`: older ones were already left out.
pub(crate) fn thread_of(number: i64, comments: Vec<Comment>, earlier: bool) -> Thread {
    let skipped = comments.len().saturating_sub(COMMENTS_PER_ITEM);
    let mut kept: Vec<Comment> = comments
        .into_iter()
        .skip(skipped)
        .filter(|c| !c.body.trim().is_empty())
        .map(|c| Comment {
            author: c.author,
            body: cap(c.body.trim(), COMMENT_CAP),
        })
        .collect();
    // Newest kept first when the thread is over its share.
    let mut total = 0;
    let mut cut = 0;
    for (i, c) in kept.iter().enumerate().rev() {
        total += c.body.chars().count();
        if total > COMMENTS_PER_ITEM_CAP {
            cut = i + 1;
            break;
        }
    }
    kept.drain(..cut);
    Thread {
        number,
        earlier: earlier || skipped > 0 || cut > 0,
        later_unread: false,
        comments: kept,
    }
}

/// The task's rounds from its `agent_verdict` and `user_action` events,
/// oldest first: each run's summary, and the feedback of each send-back.
/// Only the last [`MAX_ROUNDS`] entries, each bounded, all within
/// [`ROUNDS_CAP`].
pub(crate) fn rounds_of(events: impl Iterator<Item = (String, serde_json::Value)>) -> Vec<Round> {
    let mut rounds: Vec<Round> = Vec::new();
    for (kind, payload) in events {
        let text = |key: &str| {
            payload
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| cap(s, ROUND_CAP))
        };
        let round = match kind.as_str() {
            "agent_verdict" => text("summary").map(Round::Summary),
            "user_action" if payload.get("action").and_then(|v| v.as_str()) == Some("return") => {
                text("feedback").map(Round::Feedback)
            }
            _ => None,
        };
        if let Some(round) = round {
            rounds.push(round);
        }
    }
    let skip = rounds.len().saturating_sub(MAX_ROUNDS);
    let mut rounds: Vec<Round> = rounds.into_iter().skip(skip).collect();
    while rounds.len() > 1 && rounds_len(&rounds) > ROUNDS_CAP {
        rounds.remove(0);
    }
    rounds
}

fn rounds_len(rounds: &[Round]) -> usize {
    rounds
        .iter()
        .map(|r| match r {
            Round::Summary(t) | Round::Feedback(t) => t.chars().count(),
        })
        .sum()
}

/// The branch's own commits over `base`, oldest first: the subject, then the
/// body indented under it.
async fn commits(worktree: &str, base: &str) -> Vec<String> {
    let range = format!("{base}..HEAD");
    let count = format!("-n{MAX_COMMITS}");
    let Ok(out) = crate::process::tokio_command("git")
        .args([
            "log",
            &count,
            "--no-merges",
            "--reverse",
            "--format=%s%n%b%x00",
            &range,
            "--",
        ])
        .current_dir(worktree)
        .output()
        .await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut total = 0;
    let mut commits = Vec::new();
    for entry in text.split('\0') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let mut lines = entry.lines();
        let subject = lines.next().unwrap_or_default().trim().to_string();
        let body: Vec<String> = lines
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .map(|l| format!("    {l}"))
            .collect();
        let item = if body.is_empty() {
            subject
        } else {
            format!("{subject}\n{}", body.join("\n"))
        };
        let item = cap(&item, 800);
        total += item.chars().count();
        if total > COMMITS_CAP {
            break;
        }
        commits.push(item);
    }
    commits
}

/// The repository's pull request template, as committed at the worktree's
/// HEAD. Read from git's objects rather than the checkout, so only a regular
/// file the branch tracks can be one — a symlink (or a file swapped for one)
/// could point anywhere on this machine, and whatever is read goes into a
/// prompt.
pub(crate) async fn template(worktree: &str) -> Option<(String, String)> {
    let mut args: Vec<&str> = vec!["ls-tree", "-z", "HEAD", "--"];
    args.extend(TEMPLATE_PATHS.iter().copied());
    let out = crate::process::tokio_command("git")
        .args(&args)
        .current_dir(worktree)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // `<mode> <type> <object>\t<path>`, NUL-separated; regular files only.
    let listed = String::from_utf8_lossy(&out.stdout).into_owned();
    let blobs: Vec<(&str, &str)> = listed
        .split('\0')
        .filter_map(|entry| {
            let (meta, path) = entry.split_once('\t')?;
            let mut parts = meta.split(' ');
            let (mode, kind, object) = (parts.next()?, parts.next()?, parts.next()?);
            (kind == "blob" && matches!(mode, "100644" | "100755")).then_some((path, object))
        })
        .collect();
    // In the forges' order of preference; a directory's first `.md`.
    let pick = TEMPLATE_PATHS.iter().find_map(|rel| {
        if let Some(dir) = rel.strip_suffix('/') {
            blobs
                .iter()
                .filter(|(path, _)| {
                    path.strip_prefix(dir)
                        .and_then(|rest| rest.strip_prefix('/'))
                        .is_some_and(|name| {
                            !name.contains('/') && name.to_ascii_lowercase().ends_with(".md")
                        })
                })
                .min_by_key(|(path, _)| *path)
                .copied()
        } else {
            blobs.iter().find(|(path, _)| path == rel).copied()
        }
    });
    let (path, object) = pick?;
    let size = crate::process::tokio_command("git")
        .args(["cat-file", "-s", object])
        .current_dir(worktree)
        .output()
        .await
        .ok()?;
    let size: u64 = String::from_utf8_lossy(&size.stdout).trim().parse().ok()?;
    // A template is a page of Markdown; anything far bigger is not one.
    if size > TEMPLATE_MAX_BYTES {
        return None;
    }
    let blob = crate::process::tokio_command("git")
        .args(["cat-file", "blob", object])
        .current_dir(worktree)
        .output()
        .await
        .ok()?;
    if !blob.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&blob.stdout);
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some((path.to_string(), cap(text, TEMPLATE_CAP)))
}

impl PrContext {
    /// Characters of material the prompt will carry.
    pub(crate) fn size(&self) -> usize {
        let threads: usize = self
            .threads
            .iter()
            .flat_map(|t| &t.comments)
            .map(|c| c.body.chars().count())
            .sum();
        self.work_order.chars().count()
            + self
                .issue_content
                .as_deref()
                .map_or(0, |s| s.chars().count())
            + threads
            + rounds_len(&self.rounds)
            + self
                .latest_summary
                .as_deref()
                .map_or(0, |s| s.chars().count())
            + self
                .commits
                .iter()
                .map(|c| c.chars().count())
                .sum::<usize>()
            + self.scope.patch.chars().count()
            + self.template.as_ref().map_or(0, |(_, t)| t.chars().count())
    }

    /// Bring the material within `budget`: the diff gives first (down to a
    /// quarter of what it had), then the comments, then the round history —
    /// oldest first in each. The task, the issues and their closing list
    /// are never cut.
    pub(crate) fn fit(&mut self, budget: usize) {
        let over = self.size().saturating_sub(budget);
        if over == 0 {
            return;
        }
        let patch_len = self.scope.patch.chars().count();
        if patch_len > 0 {
            let keep = patch_len.saturating_sub(over).max(patch_len / 4);
            if keep < patch_len {
                self.scope.patch = scope::fit_to_budget(&self.scope.patch, keep);
                self.notes.push(Note::DiffTrimmed);
            }
        }
        let mut trimmed = false;
        while self.size() > budget {
            if let Some(thread) = self.threads.iter_mut().find(|t| !t.comments.is_empty()) {
                thread.comments.remove(0);
                thread.earlier = true;
            } else if self.rounds.len() > 1 {
                self.rounds.remove(0);
            } else {
                break;
            }
            trimmed = true;
        }
        if trimmed {
            self.notes.push(Note::ContextTrimmed);
        }
    }
}

/// `text` within `max` characters, cut on a character boundary.
pub(crate) fn cap(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", text[..cut].trim_end()),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::ForgeSourceItem;

    fn meta(items: &[(i64, &str)], pr_closes: Option<Vec<i64>>) -> ForgeSourceMeta {
        let mut meta: ForgeSourceMeta = serde_json::from_value(serde_json::json!({
            "provider": "github",
            "server_host": "github.com",
            "api_base": "https://api.github.com",
            "account_id": "acc-1",
            "owner_repo": "acme/app",
            "number": items[0].0,
            "url": format!("https://github.com/acme/app/issues/{}", items[0].0),
            "title": items[0].1,
        }))
        .unwrap();
        if items.len() > 1 {
            meta.items = items
                .iter()
                .map(|(n, t)| ForgeSourceItem {
                    number: *n,
                    url: format!("https://github.com/acme/app/issues/{n}"),
                    title: t.to_string(),
                })
                .collect();
        }
        meta.pr_closes = pr_closes;
        meta
    }

    #[test]
    fn the_closing_list_is_the_fixed_one_else_the_ticks_else_all() {
        let one = issues_of(&meta(&[(7, "Login loop")], None), Some(&[]));
        assert_eq!(one.len(), 1);
        assert!(one[0].closes, "a single issue is always closed");
        assert_eq!(one[0].title, "Login loop");

        let several = meta(&[(3, "a"), (5, "b"), (9, "c")], None);
        let all = issues_of(&several, None);
        assert!(all.iter().all(|i| i.closes));
        let ticked = issues_of(&several, Some(&[5]));
        assert_eq!(
            ticked
                .iter()
                .map(|i| (i.number, i.closes))
                .collect::<Vec<_>>(),
            [(3, false), (5, true), (9, false)]
        );
        let fixed = issues_of(&meta(&[(3, "a"), (5, "b")], Some(vec![3])), Some(&[5]));
        assert_eq!(
            fixed
                .iter()
                .map(|i| (i.number, i.closes))
                .collect::<Vec<_>>(),
            [(3, true), (5, false)],
            "a list the first delivery fixed wins over the ticks"
        );
    }

    #[test]
    fn only_envelopes_count_as_issue_content() {
        let envelope = crate::forge::envelope::forge_untrusted_envelope(
            "github",
            &crate::forge::envelope::ForgeSnapshot {
                title: "Login loop".into(),
                body: Some("Steps: sign in twice.".into()),
                labels: vec![],
                author: None,
            },
        );
        let cfg = WorkTaskConfig {
            prompt_blocks: vec![
                serde_json::json!({"type": "text", "text": "Fix the issue below."}),
                serde_json::json!({"type": "text", "text": envelope}),
                serde_json::json!({"type": "image", "data": "…"}),
            ],
            ..Default::default()
        };
        let content = issue_content(&cfg).expect("the envelope");
        assert!(content.contains("Steps: sign in twice."), "{content}");
        assert!(!content.contains("Fix the issue below."), "{content}");
        assert_eq!(issue_content(&WorkTaskConfig::default()), None);

        // A task made from several issues has one numbered envelope each.
        let item = |number: i64, body: &str| {
            crate::forge::envelope::forge_untrusted_item_envelope(
                "github",
                number,
                &crate::forge::envelope::ForgeSnapshot {
                    title: format!("Issue {number}"),
                    body: Some(body.into()),
                    labels: vec![],
                    author: None,
                },
            )
        };
        let several = WorkTaskConfig {
            prompt_blocks: vec![
                serde_json::json!({"type": "text", "text": "Fix the issues below."}),
                serde_json::json!({"type": "text", "text": item(3, "First report.")}),
                serde_json::json!({"type": "text", "text": item(5, "Second report.")}),
            ],
            ..Default::default()
        };
        let content = issue_content(&several).expect("both envelopes");
        assert!(content.contains("First report.") && content.contains("Second report."));
    }

    #[test]
    fn a_thread_keeps_its_newest_comments_within_its_share() {
        let comments: Vec<Comment> = (0..15)
            .map(|i| Comment {
                author: Some(format!("u{i}")),
                body: format!("comment {i}"),
            })
            .collect();
        let thread = thread_of(7, comments, false);
        assert_eq!(thread.comments.len(), COMMENTS_PER_ITEM);
        assert_eq!(thread.comments.first().unwrap().body, "comment 5");
        assert_eq!(thread.comments.last().unwrap().body, "comment 14");
        assert!(thread.earlier);

        let long: Vec<Comment> = (0..6)
            .map(|i| Comment {
                author: None,
                body: format!("{i}{}", "x".repeat(COMMENT_CAP * 2)),
            })
            .collect();
        let thread = thread_of(7, long, false);
        let total: usize = thread.comments.iter().map(|c| c.body.chars().count()).sum();
        assert!(total <= COMMENTS_PER_ITEM_CAP, "{total}");
        assert!(
            thread.comments.last().unwrap().body.starts_with('5'),
            "the newest stays"
        );
        assert!(thread.earlier);

        let quiet = thread_of(7, vec![], false);
        assert!(quiet.comments.is_empty() && !quiet.earlier && !quiet.later_unread);
    }

    #[test]
    fn rounds_are_summaries_and_send_back_feedback_in_order() {
        let events = vec![
            (
                "agent_verdict".to_string(),
                serde_json::json!({"verdict": "success", "summary": "First try."}),
            ),
            (
                "user_action".to_string(),
                serde_json::json!({"action": "start"}),
            ),
            (
                "user_action".to_string(),
                serde_json::json!({"action": "return", "feedback": "Also handle logout."}),
            ),
            (
                "agent_verdict".to_string(),
                serde_json::json!({"verdict": "success", "summary": " "}),
            ),
            (
                "agent_verdict".to_string(),
                serde_json::json!({"verdict": "success", "summary": "Both done."}),
            ),
        ];
        assert_eq!(
            rounds_of(events.into_iter()),
            [
                Round::Summary("First try.".into()),
                Round::Feedback("Also handle logout.".into()),
                Round::Summary("Both done.".into()),
            ]
        );

        let many = (0..20).map(|i| {
            (
                "agent_verdict".to_string(),
                serde_json::json!({"summary": format!("run {i}")}),
            )
        });
        let kept = rounds_of(many);
        assert_eq!(kept.len(), MAX_ROUNDS);
        assert_eq!(kept.last(), Some(&Round::Summary("run 19".into())));
    }

    fn git(dir: &std::path::Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    fn commit_all(dir: &std::path::Path) {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", "x", "--allow-empty"]);
    }

    #[tokio::test]
    async fn a_template_is_the_committed_one_where_the_forges_look() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(dir.path().join("README.md"), "x").unwrap();
        commit_all(dir.path());
        assert_eq!(template(root).await, None);

        std::fs::create_dir_all(dir.path().join(".github/PULL_REQUEST_TEMPLATE")).unwrap();
        std::fs::write(
            dir.path().join(".github/PULL_REQUEST_TEMPLATE/b.md"),
            "## B",
        )
        .unwrap();
        std::fs::write(
            dir.path().join(".github/PULL_REQUEST_TEMPLATE/a.md"),
            "## A",
        )
        .unwrap();
        // Not committed yet: the checkout alone does not make a template.
        assert_eq!(template(root).await, None);
        commit_all(dir.path());
        assert_eq!(
            template(root).await,
            Some((
                ".github/PULL_REQUEST_TEMPLATE/a.md".to_string(),
                "## A".to_string()
            ))
        );

        std::fs::write(
            dir.path().join(".github/pull_request_template.md"),
            "## Summary\n",
        )
        .unwrap();
        commit_all(dir.path());
        assert_eq!(
            template(root).await,
            Some((
                ".github/pull_request_template.md".to_string(),
                "## Summary".to_string()
            ))
        );
    }

    /// A committed symlink is never a template: what it points at would go
    /// into a prompt.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_symlinked_template_is_never_read() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.md"), "TOP SECRET").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(dir.path().join(".github")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.md"),
            dir.path().join(".github/pull_request_template.md"),
        )
        .unwrap();
        commit_all(dir.path());
        assert_eq!(template(root).await, None);
    }

    fn context(patch: String, threads: Vec<Thread>, rounds: Vec<Round>) -> PrContext {
        PrContext {
            task_title: "Fix login".into(),
            work_order: "Fix it".into(),
            report: false,
            target: Target {
                noun: "pull request",
                forge: None,
                owner_repo: None,
                base_branch: "main".into(),
                head_branch: None,
                draft: false,
            },
            issues: vec![],
            issue_content: None,
            threads,
            rounds,
            latest_summary: None,
            commits: vec![],
            scope: CommitScope {
                patch,
                ..Default::default()
            },
            template: None,
            notes: vec![],
        }
    }

    #[test]
    fn fitting_cuts_the_diff_then_comments_then_history() {
        let patch = format!(
            "diff --git a/x b/x\n@@ -1 +1 @@\n{}",
            "+line\n".repeat(2_000)
        );
        let mut within = context(patch.clone(), vec![], vec![]);
        within.fit(1_000_000);
        assert_eq!(within.scope.patch, patch);
        assert!(within.notes.is_empty());

        let mut cut = context(patch.clone(), vec![], vec![]);
        cut.fit(6_000);
        assert!(cut.scope.patch.chars().count() < patch.chars().count());
        assert_eq!(cut.notes, [Note::DiffTrimmed]);

        let thread = Thread {
            number: 7,
            comments: (0..5)
                .map(|i| Comment {
                    author: None,
                    body: format!("{i}{}", "c".repeat(900)),
                })
                .collect(),
            earlier: false,
            later_unread: false,
        };
        let rounds = vec![
            Round::Summary("s".repeat(1_000)),
            Round::Feedback("f".repeat(1_000)),
        ];
        let mut tight = context(String::new(), vec![thread], rounds);
        tight.fit(1_500);
        assert!(tight.threads[0].comments.is_empty(), "comments go first");
        assert_eq!(
            tight.rounds,
            [Round::Feedback("f".repeat(1_000))],
            "then the oldest rounds"
        );
        assert_eq!(tight.notes, [Note::ContextTrimmed]);
        assert_eq!(tight.task_title, "Fix login");
    }
}
