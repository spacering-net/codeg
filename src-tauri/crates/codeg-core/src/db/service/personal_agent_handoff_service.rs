//! Handoff bundles: the inputs a dispatch or a handed-on message was made
//! from, kept as they were (the owner's words above all), and the versions a
//! dispatch's bundle goes through as more are added to it.

use chrono::{DateTime, Utc};
use sea_orm::ExprTrait;
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveValue::{NotSet, Set},
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, Statement, TransactionTrait,
};

use crate::db::entities::personal_agent_dispatch::{self as dispatch, DispatchState};
use crate::db::entities::personal_agent_handoff_source::{self as source, HolderKind, SourceKind};
use crate::db::entities::personal_agent_verification::{self as round, VerificationState};
use crate::db::entities::work_task::{self, WorkTaskStatus};
use crate::db::error::DbError;

/// One source as it goes into a bundle.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NewSource {
    pub kind: SourceKind,
    /// `owner`, `bot:<id>` or `codeg`.
    pub author: String,
    /// Where it came from; a bundle has each once.
    pub input_ref: String,
    pub body: String,
    /// JSON `PromptInputBlock[]`: its attachments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<String>,
    /// When it was written.
    pub at: DateTime<Utc>,
}

/// Write `sources` as the bundle of `holder` at version 1, in their order;
/// a source named twice is kept once.
pub async fn create_bundle<C: ConnectionTrait>(
    conn: &C,
    holder: (HolderKind, i32),
    sources: &[NewSource],
) -> Result<(), DbError> {
    insert_sources(conn, holder, 1, 0, sources).await.map(|_| ())
}

/// Insert `sources` for `holder` at `version`, numbered on from `seq`;
/// those it has already are left out. How many went in.
async fn insert_sources<C: ConnectionTrait>(
    conn: &C,
    holder: (HolderKind, i32),
    version: i32,
    seq: i32,
    sources: &[NewSource],
) -> Result<u64, DbError> {
    let mut added = 0;
    let mut seq = seq;
    for s in sources {
        let row = source::ActiveModel {
            id: NotSet,
            holder_kind: Set(holder.0),
            holder_id: Set(holder.1),
            seq: Set(seq),
            version: Set(version),
            kind: Set(s.kind),
            author: Set(s.author.clone()),
            input_ref: Set(s.input_ref.clone()),
            body: Set(s.body.clone()),
            blocks: Set(s.blocks.clone()),
            created_at: Set(s.at),
        };
        let res = source::Entity::insert(row)
            .on_conflict(
                OnConflict::columns([
                    source::Column::HolderKind,
                    source::Column::HolderId,
                    source::Column::InputRef,
                ])
                .do_nothing()
                .to_owned(),
            )
            .exec_without_returning(conn)
            .await?;
        if res > 0 {
            added += res;
            seq += 1;
        }
    }
    Ok(added)
}

/// The bundle of `holder` as far as `version`, in order (`None`: all of it).
pub async fn bundle_at<C: ConnectionTrait>(
    conn: &C,
    holder: (HolderKind, i32),
    version: Option<i32>,
) -> Result<Vec<source::Model>, DbError> {
    let mut q = source::Entity::find()
        .filter(source::Column::HolderKind.eq(holder.0))
        .filter(source::Column::HolderId.eq(holder.1));
    if let Some(v) = version {
        q = q.filter(source::Column::Version.lte(v));
    }
    Ok(q
        .order_by_asc(source::Column::Version)
        .order_by_asc(source::Column::Seq)
        .all(conn)
        .await?)
}

/// Why an addition to a dispatch's bundle was turned down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendRefusal {
    /// The owner stopped it.
    Stopped,
    /// The owner took it over.
    HandedOver,
    /// Its task is landing or landed.
    Landed,
    /// Other work took it over.
    Replaced(i32),
    /// There is no such dispatch, or it carries no bundle.
    Missing,
}

/// What an addition came to.
#[derive(Debug, Clone, PartialEq)]
pub enum AppendOutcome {
    /// The bundle is at `version` now; the rounds of acceptance it made
    /// stale (the work's requirement changed under them).
    Appended {
        version: i32,
        staled: Vec<round::Model>,
    },
    /// Everything named is in the bundle already: it stays at `version`.
    Unchanged { version: i32 },
    Refused(AppendRefusal),
}

/// Add `sources` to dispatch `id`'s bundle as one new version, in one
/// transaction: the sources, the version, and its rounds of acceptance not
/// concluded or accepted made stale. Not when the dispatch was stopped,
/// handed over, taken over by other work, or its task is landing or landed.
pub async fn append_sources(
    conn: &DatabaseConnection,
    id: i32,
    sources: &[NewSource],
) -> Result<AppendOutcome, DbError> {
    let txn = conn.begin().await?;
    let res = txn
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE personal_agent_dispatch \
                SET bundle_version = bundle_version + 1, updated_at = ? \
              WHERE id = ? AND bundle_version IS NOT NULL \
                AND state NOT IN ('canceled', 'handed_over') \
                AND replaced_by IS NULL \
                AND NOT EXISTS (SELECT 1 FROM work_task t \
                                 WHERE t.personal_agent_dispatch_id = ? \
                                   AND t.status IN ('merging', 'done'))",
            [Utc::now().into(), id.into(), id.into()],
        ))
        .await?;
    if res.rows_affected() == 0 {
        txn.rollback().await?;
        return Ok(AppendOutcome::Refused(refusal(conn, id).await?));
    }
    let d = dispatch::Entity::find_by_id(id)
        .one(&txn)
        .await?
        .ok_or_else(|| DbError::Conflict(format!("dispatch d{id} is gone")))?;
    let version = d.bundle_version.unwrap_or(1);
    let seq = source::Entity::find()
        .filter(source::Column::HolderKind.eq(HolderKind::Dispatch))
        .filter(source::Column::HolderId.eq(id))
        .count(&txn)
        .await?;
    let seq = i32::try_from(seq).unwrap_or(i32::MAX);
    let added = insert_sources(&txn, (HolderKind::Dispatch, id), version, seq, sources).await?;
    if added == 0 {
        txn.rollback().await?;
        return Ok(AppendOutcome::Unchanged {
            version: version - 1,
        });
    }
    let staled = stale_for_update(&txn, id).await?;
    txn.commit().await?;
    Ok(AppendOutcome::Appended { version, staled })
}

async fn refusal(conn: &DatabaseConnection, id: i32) -> Result<AppendRefusal, DbError> {
    let Some(d) = dispatch::Entity::find_by_id(id).one(conn).await? else {
        return Ok(AppendRefusal::Missing);
    };
    if let Some(by) = d.replaced_by {
        return Ok(AppendRefusal::Replaced(by));
    }
    match d.state {
        DispatchState::Canceled => return Ok(AppendRefusal::Stopped),
        DispatchState::HandedOver => return Ok(AppendRefusal::HandedOver),
        _ => {}
    }
    if d.bundle_version.is_none() {
        return Ok(AppendRefusal::Missing);
    }
    let landed = work_task::Entity::find()
        .filter(work_task::Column::PersonalAgentDispatchId.eq(id))
        .filter(work_task::Column::Status.is_in([WorkTaskStatus::Merging, WorkTaskStatus::Done]))
        .one(conn)
        .await?
        .is_some();
    Ok(if landed {
        AppendRefusal::Landed
    } else {
        // It changed back meanwhile; the caller may try again.
        AppendRefusal::Missing
    })
}

/// Make dispatch `id`'s rounds of acceptance that are not concluded, or
/// accepted, stale: the requirement they were judged against was updated.
/// The rounds it moved.
pub async fn stale_for_update<C: ConnectionTrait>(
    conn: &C,
    id: i32,
) -> Result<Vec<round::Model>, DbError> {
    let states = [
        VerificationState::Checking,
        VerificationState::Deciding,
        VerificationState::Asked,
        VerificationState::Accepted,
    ];
    let hit = round::Entity::find()
        .filter(round::Column::DispatchId.eq(id))
        .filter(round::Column::State.is_in(states))
        .all(conn)
        .await?;
    if hit.is_empty() {
        return Ok(hit);
    }
    let now = Utc::now();
    round::Entity::update_many()
        .col_expr(round::Column::State, Expr::value(VerificationState::Stale))
        .col_expr(round::Column::UpdatedAt, Expr::value(now))
        .filter(round::Column::Id.is_in(hit.iter().map(|r| r.id)))
        .filter(round::Column::State.is_in(states))
        .exec(conn)
        .await?;
    Ok(round::Entity::find()
        .filter(round::Column::Id.is_in(hit.iter().map(|r| r.id)))
        .filter(round::Column::State.eq(VerificationState::Stale))
        .all(conn)
        .await?)
}

/// An addition being sent to dispatch `id`'s work: the version it brings
/// the work to, the ledger operation sending it, and (a board task) the run
/// it started.
pub async fn mark_sending(
    conn: &DatabaseConnection,
    id: i32,
    version: i32,
    op_id: &str,
    run_seq: Option<i32>,
) -> Result<(), DbError> {
    dispatch::Entity::update_many()
        .col_expr(dispatch::Column::SendingVersion, Expr::value(Some(version)))
        .col_expr(dispatch::Column::SendingOp, Expr::value(Some(op_id.to_string())))
        .col_expr(dispatch::Column::SendingRunSeq, Expr::value(run_seq))
        .col_expr(dispatch::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(dispatch::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(())
}

/// How a send came out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settle {
    /// It reached the work: the work has the version sent.
    Delivered,
    /// Its work went away before it was taken (a canceled task): nothing
    /// is marked.
    Again,
    /// It did not reach the work — not sent, not known to be, turned down
    /// by the executor, or the run it started failed: that version is not
    /// sent again by itself (an addition after it carries it again).
    Failed,
}

/// Settle the send under way on dispatch `id`, when it is still operation
/// `op_id`'s. Whether it was.
pub async fn settle_sending(
    conn: &DatabaseConnection,
    id: i32,
    op_id: &str,
    how: Settle,
) -> Result<bool, DbError> {
    let mut q = dispatch::Entity::update_many()
        .col_expr(dispatch::Column::SendingVersion, Expr::value(Option::<i32>::None))
        .col_expr(dispatch::Column::SendingOp, Expr::value(Option::<String>::None))
        .col_expr(dispatch::Column::SendingRunSeq, Expr::value(Option::<i32>::None))
        .col_expr(dispatch::Column::UpdatedAt, Expr::value(Utc::now()));
    match how {
        Settle::Delivered => {
            q = q.col_expr(
                dispatch::Column::DeliveredVersion,
                Expr::col(dispatch::Column::SendingVersion),
            );
        }
        Settle::Failed => {
            q = q.col_expr(
                dispatch::Column::SendFailedVersion,
                Expr::col(dispatch::Column::SendingVersion),
            );
        }
        Settle::Again => {}
    }
    let res = q
        .filter(dispatch::Column::Id.eq(id))
        .filter(dispatch::Column::SendingOp.eq(op_id))
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

/// `bot`'s dispatches with additions their work does not have yet, or a
/// send of them under way — of work still its.
pub async fn with_additions(
    conn: &DatabaseConnection,
    bot: i32,
) -> Result<Vec<dispatch::Model>, DbError> {
    use sea_orm::Condition;
    Ok(dispatch::Entity::find()
        .filter(dispatch::Column::BotId.eq(bot))
        .filter(dispatch::Column::IsCheck.eq(false))
        .filter(dispatch::Column::State.is_not_in([DispatchState::Canceled, DispatchState::HandedOver]))
        .filter(dispatch::Column::ReplacedBy.is_null())
        .filter(
            Condition::any()
                .add(dispatch::Column::SendingOp.is_not_null())
                .add(Expr::col(dispatch::Column::BundleVersion).gt(Expr::col(dispatch::Column::DeliveredVersion))),
        )
        .order_by_asc(dispatch::Column::Id)
        .all(conn)
        .await?)
}

/// The dispatch whose send of additions is ledger operation `op_id`.
pub async fn sending_by(
    conn: &DatabaseConnection,
    op_id: &str,
) -> Result<Option<dispatch::Model>, DbError> {
    Ok(dispatch::Entity::find()
        .filter(dispatch::Column::SendingOp.eq(op_id))
        .one(conn)
        .await?)
}

/// Dispatch `id`'s notes, written with it.
pub async fn set_notes<C: ConnectionTrait>(
    conn: &C,
    id: i32,
    notes: Option<&str>,
) -> Result<(), DbError> {
    dispatch::Entity::update_many()
        .col_expr(dispatch::Column::Notes, Expr::value(notes.map(str::to_string)))
        .filter(dispatch::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(())
}

/// Mark message `id` as handing on a bundle.
pub async fn mark_message_bundle<C: ConnectionTrait>(conn: &C, id: i32) -> Result<(), DbError> {
    use crate::db::entities::personal_agent_message as message;
    message::Entity::update_many()
        .col_expr(message::Column::HasBundle, Expr::value(true))
        .filter(message::Column::Id.eq(id))
        .exec(conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::personal_agent_service::{self as svc, Lineage, NewDispatch};
    use crate::db::test_helpers::fresh_in_memory_db;

    fn src(r: &str, kind: SourceKind) -> NewSource {
        NewSource {
            kind,
            author: "owner".into(),
            input_ref: r.into(),
            body: format!("body of {r}"),
            blocks: None,
            at: Utc::now(),
        }
    }

    async fn dispatched(conn: &DatabaseConnection) -> dispatch::Model {
        let bot = 1;
        let d = svc::create_dispatch(
            conn,
            NewDispatch {
                bot_id: bot,
                mode: dispatch::DispatchMode::Session,
                work_snapshot_json: "{}".into(),
                folder_id: None,
                deliverable: None,
                title: "t".into(),
                prompt: "p".into(),
                origin_batch_id: None,
                on_done: None,
                lineage: Lineage::default(),
                notes: None,
                sources: Vec::new(),
                pr_fix: None,
                is_check: false,
            },
        )
        .await
        .expect("dispatch");
        create_bundle(conn, (HolderKind::Dispatch, d.id), &[src("#1", SourceKind::Owner)])
            .await
            .expect("bundle");
        d
    }

    /// An addition is one version for all it brings, leaves out what the
    /// bundle has, and does not move the version when it brings nothing.
    #[tokio::test]
    async fn an_addition_is_one_version() {
        let db = fresh_in_memory_db().await;
        let d = dispatched(&db.conn).await;
        let out = append_sources(
            &db.conn,
            d.id,
            &[src("#1", SourceKind::Owner), src("#2", SourceKind::Owner), src("m3", SourceKind::RelayNote)],
        )
        .await
        .expect("append");
        assert!(matches!(out, AppendOutcome::Appended { version: 2, .. }), "{out:?}");
        let all = bundle_at(&db.conn, (HolderKind::Dispatch, d.id), None).await.expect("bundle");
        let at: Vec<_> = all.iter().map(|s| (s.input_ref.as_str(), s.version, s.seq)).collect();
        assert_eq!(at, vec![("#1", 1, 0), ("#2", 2, 1), ("m3", 2, 2)]);
        assert_eq!(bundle_at(&db.conn, (HolderKind::Dispatch, d.id), Some(1)).await.unwrap().len(), 1);
        let again = append_sources(&db.conn, d.id, &[src("#2", SourceKind::Owner)]).await.unwrap();
        assert_eq!(again, AppendOutcome::Unchanged { version: 2 });
        let d = dispatch::Entity::find_by_id(d.id).one(&db.conn).await.unwrap().unwrap();
        assert_eq!((d.bundle_version, d.delivered_version), (Some(2), Some(1)));
    }

    /// Stopped, handed over, taken over, or landed: the addition is turned
    /// down and the bundle stays as it was.
    #[tokio::test]
    async fn no_addition_once_it_is_out_of_the_work() {
        let db = fresh_in_memory_db().await;
        for (sql, refusal) in [
            ("UPDATE personal_agent_dispatch SET state = 'canceled'", AppendRefusal::Stopped),
            ("UPDATE personal_agent_dispatch SET state = 'handed_over'", AppendRefusal::HandedOver),
            ("UPDATE personal_agent_dispatch SET replaced_by = 99", AppendRefusal::Replaced(99)),
        ] {
            let d = dispatched(&db.conn).await;
            db.conn
                .execute_unprepared(&format!("{sql} WHERE id = {}", d.id))
                .await
                .unwrap();
            let out = append_sources(&db.conn, d.id, &[src("#2", SourceKind::Owner)]).await.unwrap();
            assert_eq!(out, AppendOutcome::Refused(refusal));
            assert_eq!(
                bundle_at(&db.conn, (HolderKind::Dispatch, d.id), None).await.unwrap().len(),
                1
            );
        }
    }

    /// An addition makes the rounds judged against the earlier version
    /// stale — an accepted one too — and leaves concluded ones as they were.
    #[tokio::test]
    async fn an_addition_makes_its_rounds_stale() {
        use crate::db::service::personal_agent_verification_service::{self as vsvc, NewRound};
        let db = fresh_in_memory_db().await;
        let d = dispatched(&db.conn).await;
        let mut ids = Vec::new();
        for (n, state) in [VerificationState::Revised, VerificationState::Accepted].into_iter().enumerate() {
            let r = vsvc::create(
                &db.conn,
                NewRound {
                    bot_id: Some(1),
                    dispatch_id: d.id,
                    round: n as i32 + 1,
                    run_seq: 1,
                    fingerprint: "fp".into(),
                    state,
                    unchecked: false,
                    bundle_version: Some(1),
                },
            )
            .await
            .unwrap();
            ids.push(r.id);
        }
        let out = append_sources(&db.conn, d.id, &[src("#2", SourceKind::Owner)]).await.unwrap();
        let AppendOutcome::Appended { staled, .. } = out else {
            panic!("{out:?}");
        };
        assert_eq!(staled.iter().map(|r| r.id).collect::<Vec<_>>(), vec![ids[1]]);
        let first = vsvc::get(&db.conn, ids[0]).await.unwrap().unwrap();
        assert_eq!(first.state, VerificationState::Revised);
    }

    /// A send settles once, by the operation that made it: delivered moves
    /// the version the work has; a run that failed marks that version.
    #[tokio::test]
    async fn a_send_settles_by_its_operation() {
        let db = fresh_in_memory_db().await;
        let d = dispatched(&db.conn).await;
        append_sources(&db.conn, d.id, &[src("#2", SourceKind::Owner)]).await.unwrap();
        mark_sending(&db.conn, d.id, 2, "op-a", Some(3)).await.unwrap();
        assert!(!settle_sending(&db.conn, d.id, "op-b", Settle::Delivered).await.unwrap());
        assert!(settle_sending(&db.conn, d.id, "op-a", Settle::Failed).await.unwrap());
        let got = dispatch::Entity::find_by_id(d.id).one(&db.conn).await.unwrap().unwrap();
        assert_eq!(
            (got.delivered_version, got.send_failed_version, got.sending_op),
            (Some(1), Some(2), None)
        );
        mark_sending(&db.conn, d.id, 2, "op-c", None).await.unwrap();
        assert!(settle_sending(&db.conn, d.id, "op-c", Settle::Delivered).await.unwrap());
        let got = dispatch::Entity::find_by_id(d.id).one(&db.conn).await.unwrap().unwrap();
        assert_eq!((got.delivered_version, got.sending_version), (Some(2), None));
    }
}
