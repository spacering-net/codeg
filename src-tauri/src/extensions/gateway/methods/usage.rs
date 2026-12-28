//! Token usage (plan §6.2 `usage:read`).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! Answered by `token_usage_report_core` over the materialized usage facts
//! the usage dashboard reads: no session file is parsed, nothing is written,
//! and no sync is started (the facts are as fresh as the dashboard's last
//! sync).

use chrono::{DateTime, Utc};
use codeg_extension::api::usage::{
    UsageBreakdown, UsageRange, UsageSummary, UsageSummaryParams, UsageTotals,
};
use codeg_extension::{ExtError, ExtResult};

use crate::commands::token_usage::token_usage_report_core;
use crate::extensions::gateway::MethodContext;
use crate::models::token_usage::{TokenUsageBreakdownItem, TokenUsageFilter, TokenUsageTotals};

/// `usage/summary`. A read-only token usage summary over `range`.
///
/// The range is `[start, end)` in Unix epoch milliseconds, each end within
/// the years 0000 … 9999 UTC. An open end is resolved to the moment of the
/// call; an open start stays open (from the first recorded turn) and is
/// reported as the first turn found, or left absent when there is none.
/// `folderId` includes the worktree folders created under it (the report
/// expands it); `agent` is an agent's wire id.
///
/// The dashboard's scan keeps the newest turns when a range holds more than
/// it sums (`truncated`); the reported `range.start` is then the earliest
/// turn actually summed, and other turns at that same millisecond may be
/// left out (CCR M3-2). `conversationCount` counts the distinct
/// conversations of the summed turns (the dashboard's headline count follows
/// the workspace list instead, which is not what the contract describes).
/// Errors: `invalid_params` (a time out of range, `start` after `end`, a
/// folder id that is not a number), `internal` (database).
pub async fn summary(
    cx: &MethodContext<'_>,
    params: UsageSummaryParams,
) -> ExtResult<UsageSummary> {
    let start = params.range.start.map(at_millis).transpose()?;
    let end = match params.range.end {
        Some(end) => at_millis(end)?,
        None => Utc::now(),
    };
    if let Some(start) = start {
        if start > end {
            return Err(ExtError::invalid_params(
                "the range's start is after its end",
            ));
        }
    }
    let folder_ids = match params.folder_id.as_deref() {
        Some(folder) => Some(vec![folder.trim().parse::<i32>().map_err(|_| {
            ExtError::invalid_params(format!("folderId {folder:?} is not a folder id"))
        })?]),
        None => None,
    };

    let filter = TokenUsageFilter {
        start,
        end: Some(end),
        folder_ids,
        agent_types: params.agent.map(|agent| vec![agent]),
        ..Default::default()
    };
    let report = token_usage_report_core(&cx.deps.services.db.conn, filter)
        .await
        .map_err(|error| ExtError::internal(format!("token usage: {error}")))?;

    // Every conversation is in one folder (it may have had several agents), so
    // the per-folder distinct counts add up to the distinct conversations of
    // the summed turns.
    let mut summed = totals(&report.totals);
    summed.conversation_count = report
        .by_folder
        .iter()
        .map(|item| item.conversation_count)
        .sum();
    let summed_start = if report.truncated {
        report.first_activity_at.or(start)
    } else {
        start.or(report.first_activity_at)
    };

    Ok(UsageSummary {
        range: UsageRange {
            start: summed_start.map(|at| at.timestamp_millis()),
            end: Some(end.timestamp_millis()),
        },
        totals: summed,
        by_agent: breakdown(&report.by_agent),
        by_model: breakdown(&report.by_model),
        truncated: report.truncated,
    })
}

/// 0000-01-01T00:00:00Z.
const MIN_RANGE_MILLIS: i64 = -62_167_219_200_000;
/// The last millisecond of 9999-12-31 UTC.
const MAX_RANGE_MILLIS: i64 = 253_402_300_799_999;

/// A range end as a time. Only the years 0000 … 9999 UTC (signed epoch
/// milliseconds, pre-1970 included): the dashboard's chart bucketing steps a
/// millisecond back from the end and shifts by the time zone with unchecked
/// arithmetic, which panics at chrono's own limits, far outside these years.
fn at_millis(millis: i64) -> ExtResult<DateTime<Utc>> {
    if !(MIN_RANGE_MILLIS..=MAX_RANGE_MILLIS).contains(&millis) {
        return Err(ExtError::invalid_params(format!(
            "{millis} is outside the years 0000 … 9999 UTC"
        )));
    }
    DateTime::<Utc>::from_timestamp_millis(millis)
        .ok_or_else(|| ExtError::invalid_params(format!("{millis} is not a representable time")))
}

fn totals(totals: &TokenUsageTotals) -> UsageTotals {
    UsageTotals {
        input_tokens: totals.input_tokens,
        output_tokens: totals.output_tokens,
        cache_creation_tokens: totals.cache_creation_tokens,
        cache_read_tokens: totals.cache_read_tokens,
        total_tokens: totals.total_tokens,
        turn_count: totals.turn_count,
        conversation_count: totals.conversation_count,
    }
}

/// The items, largest first (by total tokens, then by key).
fn breakdown(items: &[TokenUsageBreakdownItem]) -> Vec<UsageBreakdown> {
    let mut out: Vec<UsageBreakdown> = items
        .iter()
        .map(|item| UsageBreakdown {
            key: item.key.clone(),
            label: item.label.clone(),
            totals: UsageTotals {
                input_tokens: item.input_tokens,
                output_tokens: item.output_tokens,
                cache_creation_tokens: item.cache_creation_tokens,
                cache_read_tokens: item.cache_read_tokens,
                total_tokens: item.total_tokens,
                turn_count: item.turn_count,
                conversation_count: item.conversation_count,
            },
        })
        .collect();
    out.sort_by(|a, b| {
        b.totals
            .total_tokens
            .cmp(&a.totals.total_tokens)
            .then_with(|| a.key.cmp(&b.key))
    });
    out
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use codeg_extension::api::usage::{UsageRange, UsageSummaryParams};
    use codeg_extension::{Capability, ExtErrorCode};

    use crate::db::service::token_usage_service::{replace_conversation_facts, UsageFact};
    use crate::db::test_helpers::{seed_conversation, seed_folder};
    use crate::extensions::gateway::testkit::fixture;
    use crate::models::AgentType;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("a time")
            .with_timezone(&Utc)
    }

    fn fact(key: &str, when: &str, model: &str, input: i64, output: i64) -> UsageFact {
        UsageFact {
            turn_key: key.to_owned(),
            occurred_at: at(when),
            agent_type: None,
            model: Some(model.to_owned()),
            input_tokens: input,
            output_tokens: output,
            cache_creation_tokens: 0,
            cache_read_tokens: 0,
            duration_ms: 0,
        }
    }

    #[tokio::test]
    async fn methods_usage_summary_over_range() {
        // Seeded token usage: summary over a range sums only rows in it. The
        // Claude conversation had a turn on Codex.
        let fx = fixture().await;
        let db = &fx.state.db;
        let folder = seed_folder(db, "/tmp/m3-usage").await;
        let other_folder = seed_folder(db, "/tmp/m3-usage-other").await;
        let claude = seed_conversation(db, folder, AgentType::ClaudeCode).await;
        let codex = seed_conversation(db, other_folder, AgentType::Codex).await;
        let mut on_codex = fact("t2", "2026-08-02T10:00:00Z", "sonnet", 50, 5);
        on_codex.agent_type = Some("codex".to_owned());
        replace_conversation_facts(
            &db.conn,
            claude,
            Utc::now(),
            &[
                fact("t1", "2026-08-01T10:00:00Z", "opus", 100, 10),
                on_codex,
                fact("t3", "2026-09-01T10:00:00Z", "opus", 1000, 1000),
            ],
        )
        .await
        .expect("claude facts");
        replace_conversation_facts(
            &db.conn,
            codex,
            Utc::now(),
            &[fact("c1", "2026-08-03T10:00:00Z", "gpt", 7, 3)],
        )
        .await
        .expect("codex facts");

        let activation = fx.activate("acme.board", &[Capability::UsageRead]);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);

        let start = at("2026-08-01T00:00:00Z").timestamp_millis();
        let end = at("2026-09-01T00:00:00Z").timestamp_millis();
        let august = super::summary(
            &cx,
            UsageSummaryParams {
                range: UsageRange {
                    start: Some(start),
                    end: Some(end),
                },
                folder_id: None,
                agent: None,
            },
        )
        .await
        .expect("summary");
        assert_eq!(
            august.range,
            UsageRange {
                start: Some(start),
                end: Some(end)
            }
        );
        assert_eq!(august.totals.input_tokens, 157);
        assert_eq!(august.totals.output_tokens, 18);
        assert_eq!(august.totals.total_tokens, 175);
        assert_eq!(august.totals.turn_count, 3);
        assert_eq!(
            august.totals.conversation_count, 2,
            "the conversations of the summed turns"
        );
        assert!(!august.truncated);
        assert_eq!(
            august.by_agent.first().map(|item| item.key.as_str()),
            Some("claude_code"),
            "largest first"
        );
        let of_agents: Vec<u64> = august
            .by_agent
            .iter()
            .map(|item| item.totals.total_tokens)
            .collect();
        assert_eq!(of_agents, [110, 65]);
        assert_eq!(
            august.by_model.first().map(|item| item.key.as_str()),
            Some("opus")
        );

        // One folder only.
        let one_folder = super::summary(
            &cx,
            UsageSummaryParams {
                range: UsageRange {
                    start: Some(start),
                    end: Some(end),
                },
                folder_id: Some(other_folder.to_string()),
                agent: None,
            },
        )
        .await
        .expect("summary");
        assert_eq!(one_folder.totals.total_tokens, 10);

        // One agent, with an open start: resolved to the first turn found,
        // and an open end resolved to now.
        let open = super::summary(
            &cx,
            UsageSummaryParams {
                range: UsageRange::default(),
                folder_id: None,
                agent: Some("claude_code".to_owned()),
            },
        )
        .await
        .expect("summary");
        assert_eq!(open.totals.total_tokens, 2110);
        assert_eq!(
            open.range.start,
            Some(at("2026-08-01T10:00:00Z").timestamp_millis())
        );
        assert!(open.range.end.is_some());

        let backwards = super::summary(
            &cx,
            UsageSummaryParams {
                range: UsageRange {
                    start: Some(end),
                    end: Some(start),
                },
                folder_id: None,
                agent: None,
            },
        )
        .await
        .expect_err("start after end");
        assert!(backwards.is(ExtErrorCode::InvalidParams));

        // Pre-1970 times are ordinary signed epoch milliseconds.
        let early = super::summary(
            &cx,
            UsageSummaryParams {
                range: UsageRange {
                    start: Some(-1),
                    end: Some(start),
                },
                folder_id: None,
                agent: None,
            },
        )
        .await
        .expect("a pre-1970 start");
        assert_eq!(early.totals.total_tokens, 0);

        // Times outside the years 0000 … 9999 are refused before the report
        // runs (its chart bucketing would overflow at chrono's limits).
        for range in [
            UsageRange {
                start: None,
                end: Some(i64::MIN),
            },
            UsageRange {
                start: Some(super::MIN_RANGE_MILLIS - 1),
                end: None,
            },
            UsageRange {
                start: None,
                end: Some(i64::MAX),
            },
        ] {
            let error = super::summary(
                &cx,
                UsageSummaryParams {
                    range,
                    folder_id: None,
                    agent: None,
                },
            )
            .await
            .expect_err("out of range");
            assert!(error.is(ExtErrorCode::InvalidParams), "{range:?}");
        }
    }
}
