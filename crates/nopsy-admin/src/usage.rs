//! 사용량 조회·집계(`GET /api/admin/v1/usage`).

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Query, State},
};
use serde::{Deserialize, Serialize};
use time::{Date, Duration as TimeDuration, Month, OffsetDateTime};
use utoipa::{IntoParams, ToSchema};

use crate::{error::AdminError, state::AdminState, valkey::RawUsageEntry};

pub const MAX_USAGE_DAYS: i64 = 35;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UsageGroupBy {
    #[default]
    Day,
    Key,
    Model,
}

#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct UsageQuery {
    pub from: Option<String>,
    pub to: Option<String>,
    pub tenant_id: Option<String>,
    pub key_id: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub group_by: UsageGroupBy,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UsageTotals {
    pub requests: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cache_hits: u64,
}

impl UsageTotals {
    fn add(&mut self, other: &Self) {
        self.requests += other.requests;
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.total_tokens = self.prompt_tokens + self.completion_tokens;
        self.cache_hits += other.cache_hits;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UsageBucket {
    pub group: String,
    pub requests: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cache_hits: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UsageResponse {
    pub from: String,
    pub to: String,
    pub group_by: UsageGroupBy,
    pub totals: UsageTotals,
    pub buckets: Vec<UsageBucket>,
}

pub fn utc_date(unix_ms: u64) -> Date {
    OffsetDateTime::from_unix_timestamp((unix_ms / 1000) as i64)
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
        .date()
}

pub fn format_yyyymmdd(d: Date) -> String {
    format!("{:04}{:02}{:02}", d.year(), d.month() as u8, d.day())
}

pub fn parse_yyyymmdd(s: &str) -> Result<Date, AdminError> {
    if s.len() != 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AdminError::BadRequest(format!("invalid date `{s}`: expected YYYYMMDD")));
    }
    let year: i32 = s[0..4]
        .parse()
        .map_err(|_| AdminError::BadRequest("invalid year".into()))?;
    let m_num: u8 = s[4..6]
        .parse()
        .map_err(|_| AdminError::BadRequest("invalid month".into()))?;
    let day: u8 = s[6..8]
        .parse()
        .map_err(|_| AdminError::BadRequest("invalid day".into()))?;
    let month = Month::try_from(m_num).map_err(|_| AdminError::BadRequest(format!("invalid month in `{s}`")))?;
    Date::from_calendar_date(year, month, day)
        .map_err(|_| AdminError::BadRequest(format!("invalid calendar date `{s}`")))
}

/// 필드 `{model}:{metric}`을 오른쪽 `:` 기준으로 분해한다(`qwen2.5:7b` 등 모델명 내 콜론 보존).
pub fn parse_model_fields(fields: &BTreeMap<String, u64>) -> BTreeMap<String, UsageTotals> {
    let mut per_model: BTreeMap<String, UsageTotals> = BTreeMap::new();
    for (field, &val) in fields {
        let Some((model, metric)) = field.rsplit_once(':') else {
            continue;
        };
        if model.is_empty() {
            continue;
        }
        let slot = per_model.entry(model.to_string()).or_default();
        match metric {
            "requests" => slot.requests += val,
            "prompt_tokens" => {
                slot.prompt_tokens += val;
                slot.total_tokens = slot.prompt_tokens + slot.completion_tokens;
            }
            "completion_tokens" => {
                slot.completion_tokens += val;
                slot.total_tokens = slot.prompt_tokens + slot.completion_tokens;
            }
            "cache_hits" => slot.cache_hits += val,
            _ => {}
        }
    }
    per_model
}

pub fn sum_key_day(entries: &[RawUsageEntry], tenant_id: &str, key_id: &str, date: &str) -> UsageTotals {
    let mut totals = UsageTotals::default();
    for e in entries {
        if e.tenant_id == tenant_id && e.key_id == key_id && e.date == date {
            for m in parse_model_fields(&e.fields).values() {
                totals.add(m);
            }
        }
    }
    totals
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/usage",
    params(UsageQuery),
    responses(
        (status = 200, description = "Aggregated usage", body = UsageResponse),
        (status = 400, description = "Invalid date range", body = crate::error::ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope),
    )
)]
pub async fn get_usage(
    State(state): State<AdminState>,
    Query(q): Query<UsageQuery>,
) -> Result<Json<UsageResponse>, AdminError> {
    let today = utc_date((state.clock)());
    let to_date = match q.to.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => parse_yyyymmdd(s)?,
        None => today,
    };
    let from_date = match q.from.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => parse_yyyymmdd(s)?,
        None => to_date.saturating_sub(TimeDuration::days(6)),
    };
    if from_date > to_date {
        return Err(AdminError::BadRequest("`from` must be <= `to`".into()));
    }
    let span_days = (to_date - from_date).whole_days() + 1;
    if span_days > MAX_USAGE_DAYS {
        return Err(AdminError::BadRequest(format!(
            "date range ({span_days} days) exceeds {MAX_USAGE_DAYS}-day limit"
        )));
    }
    let from_str = format_yyyymmdd(from_date);
    let to_str = format_yyyymmdd(to_date);

    let entries = state.valkey.scan_usage().await.map_err(AdminError::Unavailable)?;

    let tenant_f = q.tenant_id.as_deref().filter(|s| !s.is_empty());
    let key_f = q.key_id.as_deref().filter(|s| !s.is_empty());
    let model_f = q.model.as_deref().filter(|s| !s.is_empty());

    let mut totals = UsageTotals::default();
    let mut grouped: BTreeMap<String, UsageTotals> = BTreeMap::new();

    for e in &entries {
        if e.date < from_str || e.date > to_str {
            continue;
        }
        if tenant_f.is_some_and(|t| e.tenant_id != t) {
            continue;
        }
        if key_f.is_some_and(|k| e.key_id != k) {
            continue;
        }
        for (model, m_tot) in parse_model_fields(&e.fields) {
            if model_f.is_some_and(|m| model != m) {
                continue;
            }
            totals.add(&m_tot);
            let g_key = match q.group_by {
                UsageGroupBy::Day => e.date.clone(),
                UsageGroupBy::Key => e.key_id.clone(),
                UsageGroupBy::Model => model,
            };
            grouped.entry(g_key).or_default().add(&m_tot);
        }
    }

    let buckets = grouped
        .into_iter()
        .map(|(group, t)| UsageBucket {
            group,
            requests: t.requests,
            prompt_tokens: t.prompt_tokens,
            completion_tokens: t.completion_tokens,
            total_tokens: t.total_tokens,
            cache_hits: t.cache_hits,
        })
        .collect();

    Ok(Json(UsageResponse {
        from: from_str,
        to: to_str,
        group_by: q.group_by,
        totals,
        buckets,
    }))
}
