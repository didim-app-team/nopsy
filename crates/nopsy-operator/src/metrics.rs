//! `nopsy_placement_*` Prometheus 지표(M7.4·7.5). operator `/metrics`(`NOPSY_OPERATOR_METRICS_ADDR`, 기본 `0.0.0.0:9090`).

use std::sync::OnceLock;

use axum::{Router, extract::State, http::header, response::IntoResponse, routing::get};
use prometheus::{Encoder, GaugeVec, Registry, TextEncoder};

use crate::crd::PlacementStatus;
use crate::defrag::fragmentation;
use crate::inventory::Inventory;

pub const VERDICTS: [&str; 3] = ["Pass", "Warn", "Unknown"];

pub struct PlacementMetrics {
    registry: Registry,
    group_size: GaugeVec,
    replicas: GaugeVec,
    spans_cards: GaugeVec,
    moving: GaugeVec,
    attempts_failed: GaugeVec,
    kv_usage: GaugeVec,
    ttft_p95: GaugeVec,
    itl_p95: GaugeVec,
    preemptions: GaugeVec,
    verdict: GaugeVec,
    alloc_mismatch: GaugeVec,
    free_devices: GaugeVec,
    stranded: GaugeVec,
    whole_free: GaugeVec,
    defrag_moves: GaugeVec,
}

fn gv(reg: &Registry, name: &str, help: &str, labels: &[&str]) -> GaugeVec {
    let g = GaugeVec::new(prometheus::Opts::new(name, help), labels).expect("gauge");
    reg.register(Box::new(g.clone())).expect("register");
    g
}

const MODEL: [&str; 2] = ["namespace", "model"];

impl Default for PlacementMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl PlacementMetrics {
    pub fn new() -> Self {
        let r = Registry::new();
        Self {
            group_size: gv(
                &r,
                "nopsy_placement_group_size",
                "Chosen NPU group size per replica",
                &MODEL,
            ),
            replicas: gv(&r, "nopsy_placement_replicas", "Replicas the planner placed", &MODEL),
            spans_cards: gv(
                &r,
                "nopsy_placement_spans_cards",
                "1 if a replica spans several cards",
                &MODEL,
            ),
            moving: gv(
                &r,
                "nopsy_placement_moving",
                "1 while a relocation rollout is in progress",
                &MODEL,
            ),
            attempts_failed: gv(
                &r,
                "nopsy_placement_failed_group_sizes",
                "Group sizes whose warm-up failed",
                &MODEL,
            ),
            kv_usage: gv(
                &r,
                "nopsy_placement_kv_cache_usage_percent",
                "Observed KV cache usage",
                &MODEL,
            ),
            ttft_p95: gv(&r, "nopsy_placement_ttft_p95_ms", "Observed TTFT p95", &MODEL),
            itl_p95: gv(
                &r,
                "nopsy_placement_itl_p95_ms",
                "Observed inter-token latency p95",
                &MODEL,
            ),
            preemptions: gv(&r, "nopsy_placement_preemptions", "Observed KV preemptions", &MODEL),
            verdict: gv(
                &r,
                "nopsy_placement_verdict",
                "1 for the current report verdict",
                &["namespace", "model", "verdict"],
            ),
            alloc_mismatch: gv(
                &r,
                "nopsy_placement_allocation_mismatch",
                "Claims whose allocated devices differ from the plan",
                &MODEL,
            ),
            free_devices: gv(
                &r,
                "nopsy_placement_free_devices",
                "Unallocated devices",
                &["node", "product"],
            ),
            stranded: gv(
                &r,
                "nopsy_placement_stranded_devices",
                "Free devices on partially used cards",
                &["product"],
            ),
            whole_free: gv(
                &r,
                "nopsy_placement_whole_free_cards",
                "Completely free cards",
                &["product"],
            ),
            defrag_moves: gv(
                &r,
                "nopsy_placement_defrag_moves_planned",
                "Moves that would unblock a waiting model",
                &MODEL,
            ),
            registry: r,
        }
    }

    fn model_vecs(&self) -> [&GaugeVec; 12] {
        [
            &self.group_size,
            &self.replicas,
            &self.spans_cards,
            &self.moving,
            &self.attempts_failed,
            &self.kv_usage,
            &self.ttft_p95,
            &self.itl_p95,
            &self.preemptions,
            &self.verdict,
            &self.alloc_mismatch,
            &self.defrag_moves,
        ]
    }

    /// CR 하나의 지표를 갱신한다(없는 값은 시계열을 지운다).
    pub fn observe_model(&self, ns: &str, model: &str, st: &PlacementStatus, mismatches: usize) {
        self.forget_model(ns, model);
        let l = [ns, model];
        self.attempts_failed
            .with_label_values(&l)
            .set(st.failed_sizes.len() as f64);
        self.moving.with_label_values(&l).set(f64::from(u8::from(st.moving)));
        self.alloc_mismatch.with_label_values(&l).set(mismatches as f64);
        if let Some(c) = &st.selected {
            self.group_size.with_label_values(&l).set(f64::from(c.group_size));
            self.replicas.with_label_values(&l).set(f64::from(c.replicas));
            self.spans_cards
                .with_label_values(&l)
                .set(f64::from(u8::from(c.spans_cards)));
        }
        if let Some(r) = &st.report {
            if let Some(v) = r.kv_usage_pct {
                self.kv_usage.with_label_values(&l).set(v);
            }
            if let Some(v) = r.ttft_p95_ms {
                self.ttft_p95.with_label_values(&l).set(v);
            }
            if let Some(v) = r.itl_p95_ms {
                self.itl_p95.with_label_values(&l).set(v);
            }
            if let Some(v) = r.preemptions {
                self.preemptions.with_label_values(&l).set(v as f64);
            }
            for v in VERDICTS {
                self.verdict
                    .with_label_values(&[ns, model, v])
                    .set(f64::from(u8::from(r.verdict == v)));
            }
        }
    }

    pub fn set_defrag_moves(&self, ns: &str, model: &str, n: usize) {
        self.defrag_moves.with_label_values(&[ns, model]).set(n as f64);
    }

    pub fn forget_model(&self, ns: &str, model: &str) {
        for g in self.model_vecs() {
            let _ = g.remove_label_values(&[ns, model]);
        }
        for v in VERDICTS {
            let _ = self.verdict.remove_label_values(&[ns, model, v]);
        }
    }

    /// 재고 지표를 통째로 갈아끼운다.
    pub fn observe_inventory(&self, inv: &Inventory) {
        self.free_devices.reset();
        self.stranded.reset();
        self.whole_free.reset();
        let mut products: Vec<&str> = inv.nodes.iter().map(|n| n.product.as_str()).collect();
        products.sort();
        products.dedup();
        for n in &inv.nodes {
            let free: usize = n
                .cards
                .iter()
                .map(|c| c.devices.iter().filter(|d| d.owner.is_none()).count())
                .sum();
            self.free_devices
                .with_label_values(&[n.name.as_str(), n.product.as_str()])
                .set(free as f64);
        }
        for p in products {
            let (_, stranded, whole) = fragmentation(inv, p);
            self.stranded.with_label_values(&[p]).set(stranded as f64);
            self.whole_free.with_label_values(&[p]).set(whole as f64);
        }
    }

    pub fn render(&self) -> String {
        let mut buf = Vec::new();
        TextEncoder::new()
            .encode(&self.registry.gather(), &mut buf)
            .expect("encode");
        String::from_utf8(buf).expect("utf8")
    }

    pub fn router(&'static self) -> Router {
        async fn handler(State(m): State<&'static PlacementMetrics>) -> impl IntoResponse {
            ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], m.render())
        }
        Router::new().route("/metrics", get(handler)).with_state(self)
    }
}

/// 프로세스 전역 지표(컨트롤러가 갱신하고 `/metrics`가 노출한다).
pub fn global() -> &'static PlacementMetrics {
    static M: OnceLock<PlacementMetrics> = OnceLock::new();
    M.get_or_init(PlacementMetrics::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crd::{PlacementChoice, PlacementReport};
    use crate::inventory::{build_inventory, builtin_specs, tests as fx};

    fn status() -> PlacementStatus {
        PlacementStatus {
            selected: Some(PlacementChoice {
                product: "RBLN-CA25".into(),
                group_size: 4,
                replicas: 2,
                spans_cards: false,
                cards: vec![],
                nodes: vec![],
                rationale: String::new(),
            }),
            failed_sizes: vec![8],
            report: Some(PlacementReport {
                verdict: "Warn".into(),
                kv_usage_pct: Some(93.0),
                preemptions: Some(2),
                ttft_p95_ms: Some(640.0),
                itl_p95_ms: Some(31.5),
                notes: vec![],
            }),
            ..PlacementStatus::default()
        }
    }

    #[test]
    fn model_metrics_are_exported_and_cleared() {
        let m = PlacementMetrics::new();
        m.observe_model("ns", "exaone", &status(), 1);
        let t = m.render();
        for needle in [
            r#"nopsy_placement_group_size{model="exaone",namespace="ns"} 4"#,
            r#"nopsy_placement_replicas{model="exaone",namespace="ns"} 2"#,
            r#"nopsy_placement_kv_cache_usage_percent{model="exaone",namespace="ns"} 93"#,
            r#"nopsy_placement_itl_p95_ms{model="exaone",namespace="ns"} 31.5"#,
            r#"nopsy_placement_verdict{model="exaone",namespace="ns",verdict="Warn"} 1"#,
            r#"nopsy_placement_verdict{model="exaone",namespace="ns",verdict="Pass"} 0"#,
            r#"nopsy_placement_allocation_mismatch{model="exaone",namespace="ns"} 1"#,
            r#"nopsy_placement_failed_group_sizes{model="exaone",namespace="ns"} 1"#,
        ] {
            assert!(t.contains(needle), "{needle}\n{t}");
        }
        m.forget_model("ns", "exaone");
        assert!(!m.render().contains("exaone"));
    }

    #[test]
    fn inventory_metrics_report_free_and_stranded_devices() {
        let m = PlacementMetrics::new();
        let inv = build_inventory(
            &[fx::slice("n1", "RBLN-CA25", 2, 4, true)],
            &[fx::claim("ns", "c", "n1", &["rbln0"], Some("ns.m"))],
            &builtin_specs(),
        );
        m.observe_inventory(&inv);
        let t = m.render();
        assert!(
            t.contains(r#"nopsy_placement_free_devices{node="n1",product="RBLN-CA25"} 7"#),
            "{t}"
        );
        assert!(
            t.contains(r#"nopsy_placement_stranded_devices{product="RBLN-CA25"} 3"#),
            "{t}"
        );
        assert!(
            t.contains(r#"nopsy_placement_whole_free_cards{product="RBLN-CA25"} 1"#),
            "{t}"
        );
        // 다시 호출하면 이전 시계열은 사라진다.
        m.observe_inventory(&Inventory::default());
        assert!(!m.render().contains("n1"));
    }

    #[tokio::test]
    async fn metrics_endpoint_serves_text() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        let m: &'static PlacementMetrics = Box::leak(Box::new(PlacementMetrics::new()));
        m.observe_model("ns", "x", &status(), 0);
        let resp = m
            .router()
            .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        assert!(
            String::from_utf8(body.to_vec())
                .unwrap()
                .contains("nopsy_placement_group_size")
        );
    }
}
