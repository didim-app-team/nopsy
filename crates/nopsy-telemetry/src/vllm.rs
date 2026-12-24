//! vLLM Prometheus `/metrics` 파서와 조회기.

use std::time::Duration;

use async_trait::async_trait;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VllmStats {
    pub queue_waiting: u32,
    /// 0..100 (%).
    pub kv_cache_usage_pct: f32,
}

fn sample_value(line: &str, name: &str) -> Option<f64> {
    let rest = line.strip_prefix(name)?;
    // `name{labels} value` 또는 `name value`; 접두사만 같은 다른 메트릭(`_total` 등)은 제외한다.
    if !(rest.starts_with('{') || rest.starts_with(' ')) {
        return None;
    }
    line.rsplit_once(' ')?.1.parse().ok()
}

pub fn parse_vllm_metrics(text: &str) -> VllmStats {
    let mut stats = VllmStats::default();
    let mut waiting = 0.0;
    let mut kv: Option<f64> = None;
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        if let Some(v) = sample_value(line, "vllm:num_requests_waiting") {
            waiting += v;
        }
        // 최신 이름 우선, 구버전 이름은 폴백. 값은 0..1 비율이다.
        for name in ["vllm:kv_cache_usage_perc", "vllm:gpu_cache_usage_perc"] {
            if let Some(v) = sample_value(line, name) {
                kv = Some(kv.map_or(v, |old| old.max(v)));
            }
        }
    }
    stats.queue_waiting = waiting.max(0.0) as u32;
    stats.kv_cache_usage_pct = (kv.unwrap_or(0.0) * 100.0) as f32;
    stats
}

#[async_trait]
pub trait VllmSource: Send + Sync {
    async fn fetch(&self, base_url: &str) -> anyhow::Result<VllmStats>;
}

pub struct HttpVllmSource {
    http: reqwest::Client,
}

impl HttpVllmSource {
    pub fn new() -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .expect("reqwest client"),
        }
    }
}

impl Default for HttpVllmSource {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl VllmSource for HttpVllmSource {
    async fn fetch(&self, base_url: &str) -> anyhow::Result<VllmStats> {
        let body = self
            .http
            .get(format!("{}/metrics", base_url.trim_end_matches('/')))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        Ok(parse_vllm_metrics(&body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_queue_and_kv_usage() {
        let text = "\
# HELP vllm:num_requests_waiting Number of requests waiting
# TYPE vllm:num_requests_waiting gauge
vllm:num_requests_waiting{engine=\"0\",model_name=\"m\"} 7.0
vllm:num_requests_waiting_by_reason{engine=\"0\"} 99.0
vllm:kv_cache_usage_perc{engine=\"0\",model_name=\"m\"} 0.542
vllm:num_requests_running{engine=\"0\"} 3.0
";
        let s = parse_vllm_metrics(text);
        assert_eq!(s.queue_waiting, 7);
        assert!((s.kv_cache_usage_pct - 54.2).abs() < 0.01);
    }

    #[test]
    fn falls_back_to_legacy_name_and_defaults_to_zero() {
        let s = parse_vllm_metrics("vllm:gpu_cache_usage_perc 0.9\n");
        assert!((s.kv_cache_usage_pct - 90.0).abs() < 0.01);
        assert_eq!(parse_vllm_metrics(""), VllmStats::default());
    }
}
