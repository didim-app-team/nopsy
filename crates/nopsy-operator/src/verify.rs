//! 배치 검증·성적표(M7.4). 순수 함수: 계획과 실제(할당·vLLM 지표·Warm-up 측정)를 비교한다.
//!
//! 판정 기준은 사용률 자체가 아니다. KV 사용률 100%·선점 발생은 정상으로 보지 않고(한계 근접 경고), 지연 SLO와 Warm-up 대비
//! 열화를 본다. 칩·카드 간 인터커넥트 실시간 지표는 RSMD에 없으므로 Warm-up 측정(TTFT·ITL)으로 추정한다.

use std::collections::BTreeMap;

use k8s_openapi::api::resource::v1::ResourceClaim;

use crate::crd::{PlacementAttempt, PlacementChoice, PlacementReport, Slo};
use crate::inventory::{DRIVER, INSTANCE_LABEL, Inventory};

/// KV 사용률이 이 값(%) 이상이면 한계 근접 경고.
pub const KV_WARN_PCT: f64 = 90.0;
/// 부하 시 ITL p95가 Warm-up 측정의 이 배수를 넘으면 경고.
pub const ITL_DEGRADE_FACTOR: f64 = 2.0;

/// 누적 히스토그램(`le` 오름차순 `(상한, 누적 개수)`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Histogram {
    pub buckets: Vec<(f64, f64)>,
}

impl Histogram {
    fn add(&mut self, le: f64, n: f64) {
        match self.buckets.iter_mut().find(|(b, _)| *b == le) {
            Some(x) => x.1 += n,
            None => {
                self.buckets.push((le, n));
                self.buckets.sort_by(|a, b| a.0.total_cmp(&b.0));
            }
        }
    }

    pub fn count(&self) -> f64 {
        self.buckets.last().map_or(0.0, |b| b.1)
    }

    /// 분위수(초). 버킷 안은 선형 보간, `+Inf` 버킷에 걸리면 마지막 유한 상한.
    pub fn quantile(&self, q: f64) -> Option<f64> {
        let total = self.count();
        if total <= 0.0 {
            return None;
        }
        let target = q * total;
        let mut prev_le = 0.0;
        let mut prev_n = 0.0;
        for &(le, n) in &self.buckets {
            if n >= target {
                if le.is_infinite() {
                    return Some(prev_le);
                }
                let span = n - prev_n;
                if span <= 0.0 {
                    return Some(le);
                }
                return Some(prev_le + (le - prev_le) * (target - prev_n) / span);
            }
            prev_le = le;
            prev_n = n;
        }
        Some(prev_le)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VllmSnapshot {
    /// 0–100(%).
    pub kv_usage_pct: Option<f64>,
    pub preemptions: Option<f64>,
    pub running: Option<f64>,
    pub waiting: Option<f64>,
    pub ttft: Histogram,
    pub itl: Histogram,
}

fn split_line(line: &str) -> Option<(&str, &str, f64)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (head, val) = line.rsplit_once(' ')?;
    let val: f64 = match val {
        "+Inf" => f64::INFINITY,
        v => v.parse().ok()?,
    };
    let (name, labels) = match head.split_once('{') {
        Some((n, l)) => (n, l.trim_end_matches('}')),
        None => (head, ""),
    };
    Some((name, labels, val))
}

fn label<'a>(labels: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("{key}=\"");
    let start = labels.find(&pat)? + pat.len();
    let rest = &labels[start..];
    Some(&rest[..rest.find('"')?])
}

/// vLLM Prometheus 텍스트 → 스냅샷. 라벨 조합(엔진·모델)이 여럿이면 합산한다. 지표 이름의 신·구 버전을 모두 받는다.
pub fn parse_vllm_metrics(text: &str) -> VllmSnapshot {
    let mut s = VllmSnapshot::default();
    let mut kv: Vec<f64> = Vec::new();
    let (mut pre, mut run, mut wait) = (None::<f64>, None::<f64>, None::<f64>);
    let add = |slot: &mut Option<f64>, v: f64| *slot = Some(slot.unwrap_or(0.0) + v);
    for line in text.lines() {
        let Some((name, labels, v)) = split_line(line) else {
            continue;
        };
        let name = name.strip_prefix("vllm:").unwrap_or(name);
        match name {
            "kv_cache_usage_perc" | "gpu_cache_usage_perc" => kv.push(v),
            "num_preemptions_total" | "num_preemptions" => add(&mut pre, v),
            "num_requests_running" => add(&mut run, v),
            "num_requests_waiting" => add(&mut wait, v),
            "time_to_first_token_seconds_bucket" => {
                if let Some(le) = label(labels, "le").and_then(parse_le) {
                    s.ttft.add(le, v);
                }
            }
            "inter_token_latency_seconds_bucket" | "time_per_output_token_seconds_bucket" => {
                if let Some(le) = label(labels, "le").and_then(parse_le) {
                    s.itl.add(le, v);
                }
            }
            _ => {}
        }
    }
    // 사용률은 0–1 비율로 게시된다. 여러 엔진이면 최댓값.
    s.kv_usage_pct = kv.into_iter().reduce(f64::max).map(|v| v * 100.0);
    s.preemptions = pre;
    s.running = run;
    s.waiting = wait;
    s
}

fn parse_le(v: &str) -> Option<f64> {
    if v == "+Inf" {
        Some(f64::INFINITY)
    } else {
        v.parse().ok()
    }
}

impl VllmSnapshot {
    /// 여러 Pod의 스냅샷 합치기: KV는 최댓값, 카운터·히스토그램은 합.
    pub fn merge(&mut self, o: &VllmSnapshot) {
        self.kv_usage_pct = match (self.kv_usage_pct, o.kv_usage_pct) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let sum = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
        self.preemptions = sum(self.preemptions, o.preemptions);
        self.running = sum(self.running, o.running);
        self.waiting = sum(self.waiting, o.waiting);
        for &(le, n) in &o.ttft.buckets {
            self.ttft.add(le, n);
        }
        for &(le, n) in &o.itl.buckets {
            self.itl.add(le, n);
        }
    }

    pub fn ttft_p95_ms(&self) -> Option<f64> {
        self.ttft.quantile(0.95).map(|s| s * 1000.0)
    }

    pub fn itl_p95_ms(&self) -> Option<f64> {
        self.itl.quantile(0.95).map(|s| s * 1000.0)
    }

    fn has_data(&self) -> bool {
        self.kv_usage_pct.is_some() || self.ttft.count() > 0.0 || self.itl.count() > 0.0
    }
}

/// 계획 대비 실제 할당 불일치 목록(비어 있으면 일치). `claims`는 모든 claim, 이 인스턴스 라벨이 붙은 것만 본다.
pub fn verify_allocation(
    sel: &PlacementChoice,
    inv: &Inventory,
    claims: &[ResourceClaim],
    instance: &str,
) -> Vec<String> {
    // (node, device) → sid
    let mut sid_of: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    for n in inv.nodes_of(&sel.product) {
        for c in &n.cards {
            for d in &c.devices {
                sid_of.insert((n.name.as_str(), d.name.as_str()), c.sid.as_str());
            }
        }
    }
    let mut out = Vec::new();
    for c in claims {
        let mine = c
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(INSTANCE_LABEL))
            .is_some_and(|v| v == instance);
        if !mine {
            continue;
        }
        let name = c.metadata.name.clone().unwrap_or_default();
        let Some(results) = c
            .status
            .as_ref()
            .and_then(|s| s.allocation.as_ref())
            .and_then(|a| a.devices.as_ref())
            .and_then(|d| d.results.as_ref())
        else {
            continue; // 아직 할당 전
        };
        let results: Vec<_> = results.iter().filter(|r| r.driver == DRIVER).collect();
        if results.len() != sel.group_size as usize {
            out.push(format!(
                "claim {name}: allocated {} devices, plan has group size {}",
                results.len(),
                sel.group_size
            ));
        }
        let mut sids: Vec<&str> = Vec::new();
        for r in &results {
            if !sel.nodes.contains(&r.pool) {
                out.push(format!(
                    "claim {name}: device {} is on node {} which is not in the plan",
                    r.device, r.pool
                ));
            }
            match sid_of.get(&(r.pool.as_str(), r.device.as_str())) {
                Some(sid) => {
                    if !sel.cards.iter().any(|c| c == sid) {
                        out.push(format!(
                            "claim {name}: device {} is on card {sid} which is not in the plan",
                            r.device
                        ));
                    }
                    sids.push(sid);
                }
                None => out.push(format!("claim {name}: device {} is not in the inventory", r.device)),
            }
        }
        sids.sort();
        sids.dedup();
        if !sel.spans_cards && sids.len() > 1 {
            out.push(format!(
                "claim {name}: group spans {} cards but the plan keeps it on one card",
                sids.len()
            ));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// 성적표. `warmup`은 현재 선택의 Warm-up 측정이 있는 시도.
pub fn build_report(snap: &VllmSnapshot, slo: Option<Slo>, warmup: Option<&PlacementAttempt>) -> PlacementReport {
    let mut r = PlacementReport {
        verdict: "Unknown".into(),
        kv_usage_pct: snap.kv_usage_pct,
        preemptions: snap.preemptions.map(|p| p as u64),
        ttft_p95_ms: snap.ttft_p95_ms(),
        itl_p95_ms: snap.itl_p95_ms(),
        notes: Vec::new(),
    };
    if !snap.has_data() {
        r.notes.push("no vLLM metrics observed yet".into());
        return r;
    }
    let mut warn = false;
    if let Some(kv) = snap.kv_usage_pct
        && kv >= KV_WARN_PCT
    {
        warn = true;
        r.notes.push(format!(
            "KV cache usage {kv:.0}% is near the limit (full usage is not healthy: expect preemption/queueing)"
        ));
    }
    if let Some(p) = snap.preemptions.filter(|p| *p > 0.0) {
        warn = true;
        r.notes.push(format!(
            "{p:.0} KV preemptions observed — memory headroom is too small for the load"
        ));
    }
    if let Some(slo) = slo {
        if let (Some(limit), Some(v)) = (slo.ttft_p95_ms, r.ttft_p95_ms)
            && v > f64::from(limit)
        {
            warn = true;
            r.notes.push(format!("TTFT p95 {v:.0} ms exceeds SLO {limit} ms"));
        }
        if let (Some(limit), Some(v)) = (slo.itl_p95_ms, r.itl_p95_ms)
            && v > f64::from(limit)
        {
            warn = true;
            r.notes.push(format!("ITL p95 {v:.1} ms exceeds SLO {limit} ms"));
        }
    }
    if let (Some(base), Some(live)) = (warmup.and_then(|w| w.warmup_itl_ms), r.itl_p95_ms)
        && base > 0.0
        && live > base * ITL_DEGRADE_FACTOR
    {
        warn = true;
        r.notes.push(format!(
            "ITL p95 {live:.1} ms is {:.1}x the warm-up measurement ({base:.1} ms)",
            live / base
        ));
    }
    r.verdict = if warn { "Warn" } else { "Pass" }.into();
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::{build_inventory, builtin_specs, tests as fx};

    const METRICS: &str = r#"
# HELP vllm:kv_cache_usage_perc KV-cache usage.
vllm:kv_cache_usage_perc{engine="0",model_name="m"} 0.42
vllm:num_requests_running{engine="0",model_name="m"} 3
vllm:num_requests_waiting{engine="0",model_name="m"} 1
vllm:num_preemptions_total{engine="0",model_name="m"} 0
vllm:time_to_first_token_seconds_bucket{engine="0",le="0.1",model_name="m"} 50
vllm:time_to_first_token_seconds_bucket{engine="0",le="0.5",model_name="m"} 90
vllm:time_to_first_token_seconds_bucket{engine="0",le="1.0",model_name="m"} 100
vllm:time_to_first_token_seconds_bucket{engine="0",le="+Inf",model_name="m"} 100
vllm:inter_token_latency_seconds_bucket{engine="0",le="0.02",model_name="m"} 80
vllm:inter_token_latency_seconds_bucket{engine="0",le="0.05",model_name="m"} 100
vllm:inter_token_latency_seconds_bucket{engine="0",le="+Inf",model_name="m"} 100
"#;

    #[test]
    fn parses_metrics_and_estimates_p95() {
        let s = parse_vllm_metrics(METRICS);
        assert_eq!(s.kv_usage_pct.map(|v| v.round()), Some(42.0));
        assert_eq!((s.running, s.waiting, s.preemptions), (Some(3.0), Some(1.0), Some(0.0)));
        // TTFT: 95번째는 (0.5, 1.0] 버킷의 절반 → 0.75s.
        assert!((s.ttft_p95_ms().unwrap() - 750.0).abs() < 1.0);
        // ITL: 95번째는 (0.02, 0.05] 구간 → 0.02 + 0.03×(95−80)/20 = 0.0425s.
        assert!((s.itl_p95_ms().unwrap() - 42.5).abs() < 0.1);
        assert_eq!(parse_vllm_metrics("garbage\n").ttft.count(), 0.0);
    }

    #[test]
    fn accepts_legacy_metric_names_and_merges_pods() {
        let legacy = "vllm:gpu_cache_usage_perc{model_name=\"m\"} 0.95\nvllm:num_preemptions_total 3\n\
vllm:time_per_output_token_seconds_bucket{le=\"0.1\"} 10\nvllm:time_per_output_token_seconds_bucket{le=\"+Inf\"} 10\n";
        let mut a = parse_vllm_metrics(legacy);
        assert_eq!(a.kv_usage_pct.map(|v| v.round()), Some(95.0));
        let b = parse_vllm_metrics(METRICS);
        a.merge(&b);
        assert_eq!(a.kv_usage_pct.map(|v| v.round()), Some(95.0)); // 최댓값
        assert_eq!(a.preemptions, Some(3.0));
        assert_eq!(a.running, Some(3.0));
        assert!(a.itl.count() > 100.0);
    }

    #[test]
    fn report_verdict_table() {
        let slo = Some(Slo {
            ttft_p95_ms: Some(1000),
            itl_p95_ms: Some(50),
        });
        let healthy = parse_vllm_metrics(METRICS);
        let r = build_report(&healthy, slo, None);
        assert_eq!(r.verdict, "Pass", "{:?}", r.notes);
        assert!(r.notes.is_empty());
        // KV 포화: 사용률이 높은 것은 정상이 아니다.
        let mut hot = healthy.clone();
        hot.kv_usage_pct = Some(100.0);
        let r = build_report(&hot, slo, None);
        assert_eq!(r.verdict, "Warn");
        assert!(r.notes[0].contains("near the limit"));
        // 선점 급증.
        let mut pre = healthy.clone();
        pre.preemptions = Some(12.0);
        assert!(
            build_report(&pre, None, None)
                .notes
                .iter()
                .any(|n| n.contains("preemptions"))
        );
        // SLO 위반.
        let r = build_report(
            &healthy,
            Some(Slo {
                ttft_p95_ms: Some(500),
                itl_p95_ms: Some(30),
            }),
            None,
        );
        assert_eq!(r.verdict, "Warn");
        assert_eq!(r.notes.len(), 2);
        // Warm-up 대비 열화(42.5ms vs 15ms → 2.8배).
        let base = PlacementAttempt {
            group_size: 4,
            spans_cards: false,
            outcome: "warm-up ok".into(),
            warmup_ttft_ms: Some(300.0),
            warmup_itl_ms: Some(15.0),
        };
        let r = build_report(&healthy, None, Some(&base));
        assert_eq!(r.verdict, "Warn");
        assert!(r.notes[0].contains("warm-up measurement"));
        // 지표가 아직 없으면 Unknown.
        assert_eq!(build_report(&VllmSnapshot::default(), slo, None).verdict, "Unknown");
    }

    fn choice() -> PlacementChoice {
        PlacementChoice {
            product: "RBLN-CA25".into(),
            group_size: 4,
            replicas: 1,
            spans_cards: false,
            cards: vec!["n1-card0".into()],
            nodes: vec!["n1".into()],
            rationale: String::new(),
        }
    }

    #[test]
    fn allocation_matches_plan() {
        let claims = vec![fx::claim(
            "ns",
            "c",
            "n1",
            &["rbln0", "rbln1", "rbln2", "rbln3"],
            Some("ns.m"),
        )];
        let inv = build_inventory(&[fx::slice("n1", "RBLN-CA25", 2, 4, true)], &claims, &builtin_specs());
        assert!(verify_allocation(&choice(), &inv, &claims, "ns.m").is_empty());
    }

    #[test]
    fn allocation_mismatches_are_reported() {
        // 계획은 card0인데 card1(rbln4..7)이 할당됨 + 노드 n2.
        let claims = vec![
            fx::claim(
                "ns",
                "wrong-card",
                "n1",
                &["rbln4", "rbln5", "rbln6", "rbln7"],
                Some("ns.m"),
            ),
            fx::claim("ns", "wrong-count", "n1", &["rbln0", "rbln1"], Some("ns.m")),
            fx::claim("ns", "split", "n1", &["rbln0", "rbln1", "rbln4", "rbln5"], Some("ns.m")),
            fx::claim("ns", "other-instance", "n1", &["rbln4"], Some("ns.x")),
        ];
        let inv = build_inventory(&[fx::slice("n1", "RBLN-CA25", 2, 4, true)], &claims, &builtin_specs());
        let m = verify_allocation(&choice(), &inv, &claims, "ns.m").join("\n");
        assert!(
            m.contains("wrong-card") && m.contains("card n1-card1 which is not in the plan"),
            "{m}"
        );
        assert!(m.contains("wrong-count") && m.contains("allocated 2 devices"), "{m}");
        assert!(m.contains("split") && m.contains("spans 2 cards"), "{m}");
        assert!(!m.contains("other-instance"));
        let mut c2 = choice();
        c2.nodes = vec!["n9".into()];
        let m = verify_allocation(&c2, &inv, &claims[1..2], "ns.m").join("\n");
        assert!(m.contains("node n1 which is not in the plan"), "{m}");
    }

    #[test]
    fn unallocated_claims_are_not_mismatches() {
        let mut c = fx::claim("ns", "pending", "n1", &[], Some("ns.m"));
        c.status = None;
        let inv = build_inventory(&[fx::slice("n1", "RBLN-CA25", 1, 4, true)], &[], &builtin_specs());
        assert!(verify_allocation(&choice(), &inv, &[c], "ns.m").is_empty());
    }
}
