//! Prometheus 메트릭 (ARCHITECTURE.md §3.8). `key_id`·`request_id`는 라벨로 쓰지 않는다.

use crate::audit::{AuditCtx, Finish};
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse;
use axum::routing::get;
use nopsy_common::Usage;
use prometheus::{
    Encoder, HistogramOpts, HistogramVec, IntCounterVec, IntGaugeVec, Opts, Registry, TextEncoder, exponential_buckets,
};

pub struct Metrics {
    registry: Registry,
    requests: IntCounterVec,
    tokens: IntCounterVec,
    duration: HistogramVec,
    ttft: HistogramVec,
    guardrail: IntCounterVec,
    quota_rejections: IntCounterVec,
    fallbacks: IntCounterVec,
    inflight: IntGaugeVec,
}

fn counter(r: &Registry, name: &str, help: &str, labels: &[&str]) -> IntCounterVec {
    let c = IntCounterVec::new(Opts::new(name, help), labels).unwrap();
    r.register(Box::new(c.clone())).unwrap();
    c
}

fn histogram(r: &Registry, name: &str, help: &str, labels: &[&str]) -> HistogramVec {
    let opts = HistogramOpts::new(name, help).buckets(exponential_buckets(0.01, 2.0, 14).unwrap());
    let h = HistogramVec::new(opts, labels).unwrap();
    r.register(Box::new(h.clone())).unwrap();
    h
}

pub fn status_class(status: u16) -> &'static str {
    match status {
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        _ => "5xx",
    }
}

impl Metrics {
    pub fn new() -> Arc<Self> {
        let r = Registry::new();
        let inflight = IntGaugeVec::new(
            Opts::new("nopsy_inflight_streams", "in-flight requests"),
            &["tenant_id"],
        )
        .unwrap();
        r.register(Box::new(inflight.clone())).unwrap();
        Arc::new(Self {
            requests: counter(
                &r,
                "nopsy_requests_total",
                "requests",
                &["tenant_id", "task", "model", "protocol", "status_class", "cache_status"],
            ),
            tokens: counter(
                &r,
                "nopsy_tokens_total",
                "tokens",
                &["tenant_id", "task", "model", "type"],
            ),
            duration: histogram(
                &r,
                "nopsy_request_duration_seconds",
                "request duration",
                &["task", "model", "protocol"],
            ),
            ttft: histogram(&r, "nopsy_ttft_seconds", "time to first byte of stream", &["model"]),
            guardrail: counter(
                &r,
                "nopsy_guardrail_actions_total",
                "guardrail actions",
                &["stage", "action"],
            ),
            quota_rejections: counter(
                &r,
                "nopsy_quota_rejections_total",
                "quota rejections",
                &["tenant_id", "reason"],
            ),
            fallbacks: counter(
                &r,
                "nopsy_model_fallbacks_total",
                "model fallbacks",
                &["from_model", "to_model"],
            ),
            inflight,
            registry: r,
        })
    }

    pub fn render(&self) -> String {
        let mut buf = Vec::new();
        TextEncoder::new().encode(&self.registry.gather(), &mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    pub fn guardrail_action(&self, stage: &str, action: &str) {
        self.guardrail.with_label_values(&[stage, action]).inc();
    }

    pub fn quota_rejection(&self, tenant_id: &str, reason: &str) {
        self.quota_rejections.with_label_values(&[tenant_id, reason]).inc();
    }

    pub fn model_fallback(&self, from: &str, to: &str) {
        self.fallbacks.with_label_values(&[from, to]).inc();
    }
}

/// 요청 하나의 관측 핸들. 라벨은 알게 되는 대로 채운다.
pub struct Obs {
    metrics: Arc<Metrics>,
    pub tenant_id: String,
    pub model: String,
    task: &'static str,
    protocol: &'static str,
    pub status: u16,
    pub cache_status: &'static str,
    start: Instant,
    ttft_seen: bool,
    ttft_ms: Option<u64>,
    inflight: bool,
    /// 감사 로그 초안. 요청 종료(정상·거절·끊김) 시 한 번 기록된다.
    pub audit: Option<AuditCtx>,
}

impl Obs {
    pub fn new(metrics: &Arc<Metrics>, task: &'static str, protocol: &'static str) -> Self {
        Self {
            metrics: metrics.clone(),
            tenant_id: "unknown".into(),
            model: "unknown".into(),
            task,
            protocol,
            status: 502, // 업스트림 응답 상태가 확정되기 전에 끝나면 게이트웨이 오류로 본다.
            cache_status: "MISS",
            start: Instant::now(),
            ttft_seen: false,
            ttft_ms: None,
            inflight: false,
            audit: None,
        }
    }

    /// 승인된 뒤 호출: 동시 요청 게이지를 올린다.
    pub fn admitted(&mut self) {
        self.metrics
            .inflight
            .with_label_values(&[self.tenant_id.as_str()])
            .inc();
        self.inflight = true;
    }

    /// 스트림 첫 청크 도착 시 한 번만 기록한다.
    pub fn first_chunk(&mut self) {
        if !self.ttft_seen {
            self.ttft_seen = true;
            self.ttft_ms = Some(self.start.elapsed().as_millis() as u64);
            self.metrics
                .ttft
                .with_label_values(&[self.model.as_str()])
                .observe(self.start.elapsed().as_secs_f64());
        }
    }

    /// 인가·라우팅·쿼터 단계의 거절.
    pub fn reject(self, status: u16) {
        self.record(status, None, "BYPASS");
    }

    /// 정상·업스트림 종료. 토큰은 `usage`가 있고 캐시 적중이 아닐 때만 집계한다.
    pub fn complete(self, usage: Option<Usage>, cache_hit: bool) {
        let (status, cache) = (self.status, self.cache_status);
        self.record(status, usage.filter(|_| !cache_hit), cache);
    }

    fn record(mut self, status: u16, usage: Option<Usage>, cache_status: &str) {
        let m = &self.metrics;
        let model = self.model.as_str();
        m.requests
            .with_label_values(&[
                self.tenant_id.as_str(),
                self.task,
                model,
                self.protocol,
                status_class(status),
                cache_status,
            ])
            .inc();
        m.duration
            .with_label_values(&[self.task, model, self.protocol])
            .observe(self.start.elapsed().as_secs_f64());
        if let Some(u) = usage {
            m.tokens
                .with_label_values(&[self.tenant_id.as_str(), self.task, model, "prompt"])
                .inc_by(u.prompt_tokens);
            m.tokens
                .with_label_values(&[self.tenant_id.as_str(), self.task, model, "completion"])
                .inc_by(u.completion_tokens);
        }
        if self.inflight {
            m.inflight.with_label_values(&[self.tenant_id.as_str()]).dec();
        }
        if let Some(a) = self.audit.take() {
            a.emit(Finish {
                tenant_id: &self.tenant_id,
                protocol: self.protocol,
                task: self.task,
                cache_status,
                ttft_ms: self.ttft_ms,
                total_latency_ms: self.start.elapsed().as_millis() as u64,
                usage,
            });
        }
    }
}

/// `metrics_listener` 라우터. 공개 리스너에는 붙이지 않는다.
pub fn metrics_router(metrics: Arc<Metrics>) -> Router {
    async fn scrape(State(m): State<Arc<Metrics>>) -> impl IntoResponse {
        ([(CONTENT_TYPE, "text/plain; version=0.0.4")], m.render())
    }
    Router::new().route("/metrics", get(scrape)).with_state(metrics)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_classes() {
        assert_eq!(status_class(200), "2xx");
        assert_eq!(status_class(429), "4xx");
        assert_eq!(status_class(503), "5xx");
    }

    #[test]
    fn complete_records_request_tokens_and_balances_inflight() {
        let m = Metrics::new();
        let mut o = Obs::new(&m, "chat", "openai_chat");
        o.tenant_id = "ten".into();
        o.model = "exaone".into();
        o.status = 200;
        o.admitted();
        assert!(m.render().contains("nopsy_inflight_streams{tenant_id=\"ten\"} 1"));
        o.complete(
            Some(Usage {
                prompt_tokens: 3,
                completion_tokens: 2,
            }),
            false,
        );
        let out = m.render();
        assert!(out.contains("nopsy_inflight_streams{tenant_id=\"ten\"} 0"));
        assert!(out.contains(
            "nopsy_requests_total{cache_status=\"MISS\",model=\"exaone\",protocol=\"openai_chat\",status_class=\"2xx\",task=\"chat\",tenant_id=\"ten\"} 1"
        ));
        assert!(out.contains("nopsy_tokens_total{model=\"exaone\",task=\"chat\",tenant_id=\"ten\",type=\"prompt\"} 3"));
        assert!(out.contains("type=\"completion\"} 2"));
    }

    #[test]
    fn cache_hit_does_not_count_tokens() {
        let m = Metrics::new();
        let mut o = Obs::new(&m, "chat", "openai_chat");
        o.model = "x".into();
        o.complete(
            Some(Usage {
                prompt_tokens: 9,
                completion_tokens: 9,
            }),
            true,
        );
        assert!(!m.render().contains("nopsy_tokens_total{"));
    }

    #[test]
    fn rejections_and_fallbacks_and_guardrail() {
        let m = Metrics::new();
        m.quota_rejection("ten", "rpm");
        m.model_fallback("a", "b");
        m.guardrail_action("input", "REDACTED");
        Obs::new(&m, "chat", "openai_chat").reject(401);
        let out = m.render();
        assert!(out.contains("nopsy_quota_rejections_total{reason=\"rpm\",tenant_id=\"ten\"} 1"));
        assert!(out.contains("nopsy_model_fallbacks_total{from_model=\"a\",to_model=\"b\"} 1"));
        assert!(out.contains("nopsy_guardrail_actions_total{action=\"REDACTED\",stage=\"input\"} 1"));
        assert!(out.contains("status_class=\"4xx\""));
        assert!(!out.contains("key_id"));
    }
}
