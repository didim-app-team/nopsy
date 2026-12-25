use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures::StreamExt;
use nopsy_common::CircuitEvent;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use utoipa::{IntoParams, ToSchema};

use crate::{error::AdminError, kube_store::KubeStore, state::AdminState};

#[derive(Debug, Clone)]
pub struct ScrapeTargetResult {
    pub id: String,
    pub body: Result<String, String>,
}

#[async_trait]
pub trait MetricsScraper: Send + Sync {
    async fn scrape_gateway(&self) -> Vec<ScrapeTargetResult>;
    async fn scrape_telemetry(&self) -> Vec<ScrapeTargetResult>;
    async fn scrape_operator(&self) -> Vec<ScrapeTargetResult>;
}

pub struct KubePodScraper {
    kube: KubeStore,
    http: reqwest::Client,
    gateway_urls: Vec<String>,
    telemetry_urls: Vec<String>,
    operator_urls: Vec<String>,
}

impl KubePodScraper {
    pub fn new(
        kube: KubeStore,
        gateway_urls: Vec<String>,
        telemetry_urls: Vec<String>,
        operator_urls: Vec<String>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap_or_default();
        Self {
            kube,
            http,
            gateway_urls,
            telemetry_urls,
            operator_urls,
        }
    }

    async fn fetch_urls(&self, targets: Vec<(String, String)>) -> Vec<ScrapeTargetResult> {
        let futs = targets.into_iter().map(|(id, url)| {
            let http = self.http.clone();
            async move {
                let body = match http.get(&url).send().await {
                    Ok(resp) if resp.status().is_success() => resp.text().await.map_err(|e| e.to_string()),
                    Ok(resp) => Err(format!("HTTP {}", resp.status())),
                    Err(e) => Err(e.to_string()),
                };
                ScrapeTargetResult { id, body }
            }
        });
        futures::future::join_all(futs).await
    }

    async fn discover_or_static(&self, override_urls: &[String], selector: &str, port: u16) -> Vec<(String, String)> {
        if !override_urls.is_empty() {
            return override_urls.iter().map(|u| (u.clone(), u.clone())).collect();
        }
        let Ok(pods) = self.kube.list_pods_by_label(selector).await else {
            return Vec::new();
        };
        pods.into_iter()
            .filter_map(|pod| {
                let name = pod.metadata.name?;
                let status = pod.status?;
                if status.phase.as_deref() != Some("Running") {
                    return None;
                }
                let ip = status.pod_ip?;
                Some((name, format!("http://{ip}:{port}/metrics")))
            })
            .collect()
    }
}

#[async_trait]
impl MetricsScraper for KubePodScraper {
    async fn scrape_gateway(&self) -> Vec<ScrapeTargetResult> {
        let targets = self
            .discover_or_static(&self.gateway_urls, "app.kubernetes.io/name=nopsy-gateway", 9090)
            .await;
        self.fetch_urls(targets).await
    }

    async fn scrape_telemetry(&self) -> Vec<ScrapeTargetResult> {
        let targets = self
            .discover_or_static(&self.telemetry_urls, "app.kubernetes.io/name=nopsy-telemetry", 9400)
            .await;
        self.fetch_urls(targets).await
    }

    async fn scrape_operator(&self) -> Vec<ScrapeTargetResult> {
        let targets = self
            .discover_or_static(&self.operator_urls, "app.kubernetes.io/name=nopsy-operator", 9090)
            .await;
        self.fetch_urls(targets).await
    }
}

#[derive(Default, Clone)]
pub struct FakeScraper {
    inner: Arc<Mutex<FakeScraperState>>,
}

#[derive(Default)]
struct FakeScraperState {
    gateway: Vec<ScrapeTargetResult>,
    telemetry: Vec<ScrapeTargetResult>,
    operator: Vec<ScrapeTargetResult>,
}

impl FakeScraper {
    pub fn set_gateway(&self, items: Vec<(&str, Result<&str, &str>)>) {
        self.inner.lock().unwrap().gateway = items
            .into_iter()
            .map(|(id, r)| ScrapeTargetResult {
                id: id.to_string(),
                body: r.map(str::to_string).map_err(str::to_string),
            })
            .collect();
    }

    pub fn set_telemetry(&self, items: Vec<(&str, Result<&str, &str>)>) {
        self.inner.lock().unwrap().telemetry = items
            .into_iter()
            .map(|(id, r)| ScrapeTargetResult {
                id: id.to_string(),
                body: r.map(str::to_string).map_err(str::to_string),
            })
            .collect();
    }

    pub fn set_operator(&self, items: Vec<(&str, Result<&str, &str>)>) {
        self.inner.lock().unwrap().operator = items
            .into_iter()
            .map(|(id, r)| ScrapeTargetResult {
                id: id.to_string(),
                body: r.map(str::to_string).map_err(str::to_string),
            })
            .collect();
    }
}

#[async_trait]
impl MetricsScraper for FakeScraper {
    async fn scrape_gateway(&self) -> Vec<ScrapeTargetResult> {
        self.inner.lock().unwrap().gateway.clone()
    }
    async fn scrape_telemetry(&self) -> Vec<ScrapeTargetResult> {
        self.inner.lock().unwrap().telemetry.clone()
    }
    async fn scrape_operator(&self) -> Vec<ScrapeTargetResult> {
        self.inner.lock().unwrap().operator.clone()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GatewayGroupKey {
    Model,
    TenantId,
    Task,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, Default)]
pub struct GatewayGroupMetrics {
    pub rps: f64,
    pub tokens_per_sec: f64,
    pub error_ratio: f64,
    pub cache_hit_ratio: f64,
    pub duration_p50_ms: Option<f64>,
    pub duration_p95_ms: Option<f64>,
    pub ttft_p50_ms: Option<f64>,
    pub ttft_p95_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewaySampleView {
    pub scraped_at_unix_ms: u64,
    pub window_secs: f64,
    pub partial: bool,
    pub rps: f64,
    pub tokens_per_sec: f64,
    pub inflight_streams: u64,
    pub status_ratios: BTreeMap<String, f64>,
    pub cache_ratios: BTreeMap<String, f64>,
    pub cache_hit_ratio: f64,
    pub duration_p50_ms: Option<f64>,
    pub duration_p95_ms: Option<f64>,
    pub ttft_p50_ms: Option<f64>,
    pub ttft_p95_ms: Option<f64>,
    pub guardrail_ratios: BTreeMap<String, f64>,
    pub quota_rejection_rps: f64,
    pub quota_rejection_ratios: BTreeMap<String, f64>,
    pub fallback_rps: f64,
    pub fallback_ratio: f64,
    pub groups: BTreeMap<String, GatewayGroupMetrics>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct GatewayMonitoringResponse {
    pub retention_secs: u64,
    pub scrape_interval_secs: u64,
    pub series: Vec<GatewaySampleView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NpuDeviceMetric {
    pub endpoint_id: String,
    pub model: String,
    pub device: String,
    pub uuid: String,
    pub utilization: f64,
    pub temperature_c: f64,
    pub power_w: f64,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub up: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NpuEndpointMetric {
    pub endpoint_id: String,
    pub model: String,
    pub queue_waiting: u64,
    pub kv_cache_usage_percent: f64,
    pub routing_state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NpuSamplePoint {
    pub scraped_at_unix_ms: u64,
    pub window_secs: f64,
    pub partial: bool,
    pub devices: Vec<NpuDeviceMetric>,
    pub endpoints: Vec<NpuEndpointMetric>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct NpuMonitoringResponse {
    pub retention_secs: u64,
    pub scrape_interval_secs: u64,
    pub series: Vec<NpuSamplePoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlacementModelMetric {
    pub namespace: String,
    pub model: String,
    pub group_size: u32,
    pub replicas: u32,
    pub spans_cards: bool,
    pub moving: bool,
    pub failed_group_sizes: u32,
    pub kv_cache_usage_percent: f64,
    pub ttft_p95_ms: f64,
    pub itl_p95_ms: f64,
    pub preemptions: f64,
    pub verdict: String,
    pub allocation_mismatch: bool,
    pub defrag_moves_planned: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlacementNodeMetric {
    pub node: String,
    pub product: String,
    pub free_devices: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlacementProductMetric {
    pub product: String,
    pub stranded_devices: u32,
    pub whole_free_cards: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlacementSamplePoint {
    pub scraped_at_unix_ms: u64,
    pub window_secs: f64,
    pub partial: bool,
    pub models: Vec<PlacementModelMetric>,
    pub nodes: Vec<PlacementNodeMetric>,
    pub products: Vec<PlacementProductMetric>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlacementMonitoringResponse {
    pub retention_secs: u64,
    pub scrape_interval_secs: u64,
    pub series: Vec<PlacementSamplePoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct SequencedCircuitEvent {
    pub seq: u64,
    pub endpoint_id: String,
    pub reason: String,
    pub at_unix_ms: u64,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GatewayMonitoringQuery {
    pub since_unix_ms: Option<u64>,
    pub group_by: Option<GatewayGroupKey>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SinceQuery {
    pub since_unix_ms: Option<u64>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CircuitStreamQuery {
    pub since_seq: Option<u64>,
}

// --- Prometheus Text Format Parser ---

#[derive(Debug, Clone)]
struct PromLine {
    name: String,
    labels: BTreeMap<String, String>,
    value: f64,
}

fn parse_prom_text(text: &str) -> Vec<PromLine> {
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, labels, rest) = if let Some(brace_start) = line.find('{') {
            let name = line[..brace_start].trim().to_string();
            let Some((labels, after_brace)) = parse_labels(&line[brace_start + 1..]) else {
                continue;
            };
            (name, labels, after_brace.trim())
        } else {
            let mut parts = line.split_whitespace();
            let Some(name) = parts.next() else {
                continue;
            };
            let Some(val_tok) = parts.next() else {
                continue;
            };
            (name.to_string(), BTreeMap::new(), val_tok)
        };
        let Some(val_str) = rest.split_whitespace().next() else {
            continue;
        };
        let val = match val_str {
            "+Inf" | "Inf" => f64::INFINITY,
            "-Inf" => f64::NEG_INFINITY,
            "NaN" => continue,
            other => match other.parse::<f64>() {
                Ok(v) if !v.is_nan() => v,
                _ => continue,
            },
        };
        out.push(PromLine {
            name,
            labels,
            value: val,
        });
    }
    out
}

fn parse_labels(s: &str) -> Option<(BTreeMap<String, String>, &str)> {
    let mut map = BTreeMap::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'}' {
            return Some((map, &s[i + 1..]));
        }
        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' && bytes[i] != b'}' {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            return None;
        }
        let key = s[key_start..i].trim().to_string();
        i += 1; // '='
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'"' {
            return None;
        }
        i += 1; // opening quote
        let mut val = String::new();
        let mut closed = false;
        while i < bytes.len() {
            let ch = s[i..].chars().next()?;
            i += ch.len_utf8();
            if ch == '\\' {
                let esc = s[i..].chars().next()?;
                i += esc.len_utf8();
                match esc {
                    'n' => val.push('\n'),
                    '"' => val.push('"'),
                    '\\' => val.push('\\'),
                    other => val.push(other),
                }
            } else if ch == '"' {
                closed = true;
                break;
            } else {
                val.push(ch);
            }
        }
        if !closed {
            return None;
        }
        map.insert(key, val);
    }
    None
}

// --- Gateway Aggregation & Quantile Interpolation ---

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ReqLabels {
    tenant_id: String,
    task: String,
    model: String,
    protocol: String,
    status_class: String,
    cache_status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TokLabels {
    tenant_id: String,
    task: String,
    model: String,
    tok_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DurLabels {
    task: String,
    model: String,
    protocol: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct LeBound(u64);

impl LeBound {
    fn from_label(raw: &str) -> Option<Self> {
        let v = match raw {
            "+Inf" | "Inf" => f64::INFINITY,
            other => other.parse::<f64>().ok()?,
        };
        if v.is_nan() || v < 0.0 {
            return None;
        }
        Some(Self(v.to_bits()))
    }

    fn as_f64(self) -> f64 {
        f64::from_bits(self.0)
    }
}

#[derive(Debug, Clone, Default)]
struct GwTargetSnap {
    at_ms: u64,
    requests: BTreeMap<ReqLabels, f64>,
    tokens: BTreeMap<TokLabels, f64>,
    guardrail: BTreeMap<(String, String), f64>,
    quota: BTreeMap<(String, String), f64>,
    fallbacks: BTreeMap<(String, String), f64>,
    dur_buckets: BTreeMap<(DurLabels, LeBound), f64>,
    ttft_buckets: BTreeMap<(String, LeBound), f64>,
    inflight_streams: u64,
}

impl GwTargetSnap {
    fn from_lines(at_ms: u64, lines: &[PromLine]) -> Self {
        let mut snap = Self {
            at_ms,
            ..Self::default()
        };
        for l in lines {
            let get = |k: &str| l.labels.get(k).cloned().unwrap_or_default();
            match l.name.as_str() {
                "nopsy_requests_total" => {
                    let key = ReqLabels {
                        tenant_id: get("tenant_id"),
                        task: get("task"),
                        model: get("model"),
                        protocol: get("protocol"),
                        status_class: get("status_class"),
                        cache_status: get("cache_status"),
                    };
                    *snap.requests.entry(key).or_default() += l.value;
                }
                "nopsy_tokens_total" => {
                    let key = TokLabels {
                        tenant_id: get("tenant_id"),
                        task: get("task"),
                        model: get("model"),
                        tok_type: get("type"),
                    };
                    *snap.tokens.entry(key).or_default() += l.value;
                }
                "nopsy_guardrail_actions_total" => {
                    *snap.guardrail.entry((get("stage"), get("action"))).or_default() += l.value;
                }
                "nopsy_quota_rejections_total" => {
                    *snap.quota.entry((get("tenant_id"), get("reason"))).or_default() += l.value;
                }
                "nopsy_model_fallbacks_total" => {
                    *snap.fallbacks.entry((get("from_model"), get("to_model"))).or_default() += l.value;
                }
                "nopsy_request_duration_seconds_bucket" => {
                    if let Some(le) = l.labels.get("le").and_then(|s| LeBound::from_label(s)) {
                        let key = DurLabels {
                            task: get("task"),
                            model: get("model"),
                            protocol: get("protocol"),
                        };
                        *snap.dur_buckets.entry((key, le)).or_default() += l.value;
                    }
                }
                "nopsy_ttft_seconds_bucket" => {
                    if let Some(le) = l.labels.get("le").and_then(|s| LeBound::from_label(s)) {
                        *snap.ttft_buckets.entry((get("model"), le)).or_default() += l.value;
                    }
                }
                "nopsy_inflight_streams" => {
                    snap.inflight_streams = snap.inflight_streams.saturating_add(l.value.max(0.0) as u64);
                }
                _ => {}
            }
        }
        snap
    }

    fn has_counter_reset(&self, prev: &Self) -> bool {
        fn map_decreased<K: Ord>(curr: &BTreeMap<K, f64>, prev: &BTreeMap<K, f64>) -> bool {
            prev.iter().any(|(k, &pv)| {
                if pv <= 0.0 {
                    return false;
                }
                curr.get(k).copied().unwrap_or(0.0) + 1e-9 < pv
            })
        }
        map_decreased(&self.requests, &prev.requests)
            || map_decreased(&self.tokens, &prev.tokens)
            || map_decreased(&self.guardrail, &prev.guardrail)
            || map_decreased(&self.quota, &prev.quota)
            || map_decreased(&self.fallbacks, &prev.fallbacks)
            || map_decreased(&self.dur_buckets, &prev.dur_buckets)
            || map_decreased(&self.ttft_buckets, &prev.ttft_buckets)
    }
}

#[derive(Default, Clone)]
struct GroupAcc {
    rps: f64,
    err_rps: f64,
    hit_rps: f64,
    tok_rps: f64,
    dur_buckets: BTreeMap<LeBound, f64>,
    ttft_buckets: BTreeMap<LeBound, f64>,
}

impl GroupAcc {
    fn to_metrics(&self) -> GatewayGroupMetrics {
        GatewayGroupMetrics {
            rps: round6(self.rps),
            tokens_per_sec: round6(self.tok_rps),
            error_ratio: if self.rps > 0.0 {
                round6((self.err_rps / self.rps).clamp(0.0, 1.0))
            } else {
                0.0
            },
            cache_hit_ratio: if self.rps > 0.0 {
                round6((self.hit_rps / self.rps).clamp(0.0, 1.0))
            } else {
                0.0
            },
            duration_p50_ms: histogram_quantile_ms(0.50, &self.dur_buckets),
            duration_p95_ms: histogram_quantile_ms(0.95, &self.dur_buckets),
            ttft_p50_ms: histogram_quantile_ms(0.50, &self.ttft_buckets),
            ttft_p95_ms: histogram_quantile_ms(0.95, &self.ttft_buckets),
        }
    }
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn histogram_quantile_ms(q: f64, buckets: &BTreeMap<LeBound, f64>) -> Option<f64> {
    if buckets.is_empty() {
        return None;
    }
    let mut finite: Vec<(f64, f64)> = Vec::new();
    let mut inf_total: Option<f64> = None;
    let mut max_cum = 0.0_f64;
    for (le, &raw_cum) in buckets {
        let bound = le.as_f64();
        let cum = raw_cum.max(max_cum);
        max_cum = cum;
        if bound.is_infinite() {
            inf_total = Some(cum);
        } else {
            finite.push((bound, cum));
        }
    }
    if finite.is_empty() {
        return None;
    }
    let total = inf_total.unwrap_or_else(|| finite.last().map(|x| x.1).unwrap_or(0.0));
    if total <= 0.0 {
        return None;
    }
    let rank = q * total;
    for (idx, &(upper, cum)) in finite.iter().enumerate() {
        if cum >= rank {
            let lower = if idx == 0 { 0.0 } else { finite[idx - 1].0 };
            let prev_cum = if idx == 0 { 0.0 } else { finite[idx - 1].1 };
            let count = cum - prev_cum;
            let sec = if count <= 0.0 {
                upper
            } else {
                lower + (upper - lower) * ((rank - prev_cum) / count)
            };
            return Some(round6(sec * 1000.0));
        }
    }
    Some(round6(finite.last()?.0 * 1000.0))
}

#[derive(Debug, Clone)]
struct StoredGatewayPoint {
    scraped_at_unix_ms: u64,
    window_secs: f64,
    partial: bool,
    rps: f64,
    tokens_per_sec: f64,
    inflight_streams: u64,
    status_ratios: BTreeMap<String, f64>,
    cache_ratios: BTreeMap<String, f64>,
    cache_hit_ratio: f64,
    duration_p50_ms: Option<f64>,
    duration_p95_ms: Option<f64>,
    ttft_p50_ms: Option<f64>,
    ttft_p95_ms: Option<f64>,
    guardrail_ratios: BTreeMap<String, f64>,
    quota_rejection_rps: f64,
    quota_rejection_ratios: BTreeMap<String, f64>,
    fallback_rps: f64,
    fallback_ratio: f64,
    by_model: BTreeMap<String, GatewayGroupMetrics>,
    by_tenant: BTreeMap<String, GatewayGroupMetrics>,
    by_task: BTreeMap<String, GatewayGroupMetrics>,
}

impl StoredGatewayPoint {
    fn to_view(&self, group_by: Option<GatewayGroupKey>) -> GatewaySampleView {
        let groups = match group_by {
            Some(GatewayGroupKey::Model) => self.by_model.clone(),
            Some(GatewayGroupKey::TenantId) => self.by_tenant.clone(),
            Some(GatewayGroupKey::Task) => self.by_task.clone(),
            None => BTreeMap::new(),
        };
        GatewaySampleView {
            scraped_at_unix_ms: self.scraped_at_unix_ms,
            window_secs: self.window_secs,
            partial: self.partial,
            rps: self.rps,
            tokens_per_sec: self.tokens_per_sec,
            inflight_streams: self.inflight_streams,
            status_ratios: self.status_ratios.clone(),
            cache_ratios: self.cache_ratios.clone(),
            cache_hit_ratio: self.cache_hit_ratio,
            duration_p50_ms: self.duration_p50_ms,
            duration_p95_ms: self.duration_p95_ms,
            ttft_p50_ms: self.ttft_p50_ms,
            ttft_p95_ms: self.ttft_p95_ms,
            guardrail_ratios: self.guardrail_ratios.clone(),
            quota_rejection_rps: self.quota_rejection_rps,
            quota_rejection_ratios: self.quota_rejection_ratios.clone(),
            fallback_rps: self.fallback_rps,
            fallback_ratio: self.fallback_ratio,
            groups,
        }
    }
}

fn is_cache_hit(status: &str) -> bool {
    status.starts_with("HIT")
}

fn is_error_status(status_class: &str) -> bool {
    status_class == "4xx" || status_class == "5xx"
}

// --- Telemetry & Operator Parsers ---

fn build_npu_point(now_ms: u64, window_secs: f64, targets: &[ScrapeTargetResult]) -> Option<NpuSamplePoint> {
    if targets.is_empty() {
        return None;
    }
    let mut partial = false;
    #[derive(Default)]
    struct DevAcc {
        utilization: f64,
        temperature_c: f64,
        power_w: f64,
        memory_used_bytes: u64,
        memory_total_bytes: u64,
        up: bool,
    }
    #[derive(Default)]
    struct EpAcc {
        queue_waiting: u64,
        kv_cache_usage_percent: f64,
        routing_state: String,
    }
    let mut devs: BTreeMap<(String, String, String, String), DevAcc> = BTreeMap::new();
    let mut eps: BTreeMap<(String, String), EpAcc> = BTreeMap::new();

    for t in targets {
        let Ok(body) = &t.body else {
            partial = true;
            continue;
        };
        for l in parse_prom_text(body) {
            let get = |k: &str| l.labels.get(k).cloned().unwrap_or_default();
            if l.name.starts_with("rbln_npu_") {
                let key = (get("endpoint_id"), get("model"), get("device"), get("uuid"));
                let entry = devs.entry(key).or_default();
                match l.name.as_str() {
                    "rbln_npu_utilization" => entry.utilization = l.value,
                    "rbln_npu_temperature_celsius" => entry.temperature_c = l.value,
                    "rbln_npu_power_watts" => entry.power_w = l.value,
                    "rbln_npu_memory_used_bytes" => entry.memory_used_bytes = l.value.max(0.0) as u64,
                    "rbln_npu_memory_total_bytes" => entry.memory_total_bytes = l.value.max(0.0) as u64,
                    "rbln_npu_up" => entry.up = l.value >= 0.5,
                    _ => {}
                }
            } else if l.name.starts_with("nopsy_endpoint_") {
                let key = (get("endpoint_id"), get("model"));
                let entry = eps.entry(key).or_default();
                match l.name.as_str() {
                    "nopsy_endpoint_queue_waiting" => entry.queue_waiting = l.value.max(0.0) as u64,
                    "nopsy_endpoint_kv_cache_usage_percent" => entry.kv_cache_usage_percent = l.value,
                    "nopsy_endpoint_routing_state" if l.value >= 0.5 => {
                        entry.routing_state = get("state");
                    }
                    _ => {}
                }
            }
        }
    }

    let devices = devs
        .into_iter()
        .map(|((endpoint_id, model, device, uuid), d)| NpuDeviceMetric {
            endpoint_id,
            model,
            device,
            uuid,
            utilization: d.utilization,
            temperature_c: d.temperature_c,
            power_w: d.power_w,
            memory_used_bytes: d.memory_used_bytes,
            memory_total_bytes: d.memory_total_bytes,
            up: d.up,
        })
        .collect();
    let endpoints = eps
        .into_iter()
        .map(|((endpoint_id, model), e)| NpuEndpointMetric {
            endpoint_id,
            model,
            queue_waiting: e.queue_waiting,
            kv_cache_usage_percent: e.kv_cache_usage_percent,
            routing_state: if e.routing_state.is_empty() {
                "UNKNOWN".into()
            } else {
                e.routing_state
            },
        })
        .collect();

    Some(NpuSamplePoint {
        scraped_at_unix_ms: now_ms,
        window_secs,
        partial,
        devices,
        endpoints,
    })
}

fn build_placement_point(
    now_ms: u64,
    window_secs: f64,
    targets: &[ScrapeTargetResult],
) -> Option<PlacementSamplePoint> {
    if targets.is_empty() {
        return None;
    }
    let mut partial = false;
    #[derive(Default)]
    struct ModAcc {
        group_size: u32,
        replicas: u32,
        spans_cards: bool,
        moving: bool,
        failed_group_sizes: u32,
        kv_cache_usage_percent: f64,
        ttft_p95_ms: f64,
        itl_p95_ms: f64,
        preemptions: f64,
        verdict: String,
        allocation_mismatch: bool,
        defrag_moves_planned: u32,
    }
    let mut models: BTreeMap<(String, String), ModAcc> = BTreeMap::new();
    let mut nodes: BTreeMap<(String, String), u32> = BTreeMap::new();
    let mut products: BTreeMap<String, (u32, u32)> = BTreeMap::new();

    for t in targets {
        let Ok(body) = &t.body else {
            partial = true;
            continue;
        };
        for l in parse_prom_text(body) {
            let get = |k: &str| l.labels.get(k).cloned().unwrap_or_default();
            match l.name.as_str() {
                "nopsy_placement_free_devices" => {
                    nodes.insert((get("node"), get("product")), l.value.max(0.0) as u32);
                }
                "nopsy_placement_stranded_devices" => {
                    products.entry(get("product")).or_default().0 = l.value.max(0.0) as u32;
                }
                "nopsy_placement_whole_free_cards" => {
                    products.entry(get("product")).or_default().1 = l.value.max(0.0) as u32;
                }
                name if name.starts_with("nopsy_placement_") => {
                    let m = models.entry((get("namespace"), get("model"))).or_default();
                    match name {
                        "nopsy_placement_group_size" => m.group_size = l.value.max(0.0) as u32,
                        "nopsy_placement_replicas" => m.replicas = l.value.max(0.0) as u32,
                        "nopsy_placement_spans_cards" => m.spans_cards = l.value >= 0.5,
                        "nopsy_placement_moving" => m.moving = l.value >= 0.5,
                        "nopsy_placement_failed_group_sizes" => m.failed_group_sizes = l.value.max(0.0) as u32,
                        "nopsy_placement_kv_cache_usage_percent" => m.kv_cache_usage_percent = l.value,
                        "nopsy_placement_ttft_p95_ms" => m.ttft_p95_ms = l.value,
                        "nopsy_placement_itl_p95_ms" => m.itl_p95_ms = l.value,
                        "nopsy_placement_preemptions" => m.preemptions = l.value,
                        "nopsy_placement_verdict" if l.value >= 0.5 => {
                            m.verdict = get("verdict");
                        }
                        "nopsy_placement_allocation_mismatch" => m.allocation_mismatch = l.value >= 0.5,
                        "nopsy_placement_defrag_moves_planned" => m.defrag_moves_planned = l.value.max(0.0) as u32,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    Some(PlacementSamplePoint {
        scraped_at_unix_ms: now_ms,
        window_secs,
        partial,
        models: models
            .into_iter()
            .map(|((namespace, model), m)| PlacementModelMetric {
                namespace,
                model,
                group_size: m.group_size,
                replicas: m.replicas,
                spans_cards: m.spans_cards,
                moving: m.moving,
                failed_group_sizes: m.failed_group_sizes,
                kv_cache_usage_percent: m.kv_cache_usage_percent,
                ttft_p95_ms: m.ttft_p95_ms,
                itl_p95_ms: m.itl_p95_ms,
                preemptions: m.preemptions,
                verdict: if m.verdict.is_empty() {
                    "Unknown".into()
                } else {
                    m.verdict
                },
                allocation_mismatch: m.allocation_mismatch,
                defrag_moves_planned: m.defrag_moves_planned,
            })
            .collect(),
        nodes: nodes
            .into_iter()
            .map(|((node, product), free_devices)| PlacementNodeMetric {
                node,
                product,
                free_devices,
            })
            .collect(),
        products: products
            .into_iter()
            .map(
                |(product, (stranded_devices, whole_free_cards))| PlacementProductMetric {
                    product,
                    stranded_devices,
                    whole_free_cards,
                },
            )
            .collect(),
    })
}

// --- MonitoringHub Ring Buffers & Pub/Sub ---

#[derive(Debug, Clone)]
struct BufferedCircuit {
    received_at_ms: u64,
    event: SequencedCircuitEvent,
}

struct HubInner {
    prev_gw: HashMap<String, GwTargetSnap>,
    gw_buf: VecDeque<StoredGatewayPoint>,
    npu_buf: VecDeque<NpuSamplePoint>,
    placement_buf: VecDeque<PlacementSamplePoint>,
    next_seq: u64,
    circuit_buf: VecDeque<BufferedCircuit>,
}

pub struct MonitoringHub {
    scraper: Arc<dyn MetricsScraper>,
    scrape_interval_secs: u64,
    retention_secs: u64,
    max_points: usize,
    max_circuit_events: usize,
    inner: Mutex<HubInner>,
    circuit_tx: broadcast::Sender<SequencedCircuitEvent>,
}

impl MonitoringHub {
    pub fn new(
        scraper: Arc<dyn MetricsScraper>,
        scrape_interval_secs: u64,
        retention_secs: u64,
        max_circuit_events: usize,
    ) -> Arc<Self> {
        let max_points = ((retention_secs / scrape_interval_secs.max(1)) as usize).max(1);
        let (circuit_tx, _) = broadcast::channel(512);
        Arc::new(Self {
            scraper,
            scrape_interval_secs: scrape_interval_secs.max(1),
            retention_secs,
            max_points,
            max_circuit_events: max_circuit_events.max(1),
            inner: Mutex::new(HubInner {
                prev_gw: HashMap::new(),
                gw_buf: VecDeque::with_capacity(max_points),
                npu_buf: VecDeque::with_capacity(max_points),
                placement_buf: VecDeque::with_capacity(max_points),
                next_seq: 1,
                circuit_buf: VecDeque::with_capacity(max_circuit_events.max(1)),
            }),
            circuit_tx,
        })
    }

    pub async fn tick_at(&self, now_ms: u64) {
        let (gw_targets, npu_targets, op_targets) = tokio::join!(
            self.scraper.scrape_gateway(),
            self.scraper.scrape_telemetry(),
            self.scraper.scrape_operator(),
        );
        let default_window = self.scrape_interval_secs as f64;
        let npu_point = build_npu_point(now_ms, default_window, &npu_targets);
        let op_point = build_placement_point(now_ms, default_window, &op_targets);

        let mut guard = self.inner.lock().unwrap();
        let retention_ms = self.retention_secs.saturating_mul(1_000);

        if !gw_targets.is_empty() {
            let gw_point = compute_gateway_point(now_ms, default_window, &gw_targets, &mut guard.prev_gw);
            guard.gw_buf.push_back(gw_point);
            evict_ring(&mut guard.gw_buf, self.max_points, now_ms, retention_ms, |p| {
                p.scraped_at_unix_ms
            });
        }
        if let Some(p) = npu_point {
            guard.npu_buf.push_back(p);
            evict_ring(&mut guard.npu_buf, self.max_points, now_ms, retention_ms, |p| {
                p.scraped_at_unix_ms
            });
        }
        if let Some(p) = op_point {
            guard.placement_buf.push_back(p);
            evict_ring(&mut guard.placement_buf, self.max_points, now_ms, retention_ms, |p| {
                p.scraped_at_unix_ms
            });
        }
        evict_ring(
            &mut guard.circuit_buf,
            self.max_circuit_events,
            now_ms,
            retention_ms,
            |c| c.received_at_ms,
        );
    }

    pub fn ingest_circuit(&self, ev: CircuitEvent, now_ms: u64) {
        let sequenced = {
            let mut guard = self.inner.lock().unwrap();
            let retention_ms = self.retention_secs.saturating_mul(1_000);
            let seq = guard.next_seq;
            guard.next_seq += 1;
            let item = SequencedCircuitEvent {
                seq,
                endpoint_id: ev.endpoint_id,
                reason: ev.reason,
                at_unix_ms: ev.at_unix_ms,
            };
            guard.circuit_buf.push_back(BufferedCircuit {
                received_at_ms: now_ms,
                event: item.clone(),
            });
            evict_ring(
                &mut guard.circuit_buf,
                self.max_circuit_events,
                now_ms,
                retention_ms,
                |c| c.received_at_ms,
            );
            item
        };
        let _ = self.circuit_tx.send(sequenced);
    }
}

fn evict_ring<T>(buf: &mut VecDeque<T>, max_len: usize, now_ms: u64, retention_ms: u64, ts_of: impl Fn(&T) -> u64) {
    while buf.len() > max_len {
        buf.pop_front();
    }
    while let Some(front) = buf.front() {
        if ts_of(front).saturating_add(retention_ms) < now_ms {
            buf.pop_front();
        } else {
            break;
        }
    }
}

fn compute_gateway_point(
    now_ms: u64,
    default_window_secs: f64,
    targets: &[ScrapeTargetResult],
    prev_map: &mut HashMap<String, GwTargetSnap>,
) -> StoredGatewayPoint {
    let mut partial = false;
    let mut observed_window_secs: Option<f64> = None;
    let mut inflight_streams = 0_u64;
    let mut total_acc = GroupAcc::default();
    let mut status_rps: BTreeMap<String, f64> = BTreeMap::new();
    let mut cache_rps: BTreeMap<String, f64> = BTreeMap::new();
    let mut guardrail_rps: BTreeMap<String, f64> = BTreeMap::new();
    let mut quota_rejection_rps = 0.0_f64;
    let mut quota_by_reason_rps: BTreeMap<String, f64> = BTreeMap::new();
    let mut fallback_rps = 0.0_f64;

    let mut by_model: BTreeMap<String, GroupAcc> = BTreeMap::new();
    let mut by_tenant: BTreeMap<String, GroupAcc> = BTreeMap::new();
    let mut by_task: BTreeMap<String, GroupAcc> = BTreeMap::new();

    for t in targets {
        let Ok(body) = &t.body else {
            partial = true;
            continue;
        };
        let lines = parse_prom_text(body);
        let snap = GwTargetSnap::from_lines(now_ms, &lines);
        inflight_streams = inflight_streams.saturating_add(snap.inflight_streams);

        if let Some(prev) = prev_map.get(&t.id)
            && now_ms > prev.at_ms
            && !snap.has_counter_reset(prev)
        {
            let dt_sec = (now_ms - prev.at_ms) as f64 / 1000.0;
            observed_window_secs = Some(observed_window_secs.map_or(dt_sec, |w| w.max(dt_sec)));
            for (k, &cv) in &snap.requests {
                let pv = prev.requests.get(k).copied().unwrap_or(0.0);
                let rate = (cv - pv).max(0.0) / dt_sec;
                if rate <= 0.0 {
                    continue;
                }
                total_acc.rps += rate;
                if is_error_status(&k.status_class) {
                    total_acc.err_rps += rate;
                }
                if is_cache_hit(&k.cache_status) {
                    total_acc.hit_rps += rate;
                }
                *status_rps.entry(k.status_class.clone()).or_default() += rate;
                *cache_rps.entry(k.cache_status.clone()).or_default() += rate;

                for (grp_map, key) in [
                    (&mut by_model, &k.model),
                    (&mut by_tenant, &k.tenant_id),
                    (&mut by_task, &k.task),
                ] {
                    let g = grp_map.entry(key.clone()).or_default();
                    g.rps += rate;
                    if is_error_status(&k.status_class) {
                        g.err_rps += rate;
                    }
                    if is_cache_hit(&k.cache_status) {
                        g.hit_rps += rate;
                    }
                }
            }

            for (k, &cv) in &snap.tokens {
                let pv = prev.tokens.get(k).copied().unwrap_or(0.0);
                let rate = (cv - pv).max(0.0) / dt_sec;
                if rate <= 0.0 {
                    continue;
                }
                total_acc.tok_rps += rate;
                by_model.entry(k.model.clone()).or_default().tok_rps += rate;
                by_tenant.entry(k.tenant_id.clone()).or_default().tok_rps += rate;
                by_task.entry(k.task.clone()).or_default().tok_rps += rate;
            }

            for (k, &cv) in &snap.guardrail {
                let pv = prev.guardrail.get(k).copied().unwrap_or(0.0);
                let rate = (cv - pv).max(0.0) / dt_sec;
                if rate > 0.0 {
                    *guardrail_rps.entry(k.1.clone()).or_default() += rate;
                }
            }

            for (k, &cv) in &snap.quota {
                let pv = prev.quota.get(k).copied().unwrap_or(0.0);
                let rate = (cv - pv).max(0.0) / dt_sec;
                quota_rejection_rps += rate;
                if rate > 0.0 {
                    *quota_by_reason_rps.entry(k.1.clone()).or_default() += rate;
                }
            }

            for (k, &cv) in &snap.fallbacks {
                let pv = prev.fallbacks.get(k).copied().unwrap_or(0.0);
                fallback_rps += (cv - pv).max(0.0) / dt_sec;
            }

            for ((k, le), &cv) in &snap.dur_buckets {
                let pv = prev.dur_buckets.get(&(k.clone(), *le)).copied().unwrap_or(0.0);
                let rate = (cv - pv).max(0.0) / dt_sec;
                *total_acc.dur_buckets.entry(*le).or_default() += rate;
                *by_model
                    .entry(k.model.clone())
                    .or_default()
                    .dur_buckets
                    .entry(*le)
                    .or_default() += rate;
                *by_task
                    .entry(k.task.clone())
                    .or_default()
                    .dur_buckets
                    .entry(*le)
                    .or_default() += rate;
            }

            for ((model, le), &cv) in &snap.ttft_buckets {
                let pv = prev.ttft_buckets.get(&(model.clone(), *le)).copied().unwrap_or(0.0);
                let rate = (cv - pv).max(0.0) / dt_sec;
                *total_acc.ttft_buckets.entry(*le).or_default() += rate;
                *by_model
                    .entry(model.clone())
                    .or_default()
                    .ttft_buckets
                    .entry(*le)
                    .or_default() += rate;
            }
        }
        prev_map.insert(t.id.clone(), snap);
    }

    let status_ratios = if total_acc.rps > 0.0 {
        status_rps
            .into_iter()
            .map(|(k, r)| (k, round6((r / total_acc.rps).clamp(0.0, 1.0))))
            .collect()
    } else {
        BTreeMap::new()
    };
    let cache_ratios = if total_acc.rps > 0.0 {
        cache_rps
            .into_iter()
            .map(|(k, r)| (k, round6((r / total_acc.rps).clamp(0.0, 1.0))))
            .collect()
    } else {
        BTreeMap::new()
    };
    let guardrail_sum: f64 = guardrail_rps.values().sum();
    let guardrail_ratios = if guardrail_sum > 0.0 {
        guardrail_rps
            .into_iter()
            .map(|(k, r)| (k, round6((r / guardrail_sum).clamp(0.0, 1.0))))
            .collect()
    } else {
        BTreeMap::new()
    };
    let quota_rejection_ratios = if quota_rejection_rps > 0.0 {
        quota_by_reason_rps
            .into_iter()
            .map(|(k, r)| (k, round6((r / quota_rejection_rps).clamp(0.0, 1.0))))
            .collect()
    } else {
        BTreeMap::new()
    };
    let fallback_ratio = if total_acc.rps > 0.0 {
        round6((fallback_rps / total_acc.rps).clamp(0.0, 1.0))
    } else {
        0.0
    };
    let tot = total_acc.to_metrics();

    StoredGatewayPoint {
        scraped_at_unix_ms: now_ms,
        window_secs: round6(observed_window_secs.unwrap_or(default_window_secs)),
        partial,
        rps: tot.rps,
        tokens_per_sec: tot.tokens_per_sec,
        inflight_streams,
        status_ratios,
        cache_ratios,
        cache_hit_ratio: tot.cache_hit_ratio,
        duration_p50_ms: tot.duration_p50_ms,
        duration_p95_ms: tot.duration_p95_ms,
        ttft_p50_ms: tot.ttft_p50_ms,
        ttft_p95_ms: tot.ttft_p95_ms,
        guardrail_ratios,
        quota_rejection_rps: round6(quota_rejection_rps),
        quota_rejection_ratios,
        fallback_rps: round6(fallback_rps),
        fallback_ratio,
        by_model: by_model.into_iter().map(|(k, v)| (k, v.to_metrics())).collect(),
        by_tenant: by_tenant.into_iter().map(|(k, v)| (k, v.to_metrics())).collect(),
        by_task: by_task.into_iter().map(|(k, v)| (k, v.to_metrics())).collect(),
    }
}

pub fn spawn_background(
    hub: Arc<MonitoringHub>,
    valkey: Arc<dyn crate::valkey::AdminValkey>,
    clock: crate::state::Clock,
    interval: Duration,
) -> Vec<tokio::task::JoinHandle<()>> {
    let scrape_hub = hub.clone();
    let scrape_clock = clock.clone();
    let scrape_handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        loop {
            ticker.tick().await;
            scrape_hub.tick_at((scrape_clock)()).await;
        }
    });

    let circuit_hub = hub;
    let circuit_clock = clock;
    let circuit_handle = tokio::spawn(async move {
        loop {
            match valkey.subscribe_circuit().await {
                Ok(mut stream) => {
                    while let Some(ev) = stream.next().await {
                        circuit_hub.ingest_circuit(ev, (circuit_clock)());
                    }
                }
                Err(e) => {
                    tracing::warn!("circuit pubsub subscribe failed: {e}");
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });

    vec![scrape_handle, circuit_handle]
}

// --- HTTP & SSE Handlers ---

#[utoipa::path(
    get,
    path = "/api/admin/v1/monitoring/gateway",
    params(GatewayMonitoringQuery),
    responses(
        (status = 200, description = "Gateway monitoring ring buffer", body = GatewayMonitoringResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope)
    )
)]
pub async fn get_gateway_monitoring(
    State(state): State<AdminState>,
    Query(q): Query<GatewayMonitoringQuery>,
) -> Result<Json<GatewayMonitoringResponse>, AdminError> {
    let now_ms = (state.clock)();
    let retention_ms = state.monitoring.retention_secs.saturating_mul(1_000);
    let series = {
        let guard = state.monitoring.inner.lock().unwrap();
        guard
            .gw_buf
            .iter()
            .filter(|p| p.scraped_at_unix_ms.saturating_add(retention_ms) >= now_ms)
            .filter(|p| q.since_unix_ms.is_none_or(|s| p.scraped_at_unix_ms > s))
            .map(|p| p.to_view(q.group_by))
            .collect()
    };
    Ok(Json(GatewayMonitoringResponse {
        retention_secs: state.monitoring.retention_secs,
        scrape_interval_secs: state.monitoring.scrape_interval_secs,
        series,
    }))
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/monitoring/npu",
    params(SinceQuery),
    responses(
        (status = 200, description = "NPU telemetry ring buffer", body = NpuMonitoringResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope)
    )
)]
pub async fn get_npu_monitoring(
    State(state): State<AdminState>,
    Query(q): Query<SinceQuery>,
) -> Result<Json<NpuMonitoringResponse>, AdminError> {
    let now_ms = (state.clock)();
    let retention_ms = state.monitoring.retention_secs.saturating_mul(1_000);
    let series = {
        let guard = state.monitoring.inner.lock().unwrap();
        guard
            .npu_buf
            .iter()
            .filter(|p| p.scraped_at_unix_ms.saturating_add(retention_ms) >= now_ms)
            .filter(|p| q.since_unix_ms.is_none_or(|s| p.scraped_at_unix_ms > s))
            .cloned()
            .collect()
    };
    Ok(Json(NpuMonitoringResponse {
        retention_secs: state.monitoring.retention_secs,
        scrape_interval_secs: state.monitoring.scrape_interval_secs,
        series,
    }))
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/monitoring/placement",
    params(SinceQuery),
    responses(
        (status = 200, description = "Placement monitoring ring buffer", body = PlacementMonitoringResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope)
    )
)]
pub async fn get_placement_monitoring(
    State(state): State<AdminState>,
    Query(q): Query<SinceQuery>,
) -> Result<Json<PlacementMonitoringResponse>, AdminError> {
    let now_ms = (state.clock)();
    let retention_ms = state.monitoring.retention_secs.saturating_mul(1_000);
    let series = {
        let guard = state.monitoring.inner.lock().unwrap();
        guard
            .placement_buf
            .iter()
            .filter(|p| p.scraped_at_unix_ms.saturating_add(retention_ms) >= now_ms)
            .filter(|p| q.since_unix_ms.is_none_or(|s| p.scraped_at_unix_ms > s))
            .cloned()
            .collect()
    };
    Ok(Json(PlacementMonitoringResponse {
        retention_secs: state.monitoring.retention_secs,
        scrape_interval_secs: state.monitoring.scrape_interval_secs,
        series,
    }))
}

#[utoipa::path(
    get,
    path = "/api/admin/v1/events/circuit",
    params(CircuitStreamQuery),
    responses(
        (status = 200, description = "SSE stream of circuit events (Last-Event-ID replay + live)", content_type = "text/event-stream"),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorEnvelope)
    )
)]
pub async fn stream_circuit_events(
    State(state): State<AdminState>,
    headers: HeaderMap,
    Query(q): Query<CircuitStreamQuery>,
) -> Result<Response, AdminError> {
    let after_seq = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .or(q.since_seq);

    let now_ms = (state.clock)();
    let retention_ms = state.monitoring.retention_secs.saturating_mul(1_000);

    // 브로드캐스트 구독과 버퍼 스냅샷을 동일 락 구간에서 획득해 중간 유실을 방지한다.
    let (replay, rx) = {
        let guard = state.monitoring.inner.lock().unwrap();
        let rx = state.monitoring.circuit_tx.subscribe();
        let replay: Vec<SequencedCircuitEvent> = guard
            .circuit_buf
            .iter()
            .filter(|c| c.received_at_ms.saturating_add(retention_ms) >= now_ms)
            .filter(|c| after_seq.is_none_or(|s| c.event.seq > s))
            .map(|c| c.event.clone())
            .collect();
        (replay, rx)
    };

    let high_water = replay.last().map(|e| e.seq).or(after_seq).unwrap_or(0);

    let to_sse = |item: SequencedCircuitEvent| -> Result<Event, Infallible> {
        let data = serde_json::to_string(&item).unwrap_or_else(|_| "{}".into());
        Ok(Event::default().id(item.seq.to_string()).event("circuit").data(data))
    };

    let replay_stream = futures::stream::iter(replay.into_iter().map(to_sse));
    let live_stream = futures::stream::unfold((rx, high_water), move |(mut rx, mut hw)| async move {
        loop {
            match rx.recv().await {
                Ok(item) if item.seq > hw => {
                    hw = item.seq;
                    return Some((to_sse(item), (rx, hw)));
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

    Ok(Sse::new(replay_stream.chain(live_stream).boxed())
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
        .into_response())
}
