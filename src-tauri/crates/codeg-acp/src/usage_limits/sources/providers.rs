//! Balances and coding-plan windows of the model providers an agent is bound
//! to, read with the key codeg already holds for the binding. Only endpoints
//! a peer reads and parses are here (plan §6.3): DeepSeek (orca
//! `deepseek-fetcher.ts`), Zhipu / Z.ai (orca `zcode-usage-fetcher.ts`),
//! MiniMax (paseo `minimax-usage-source`) and OpenRouter spend (paseo
//! `openrouter-host-usage-source`).

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::sources::credential_fingerprint;
use crate::usage_limits::http;
use crate::usage_limits::model::{
    BalanceUnit, UsageBalance, UsageFigures, UsageProblem, UsageSource, UsageWindow, WindowKind,
};
use crate::usage_limits::ownership::ProviderTarget;

use super::{clamp_percent, digest, number, report_id, title_case, Attempt, Failure, Fetched};

const TIMEOUT: Duration = Duration::from_secs(15);

/// One report for one key at one service, whichever source or model provider
/// holds it. The id is a digest; the key can't be read from it.
pub fn provider_report_id(target: &ProviderTarget) -> String {
    let key = credential_fingerprint(&target.api_key);
    report_id(target.source.as_str(), &format!("key:{key}:{}", target.host))
}

pub fn fingerprint(target: &ProviderTarget) -> String {
    digest(&["provider-key", target.api_key.trim()])
}

pub async fn fetch(target: &ProviderTarget, now: DateTime<Utc>) -> Attempt {
    Attempt {
        fingerprint: Some(fingerprint(target)),
        result: read(target, now)
            .await
            .map_err(|failure| failure.redacted(target.api_key.trim())),
    }
}

async fn read(target: &ProviderTarget, now: DateTime<Utc>) -> Result<Fetched, Failure> {
    let key = target.api_key.trim();
    let bearer = format!("Bearer {key}");
    let json = "application/json".to_string();
    let (url, hosts, headers): (String, Vec<&str>, Vec<(&str, String)>) = match target.source {
        UsageSource::DeepSeek => (
            "https://api.deepseek.com/user/balance".into(),
            vec!["api.deepseek.com"],
            vec![("Authorization", bearer), ("Accept", json)],
        ),
        UsageSource::Zhipu => (
            format!("https://{}/api/monitor/usage/quota/limit", target.host),
            vec!["open.bigmodel.cn", "api.z.ai"],
            // The key itself, without `Bearer`.
            vec![
                ("Authorization", key.to_string()),
                ("Accept-Language", "en-US,en".into()),
                ("Content-Type", json),
            ],
        ),
        UsageSource::MiniMax => (
            format!("https://{}/v1/token_plan/remains", target.host),
            vec!["api.minimax.io", "api.minimaxi.com"],
            vec![("Authorization", bearer), ("Accept", json)],
        ),
        UsageSource::OpenRouter => (
            "https://openrouter.ai/api/v1/key".into(),
            vec!["openrouter.ai"],
            vec![("Authorization", bearer), ("Accept", json)],
        ),
        other => {
            return Err(Failure::failed(format!(
                "{} is not a provider",
                other.as_str()
            )))
        }
    };
    let answer = http::get(&url, &hosts, &headers, key, TIMEOUT)
        .await
        .map_err(Failure::new)?;
    if answer.status == 429 {
        return Err(Failure {
            problem: UsageProblem::Failed {
                message: "rate limited".into(),
            },
            retry_after_secs: http::retry_after_secs(answer.retry_after.as_deref(), now),
            claude_rate_limited: false,
        });
    }
    if let Some(problem) = http::status_problem(&answer, key) {
        return Err(Failure::new(problem));
    }
    let body: Value = serde_json::from_str(&answer.body)
        .map_err(|_| Failure::failed("the provider did not answer JSON"))?;
    let (figures, plan_label) = match target.source {
        UsageSource::DeepSeek => (parse_deepseek(&body)?, None),
        UsageSource::Zhipu => parse_zhipu(&body, now)?,
        UsageSource::MiniMax => (parse_minimax(&body)?, None),
        UsageSource::OpenRouter => (parse_openrouter(&body)?, None),
        _ => unreachable!("filtered above"),
    };
    Ok(Fetched {
        figures,
        account_label: None,
        plan_label,
    })
}

/// `balance_infos[]` with decimal strings, one balance per currency (USD and
/// CNY first, so the order does not flicker).
pub fn parse_deepseek(body: &Value) -> Result<UsageFigures, Failure> {
    let rows = body
        .get("balance_infos")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::failed("no balance in the answer"))?;
    let mut balances: Vec<UsageBalance> = Vec::new();
    for row in rows.iter().take(8) {
        let Some(currency) = row
            .get("currency")
            .and_then(Value::as_str)
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
        else {
            continue;
        };
        let id = format!("balance:{currency}");
        if balances.iter().any(|known| known.id == id) {
            continue;
        }
        let (Some(total), granted, topped_up) = (
            number(row.get("total_balance")),
            number(row.get("granted_balance")),
            number(row.get("topped_up_balance")),
        ) else {
            continue;
        };
        let mut balance = UsageBalance::new(id, "Balance", BalanceUnit::Currency(currency));
        balance.remaining = Some(total);
        balance.granted = granted;
        balance.topped_up = topped_up;
        balances.push(balance);
    }
    if balances.is_empty() {
        return Err(Failure::failed("no balance in the answer"));
    }
    let rank = |balance: &UsageBalance| match &balance.unit {
        BalanceUnit::Currency(code) if code == "USD" => 0,
        BalanceUnit::Currency(code) if code == "CNY" => 1,
        _ => 2,
    };
    balances.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.id.cmp(&b.id)));
    Ok(UsageFigures {
        windows: Vec::new(),
        balances,
        reset_credits: None,
    })
}

fn zhipu_used_percent(limit: &Value) -> Option<f64> {
    if let Some(total) = number(limit.get("usage")).filter(|total| *total > 0.0) {
        let current = number(limit.get("currentValue"));
        let remaining = number(limit.get("remaining"));
        if current.is_some() || remaining.is_some() {
            let used = current.unwrap_or(total - remaining.unwrap_or(0.0));
            return Some(clamp_percent(used / total * 100.0));
        }
    }
    number(limit.get("percentage")).map(clamp_percent)
}

/// Window length: `number` × the unit's minutes; Z.ai encodes its monthly MCP
/// allowance as `TIME_LIMIT`, unit 5, number 1.
fn zhipu_minutes(limit: &Value) -> Option<f64> {
    let kind = limit.get("type").and_then(Value::as_str);
    let unit = number(limit.get("unit"))?;
    let count = number(limit.get("number"))?;
    if kind == Some("TIME_LIMIT") && unit == 5.0 && count == 1.0 {
        return Some(43_200.0);
    }
    if count <= 0.0 || count.fract() != 0.0 {
        return None;
    }
    let per = match unit as i64 {
        1 => 1440.0,
        3 => 60.0,
        5 => 1.0,
        6 => 10_080.0,
        _ => return None,
    };
    Some(count * per)
}

pub fn parse_zhipu(
    body: &Value,
    now: DateTime<Utc>,
) -> Result<(UsageFigures, Option<String>), Failure> {
    let code_ok = match body.get("code") {
        None | Some(Value::Null) => true,
        Some(code) => matches!(number(Some(code)), Some(c) if c == 0.0 || c == 200.0),
    };
    let data = body.get("data");
    let limits = data.and_then(|d| d.get("limits")).and_then(Value::as_array);
    let (true, true, Some(limits)) = (
        body.get("success").and_then(Value::as_bool) == Some(true),
        code_ok,
        limits,
    ) else {
        let message = body
            .get("msg")
            .and_then(Value::as_str)
            .unwrap_or("the quota answer has no limits")
            .to_string();
        return Err(Failure::new(UsageProblem::NoSubscription {
            message: Some(message),
        }));
    };
    let mut windows: Vec<UsageWindow> = Vec::new();
    let mut plan: Vec<(f64, UsageWindow)> = Vec::new();
    let mut monthly: Option<UsageWindow> = None;
    for limit in limits.iter().filter(|l| l.is_object()) {
        let kind = limit.get("type").and_then(Value::as_str);
        let (Some(used), Some(mins)) = (zhipu_used_percent(limit), zhipu_minutes(limit)) else {
            continue;
        };
        let mut resets_at = number(limit.get("nextResetTime")).and_then(super::epoch);
        // A five-hour window whose reset is more than five hours out is a
        // stale marker, not this window's (orca).
        if mins == 300.0 && resets_at.is_some_and(|at| at > now + chrono::Duration::minutes(301)) {
            resets_at = None;
        }
        match kind {
            Some("TOKENS_LIMIT") | Some("CREDIT_LIMIT") => {
                let (id, window_kind, label) = if mins == 300.0 {
                    ("five_hour", WindowKind::Session, "Session")
                } else if mins == 10_080.0 {
                    ("weekly", WindowKind::Weekly, "Weekly")
                } else {
                    continue;
                };
                if plan.iter().any(|(_, w)| w.id == id) {
                    continue;
                }
                plan.push((
                    mins,
                    UsageWindow {
                        id: id.into(),
                        kind: window_kind,
                        label: label.into(),
                        scope_label: None,
                        used_percent: used,
                        resets_at,
                        duration_mins: Some(mins as u32),
                        model_scope: Vec::new(),
                    },
                ));
            }
            Some("TIME_LIMIT") if monthly.is_none() => {
                monthly = Some(UsageWindow {
                    id: "monthly_mcp".into(),
                    kind: WindowKind::Monthly,
                    label: "Monthly · MCP".into(),
                    scope_label: Some("MCP".into()),
                    used_percent: used,
                    resets_at,
                    duration_mins: Some(mins as u32),
                    model_scope: Vec::new(),
                });
            }
            _ => {}
        }
    }
    plan.sort_by(|a, b| a.0.total_cmp(&b.0));
    windows.extend(plan.into_iter().map(|(_, w)| w));
    windows.extend(monthly);
    if windows.is_empty() {
        return Err(Failure::failed("the quota answer had no usable limits"));
    }
    let level = data
        .and_then(|d| d.get("level"))
        .and_then(Value::as_str)
        .and_then(title_case);
    Ok((
        UsageFigures {
            windows,
            balances: Vec::new(),
            reset_credits: None,
        },
        level,
    ))
}

pub fn parse_minimax(body: &Value) -> Result<UsageFigures, Failure> {
    if let Some(code) = number(body.pointer("/base_resp/status_code")) {
        if code != 0.0 {
            return Err(Failure::new(UsageProblem::NoSubscription {
                message: body
                    .pointer("/base_resp/status_msg")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            }));
        }
    }
    let used_from = |remaining_percent: Option<f64>, total: Option<f64>, used: Option<f64>| match (
        remaining_percent,
        total,
        used,
    ) {
        (Some(left), _, _) => Some(clamp_percent(100.0 - left)),
        (None, Some(total), Some(used)) if total > 0.0 => Some(clamp_percent(used / total * 100.0)),
        _ => None,
    };
    let mut windows = Vec::new();
    for model in body
        .get("model_remains")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = model
            .get("model_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("token-plan")
            .to_string();
        if let Some(used) = used_from(
            number(model.get("current_interval_remaining_percent")),
            number(model.get("current_interval_total_count")),
            number(model.get("current_interval_usage_count")),
        ) {
            windows.push(UsageWindow {
                id: format!("minimax:interval:{name}"),
                kind: WindowKind::Session,
                label: format!("{name} · Interval"),
                scope_label: Some(name.clone()),
                used_percent: used,
                resets_at: number(model.get("end_time")).and_then(super::epoch),
                duration_mins: None,
                model_scope: Vec::new(),
            });
        }
        if let Some(used) = used_from(
            number(model.get("current_weekly_remaining_percent")),
            number(model.get("current_weekly_total_count")),
            number(model.get("current_weekly_usage_count")),
        ) {
            windows.push(UsageWindow {
                id: format!("minimax:weekly:{name}"),
                kind: WindowKind::Weekly,
                label: format!("{name} · Weekly"),
                scope_label: Some(name.clone()),
                used_percent: used,
                resets_at: number(model.get("weekly_end_time")).and_then(super::epoch),
                duration_mins: Some(10_080),
                model_scope: Vec::new(),
            });
        }
    }
    if windows.is_empty() {
        return Err(Failure::new(UsageProblem::NoSubscription { message: None }));
    }
    Ok(UsageFigures {
        windows,
        balances: Vec::new(),
        reset_credits: None,
    })
}

/// What the key spent today, this week and this month (UTC). The balance
/// needs a management key, which codeg does not hold.
pub fn parse_openrouter(body: &Value) -> Result<UsageFigures, Failure> {
    let data = body
        .get("data")
        .filter(|d| d.is_object())
        .ok_or_else(|| Failure::failed("the key answer has no data"))?;
    let mut balances = Vec::new();
    for (field, id, label) in [
        ("usage_daily", "spend_daily", "Today"),
        ("usage_weekly", "spend_weekly", "This week"),
        ("usage_monthly", "spend_monthly", "This month"),
    ] {
        if let Some(spent) = number(data.get(field)) {
            let mut balance = UsageBalance::new(id, label, BalanceUnit::Currency("USD".into()));
            balance.used = Some(spent);
            balances.push(balance);
        }
    }
    if balances.is_empty() {
        return Err(Failure::failed("the key answer has no spend"));
    }
    Ok(UsageFigures {
        windows: Vec::new(),
        balances,
        reset_credits: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-06T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn deepseek_balances_per_currency() {
        let body = json!({
            "is_available": true,
            "balance_infos": [
                {"currency": "CNY", "total_balance": "86.20", "granted_balance": "10.00", "topped_up_balance": "76.20"},
                {"currency": "USD", "total_balance": "1.5", "granted_balance": "0", "topped_up_balance": "1.5"},
                {"currency": "CNY", "total_balance": "1", "granted_balance": "0", "topped_up_balance": "1"},
                {"currency": "EUR", "total_balance": "x"}
            ]
        });
        let figures = parse_deepseek(&body).unwrap();
        let ids: Vec<&str> = figures.balances.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["balance:USD", "balance:CNY"]);
        assert_eq!(figures.balances[1].remaining, Some(86.2));
        assert_eq!(figures.balances[1].granted, Some(10.0));
        assert!(parse_deepseek(&json!({"balance_infos": []})).is_err());
    }

    #[test]
    fn zhipu_limits_convert_units_and_the_monthly_marker() {
        let reset = now() + chrono::Duration::hours(2);
        let body = json!({
            "code": 200, "success": true, "msg": "ok",
            "data": {
                "level": "pro",
                "limits": [
                    {"type": "TOKENS_LIMIT", "unit": 3, "number": 5, "usage": 1000, "currentValue": 340, "nextResetTime": reset.timestamp_millis()},
                    {"type": "TOKENS_LIMIT", "unit": 6, "number": 1, "percentage": 12},
                    {"type": "TIME_LIMIT", "unit": 5, "number": 1, "usage": 100, "remaining": 88, "nextResetTime": 1798000000000_i64},
                    {"type": "TOKENS_LIMIT", "unit": 9, "number": 1, "percentage": 50}
                ]
            }
        });
        let (figures, level) = parse_zhipu(&body, now()).unwrap();
        assert_eq!(level.as_deref(), Some("Pro"));
        let ids: Vec<&str> = figures.windows.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["five_hour", "weekly", "monthly_mcp"]);
        assert!((figures.windows[0].used_percent - 34.0).abs() < 1e-9);
        assert_eq!(
            figures.windows[0].resets_at.unwrap().timestamp(),
            reset.timestamp()
        );
        assert_eq!(figures.windows[1].used_percent, 12.0);
        assert!((figures.windows[2].used_percent - 12.0).abs() < 1e-9);
        assert_eq!(figures.windows[2].kind, WindowKind::Monthly);
    }

    #[test]
    fn a_zhipu_five_hour_reset_too_far_out_is_dropped() {
        let body = json!({"success": true, "data": {"limits": [
            {"type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 1,
             "nextResetTime": (now() + chrono::Duration::hours(9)).timestamp_millis()}
        ]}});
        let (figures, _) = parse_zhipu(&body, now()).unwrap();
        assert!(figures.windows[0].resets_at.is_none());
        let refused = json!({"success": false, "code": 1001, "msg": "no plan"});
        assert!(matches!(
            parse_zhipu(&refused, now()).unwrap_err().problem,
            UsageProblem::NoSubscription { .. }
        ));
    }

    #[test]
    fn minimax_prefers_the_reported_percent_and_flags_no_plan() {
        let body = json!({
            "base_resp": {"status_code": 0},
            "model_remains": [{
                "model_name": "MiniMax-M2",
                "current_interval_total_count": 1500, "current_interval_usage_count": 300,
                "end_time": 1796550000000_i64,
                "current_weekly_remaining_percent": 80, "current_weekly_total_count": 10, "current_weekly_usage_count": 9,
                "weekly_end_time": 1797000000000_i64
            }]
        });
        let figures = parse_minimax(&body).unwrap();
        assert!((figures.windows[0].used_percent - 20.0).abs() < 1e-9);
        assert_eq!(
            figures.windows[0].resets_at.unwrap().timestamp(),
            1_796_550_000
        );
        assert!((figures.windows[1].used_percent - 20.0).abs() < 1e-9);
        let none = json!({"base_resp": {"status_code": 2062, "status_msg": "no token plan"}, "model_remains": null});
        assert_eq!(
            parse_minimax(&none).unwrap_err().problem,
            UsageProblem::NoSubscription {
                message: Some("no token plan".into())
            }
        );
    }

    #[test]
    fn a_key_echoed_in_an_application_error_is_masked() {
        let key = "mm-secret-key-123456";
        let body =
            json!({"base_resp": {"status_code": 1004, "status_msg": format!("invalid key {key}")}});
        let failure = parse_minimax(&body).unwrap_err().redacted(key);
        match failure.problem {
            UsageProblem::NoSubscription {
                message: Some(message),
            } => {
                assert!(!message.contains(key), "{message}");
                assert!(message.contains("[redacted]"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn openrouter_shows_spend_only() {
        let body = json!({"data": {"label": "k", "usage": 26.9, "usage_daily": 1.2, "usage_weekly": 8.7, "usage_monthly": 26.9, "limit": null}});
        let figures = parse_openrouter(&body).unwrap();
        let ids: Vec<&str> = figures.balances.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["spend_daily", "spend_weekly", "spend_monthly"]);
        assert_eq!(figures.balances[2].used, Some(26.9));
        assert!(figures.windows.is_empty());
    }
}
