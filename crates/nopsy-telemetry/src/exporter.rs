//! Prometheus 게이지와 `/metrics` 라우터.

use std::sync::Arc;

use axum::{Router, extract::State, http::header, response::IntoResponse, routing::get};
use nopsy_common::{NpuEndpointHealthSnapshot, RoutingState};
use prometheus::{Encoder, GaugeVec, Registry, TextEncoder};

pub struct Exporter {
    registry: Registry,
    utilization: GaugeVec,
    temperature: GaugeVec,
    power: GaugeVec,
    mem_used: GaugeVec,
    mem_total: GaugeVec,
    device_health: GaugeVec,
    queue: GaugeVec,
    kv: GaugeVec,
    routing_state: GaugeVec,
}

fn gauge(reg: &Registry, name: &str, help: &str, labels: &[&str]) -> GaugeVec {
    let g = GaugeVec::new(prometheus::Opts::new(name, help), labels).expect("gauge");
    reg.register(Box::new(g.clone())).expect("register");
    g
}

const DEV: [&str; 4] = ["endpoint_id", "model", "device", "uuid"];
const EP: [&str; 2] = ["endpoint_id", "model"];

impl Exporter {
    pub fn new() -> Self {
        let r = Registry::new();
        Self {
            utilization: gauge(&r, "rbln_npu_utilization", "NPU utilization (%)", &DEV),
            temperature: gauge(&r, "rbln_npu_temperature_celsius", "NPU temperature", &DEV),
            power: gauge(&r, "rbln_npu_power_watts", "NPU power", &DEV),
            mem_used: gauge(&r, "rbln_npu_memory_used_bytes", "NPU memory used", &DEV),
            mem_total: gauge(&r, "rbln_npu_memory_total_bytes", "NPU memory total", &DEV),
            device_health: gauge(&r, "rbln_npu_up", "1 unless device is fault/not_found", &DEV),
            queue: gauge(&r, "nopsy_endpoint_queue_waiting", "vLLM waiting requests", &EP),
            kv: gauge(&r, "nopsy_endpoint_kv_cache_usage_percent", "vLLM KV cache usage", &EP),
            routing_state: gauge(
                &r,
                "nopsy_endpoint_routing_state",
                "1 for the current routing state",
                &["endpoint_id", "model", "state"],
            ),
            registry: r,
        }
    }

    /// 사라진 엔드포인트 시계열이 남지 않도록 전체를 갈아끼운다.
    pub fn update(&self, snaps: &[NpuEndpointHealthSnapshot]) {
        for g in [
            &self.utilization,
            &self.temperature,
            &self.power,
            &self.mem_used,
            &self.mem_total,
            &self.device_health,
            &self.queue,
            &self.kv,
            &self.routing_state,
        ] {
            g.reset();
        }
        for s in snaps {
            let ep = [s.endpoint_id.as_str(), s.model_name.as_str()];
            self.queue.with_label_values(&ep).set(s.vllm_queue_waiting as f64);
            self.kv.with_label_values(&ep).set(s.vllm_kv_cache_usage_pct as f64);
            for (state, name) in [
                (RoutingState::Healthy, "HEALTHY"),
                (RoutingState::Degraded, "DEGRADED"),
                (RoutingState::CircuitOpen, "CIRCUIT_OPEN"),
            ] {
                let v = if s.routing_state == state { 1.0 } else { 0.0 };
                self.routing_state.with_label_values(&[ep[0], ep[1], name]).set(v);
            }
            for d in &s.allocated_devices {
                let l = [ep[0], ep[1], d.name.as_str(), d.uuid.as_str()];
                self.utilization.with_label_values(&l).set(d.utilization_pct as f64);
                self.temperature.with_label_values(&l).set(d.temperature_c as f64);
                self.power.with_label_values(&l).set(d.power_watt as f64);
                self.mem_used.with_label_values(&l).set(d.memory_used_bytes as f64);
                self.mem_total.with_label_values(&l).set(d.memory_total_bytes as f64);
                let up = !matches!(
                    d.status,
                    nopsy_common::DeviceStatus::Fault | nopsy_common::DeviceStatus::NotFound
                );
                self.device_health.with_label_values(&l).set(if up { 1.0 } else { 0.0 });
            }
        }
    }

    pub fn render(&self) -> String {
        let mut buf = Vec::new();
        TextEncoder::new()
            .encode(&self.registry.gather(), &mut buf)
            .expect("encode");
        String::from_utf8(buf).unwrap_or_default()
    }

    pub fn router(self: Arc<Self>) -> Router {
        async fn handler(State(e): State<Arc<Exporter>>) -> impl IntoResponse {
            ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], e.render())
        }
        Router::new().route("/metrics", get(handler)).with_state(self)
    }
}

impl Default for Exporter {
    fn default() -> Self {
        Self::new()
    }
}
