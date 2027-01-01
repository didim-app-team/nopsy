//! 헬스 스냅샷 기반 `EndpointRouter` (ARCHITECTURE.md §3.5).

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use nopsy_common::{CanonicalRequest, Endpoint, EndpointRouter, ModelSpec, Picked, RoutingState, ServingRole, Task};

use crate::affinity::{fnv1a_64, prefix_hash, splitmix64};
use crate::health::{EndpointView, HealthTable};

/// 이 이상이면 KV 퇴거 스래싱을 피하려고 친화성 대상에서 우회한다.
const KV_BYPASS_PCT: f32 = 90.0;
/// Bounded-Load 상수(평균 부하의 1.25배).
const LOAD_BOUND_FACTOR: f64 = 1.25;

type Inflight = Arc<Mutex<HashMap<String, u32>>>;

struct InflightGuard {
    map: Inflight,
    id: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let mut m = self.map.lock().unwrap();
        if let Some(n) = m.get_mut(&self.id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                m.remove(&self.id);
            }
        }
    }
}

pub struct HealthAwareEndpointRouter {
    table: Arc<HealthTable>,
    inflight: Inflight,
    rr: AtomicUsize,
}

struct Cand {
    view: EndpointView,
    load: u64,
}

impl HealthAwareEndpointRouter {
    pub fn new(table: Arc<HealthTable>) -> Self {
        Self {
            table,
            inflight: Arc::default(),
            rr: AtomicUsize::new(0),
        }
    }

    fn candidates(&self, model: &str) -> Vec<Cand> {
        let inflight = self.inflight.lock().unwrap();
        let routable: Vec<_> = self
            .table
            .views_for_model(model)
            .into_iter()
            .filter(|v| v.snapshot.serving_role == ServingRole::Agg && v.state != RoutingState::CircuitOpen)
            .collect();
        // HEALTHY가 하나라도 있으면 HEALTHY 풀만, 없으면 DEGRADED 풀을 쓴다.
        let want = if routable.iter().any(|v| v.state == RoutingState::Healthy) {
            RoutingState::Healthy
        } else {
            RoutingState::Degraded
        };
        routable
            .into_iter()
            .filter(|v| v.state == want)
            .map(|v| {
                let local = inflight.get(&v.snapshot.endpoint_id).copied().unwrap_or(0) as u64;
                let load = v.snapshot.vllm_queue_waiting as u64 + local;
                Cand { view: v, load }
            })
            .collect()
    }

    fn least_loaded<'a>(&self, cands: impl Iterator<Item = &'a Cand>) -> Option<&'a Cand> {
        let cands: Vec<_> = cands.collect();
        let min = cands.iter().map(|c| c.load).min()?;
        let ties: Vec<_> = cands.into_iter().filter(|c| c.load == min).collect();
        Some(ties[self.rr.fetch_add(1, Ordering::Relaxed) % ties.len()])
    }

    fn affinity<'a>(&self, cands: &'a [Cand], hash: u64) -> Option<&'a Cand> {
        let total: u64 = cands.iter().map(|c| c.load).sum();
        let bound = (LOAD_BOUND_FACTOR * (total + 1) as f64 / cands.len() as f64)
            .ceil()
            .max(1.0) as u64;
        let mut ranked: Vec<&Cand> = cands.iter().collect();
        ranked.sort_by_key(|c| std::cmp::Reverse(splitmix64(hash ^ fnv1a_64(c.view.snapshot.endpoint_id.as_bytes()))));
        ranked
            .into_iter()
            .find(|c| c.view.snapshot.vllm_kv_cache_usage_pct < KV_BYPASS_PCT && c.load < bound)
    }

    fn track(&self, id: &str) -> InflightGuard {
        *self.inflight.lock().unwrap().entry(id.to_string()).or_insert(0) += 1;
        InflightGuard {
            map: self.inflight.clone(),
            id: id.to_string(),
        }
    }
}

impl HealthAwareEndpointRouter {
    /// P/D 분리 모델: 풀(llm-d EPP 앞단 Gateway)을 하나의 논리 엔드포인트로 취급한다.
    /// prefill 역할 또는 decode 역할이 통째로 `CIRCUIT_OPEN`(또는 스냅샷 부재)이면 풀이 차단된 것이다.
    /// 일부 Pod만 차단된 경우는 EPP가 알아서 우회하므로 풀을 유지한다.
    fn pick_pool(&self, model: &ModelSpec, url: &str) -> Option<Picked> {
        let views = self.table.views_for_model(&model.name);
        let role_up = |role: ServingRole| {
            views
                .iter()
                .any(|v| v.snapshot.serving_role == role && v.state != RoutingState::CircuitOpen)
        };
        if !(role_up(ServingRole::Prefill) && role_up(ServingRole::Decode)) {
            return None;
        }
        let id = format!("pool:{}", model.name);
        Some(Picked {
            endpoint: Endpoint {
                id: id.clone(),
                base_url: url.to_string(),
                pool: "pd".to_string(),
            },
            guard: Some(Box::new(self.track(&id))),
            mode: "pool",
            prefix_hash: None,
        })
    }
}

impl EndpointRouter for HealthAwareEndpointRouter {
    fn pick(&self, model: &ModelSpec, req: &CanonicalRequest) -> Option<Picked> {
        if let Some(url) = &model.pool_endpoint {
            return self.pick_pool(model, url);
        }
        let cands = self.candidates(&model.name);
        if cands.is_empty() {
            return None;
        }
        let hash = (req.task == Task::Chat)
            .then(|| prefix_hash(&req.body, model.sub_block_size))
            .flatten();
        let by_affinity = hash.and_then(|h| self.affinity(&cands, h).map(|c| (c, h)));
        let (chosen, mode, ph) = match by_affinity {
            Some((c, h)) => (c, "prefix_affinity", Some(h)),
            // KV 여유가 있는 후보 중 최소 부하, 모두 포화면 전체 중 최소 부하.
            None => {
                let c = self
                    .least_loaded(
                        cands
                            .iter()
                            .filter(|c| c.view.snapshot.vllm_kv_cache_usage_pct < KV_BYPASS_PCT),
                    )
                    .or_else(|| self.least_loaded(cands.iter()))?;
                (c, "least_loaded", None)
            }
        };
        let s = &chosen.view.snapshot;
        Some(Picked {
            endpoint: Endpoint {
                id: s.endpoint_id.clone(),
                base_url: s.backend_endpoint.clone(),
                pool: s.npu_product.clone(),
            },
            guard: Some(Box::new(self.track(&s.endpoint_id))),
            mode,
            prefix_hash: ph,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};
    use std::sync::atomic::Ordering;

    use nopsy_common::{CircuitEvent, Protocol};
    use serde_json::{Value, json};

    use super::*;
    use crate::health::testutil::*;

    const NOW: u64 = 1_000_000;

    fn spec(task: Task) -> ModelSpec {
        ModelSpec {
            name: "m".into(),
            task,
            modalities: vec![nopsy_common::Modality::Text],
            model_impl: None,
            max_model_len: 8192,
            sub_block_size: Some(8),
            mm_limits: None,
            pool_endpoint: None,
        }
    }

    fn req(task: Task, body: Value) -> CanonicalRequest {
        CanonicalRequest {
            request_id: "r".into(),
            protocol: Protocol::OpenAiChat,
            task,
            model: "m".into(),
            stream: false,
            body,
            input_modalities: BTreeSet::new(),
            audio_bytes: None,
            tenant_id: String::new(),
            route_hint: None,
            vault_roundtrip: true,
        }
    }

    fn chat(system: &str, turns: usize) -> CanonicalRequest {
        let mut m = vec![json!({"role":"system","content":system})];
        for i in 0..turns {
            m.push(json!({"role":"user","content":format!("q{i}")}));
            m.push(json!({"role":"assistant","content":format!("a{i}")}));
        }
        m.push(json!({"role":"user","content":"latest"}));
        req(Task::Chat, json!({"messages": m}))
    }

    fn system_prompt(n: usize) -> String {
        format!("Variant {n}. {}", "You are a careful assistant. ".repeat(5))
    }

    fn router(
        snaps: Vec<nopsy_common::NpuEndpointHealthSnapshot>,
    ) -> (
        HealthAwareEndpointRouter,
        Arc<HealthTable>,
        Arc<std::sync::atomic::AtomicU64>,
    ) {
        let (clock, t) = manual_clock(NOW);
        let table = Arc::new(HealthTable::new(clock));
        table.replace_snapshots(snaps);
        (HealthAwareEndpointRouter::new(table.clone()), table, t)
    }

    fn healthy(id: &str, queue: u32, kv: f32) -> nopsy_common::NpuEndpointHealthSnapshot {
        snap(id, "m", RoutingState::Healthy, queue, kv, NOW)
    }

    fn id_of(p: &Option<Picked>) -> String {
        p.as_ref().unwrap().endpoint.id.clone()
    }

    #[test]
    fn multiturn_conversations_stick_to_one_pod_and_systems_spread() {
        let (r, _, _) = router(vec![
            healthy("a", 0, 10.0),
            healthy("b", 0, 10.0),
            healthy("c", 0, 10.0),
        ]);
        let s = spec(Task::Chat);
        let mut spread = HashMap::new();
        for n in 0..60 {
            let sys = system_prompt(n);
            let first = id_of(&r.pick(&s, &chat(&sys, 0)));
            for turns in 1..6 {
                assert_eq!(id_of(&r.pick(&s, &chat(&sys, turns))), first, "system {n} turn {turns}");
            }
            *spread.entry(first).or_insert(0) += 1;
        }
        assert_eq!(
            spread.len(),
            3,
            "서로 다른 시스템 프롬프트는 여러 Pod로 분산: {spread:?}"
        );
    }

    #[test]
    fn saturated_kv_pod_is_bypassed_and_all_saturated_falls_back() {
        let sys = system_prompt(1);
        let s = spec(Task::Chat);
        let (r, table, _) = router(vec![healthy("a", 0, 10.0), healthy("b", 0, 10.0)]);
        let home = id_of(&r.pick(&s, &chat(&sys, 1)));
        let other = if home == "a" { "b" } else { "a" };

        let mk = |ida: f32, idb: f32| vec![healthy("a", 0, ida), healthy("b", 0, idb)];
        let (kv_a, kv_b) = if home == "a" { (95.0, 10.0) } else { (10.0, 95.0) };
        table.replace_snapshots(mk(kv_a, kv_b));
        assert_eq!(id_of(&r.pick(&s, &chat(&sys, 1))), other, "KV >= 90% 이면 우회");

        let (kv_a, kv_b) = if home == "a" { (89.9, 10.0) } else { (10.0, 89.9) };
        table.replace_snapshots(mk(kv_a, kv_b));
        assert_eq!(id_of(&r.pick(&s, &chat(&sys, 1))), home, "90% 미만이면 유지");

        table.replace_snapshots(mk(95.0, 99.0));
        assert!(
            r.pick(&s, &chat(&sys, 1)).is_some(),
            "모두 포화여도 Least-Loaded로 서빙"
        );
    }

    #[test]
    fn bounded_load_spills_hot_prefix_to_next_candidate() {
        let sys = system_prompt(2);
        let s = spec(Task::Chat);
        let (r, table, _) = router(vec![healthy("a", 0, 0.0), healthy("b", 0, 0.0)]);
        let home = id_of(&r.pick(&s, &chat(&sys, 1)));
        let other = if home == "a" { "b" } else { "a" };
        let hot = |id: &str| healthy(id, if id == home { 50 } else { 0 }, 0.0);
        table.replace_snapshots(vec![hot("a"), hot("b")]);
        assert_eq!(id_of(&r.pick(&s, &chat(&sys, 1))), other);
    }

    #[test]
    fn short_system_prompt_pooling_and_stt_spread_evenly() {
        let (r, _, _) = router(vec![healthy("a", 0, 0.0), healthy("b", 0, 0.0), healthy("c", 0, 0.0)]);
        for (task, body) in [
            (Task::Chat, json!({"messages":[{"role":"user","content":"hi"}]})),
            (Task::Embedding, json!({"input":"x"})),
            (Task::Rerank, json!({"query":"q","documents":["d"]})),
            (Task::AudioTranscription, json!({"model":"m"})),
        ] {
            let mut counts: HashMap<String, u32> = HashMap::new();
            for _ in 0..90 {
                // 가드를 즉시 해제 → 부하 동률이므로 라운드로빈 타이브레이크.
                *counts
                    .entry(id_of(&r.pick(&spec(task), &req(task, body.clone()))))
                    .or_default() += 1;
            }
            assert_eq!(
                counts.values().copied().collect::<Vec<_>>(),
                [30, 30, 30],
                "{task:?}: {counts:?}"
            );
        }
    }

    #[test]
    fn least_loaded_accounts_queue_and_local_inflight() {
        let (r, _, _) = router(vec![healthy("a", 5, 0.0), healthy("b", 0, 0.0)]);
        let s = spec(Task::Embedding);
        let q = req(Task::Embedding, json!({"input":"x"}));
        let mut held = Vec::new();
        let mut picks = Vec::new();
        for _ in 0..10 {
            let p = r.pick(&s, &q).unwrap();
            picks.push(p.endpoint.id.clone());
            held.push(p);
        }
        // 처음 5번은 b(부하 0→5), 이후 a(큐 5)와 동률이 되어 번갈아 선택된다.
        assert!(picks[..5].iter().all(|i| i == "b"), "{picks:?}");
        assert!(
            (2..=3).contains(&picks[5..].iter().filter(|i| *i == "a").count()),
            "{picks:?}"
        );
        drop(held);
        assert_eq!(id_of(&r.pick(&s, &q)), "b", "가드 해제 후 부하 복귀");
    }

    #[test]
    fn open_and_non_agg_endpoints_are_never_picked_degraded_only_as_last_resort() {
        let mut pre = healthy("pre", 0, 0.0);
        pre.serving_role = ServingRole::Prefill;
        let (r, table, _) = router(vec![
            snap("open", "m", RoutingState::CircuitOpen, 0, 0.0, NOW),
            snap("deg", "m", RoutingState::Degraded, 0, 0.0, NOW),
            healthy("ok", 3, 0.0),
            pre,
        ]);
        let s = spec(Task::Embedding);
        let q = req(Task::Embedding, json!({"input":"x"}));
        for _ in 0..10 {
            assert_eq!(id_of(&r.pick(&s, &q)), "ok");
        }
        table.replace_snapshots(vec![
            snap("open", "m", RoutingState::CircuitOpen, 0, 0.0, NOW),
            snap("deg", "m", RoutingState::Degraded, 0, 0.0, NOW),
        ]);
        assert_eq!(id_of(&r.pick(&s, &q)), "deg");
        table.replace_snapshots(vec![snap("open", "m", RoutingState::CircuitOpen, 0, 0.0, NOW)]);
        assert!(r.pick(&s, &q).is_none());
        assert!(
            r.pick(
                &ModelSpec {
                    name: "unknown".into(),
                    ..spec(Task::Embedding)
                },
                &q
            )
            .is_none()
        );
    }

    #[test]
    fn faults_on_one_pod_do_not_affect_healthy_pod_on_same_node() {
        // 같은 노드의 pod-a(P10/P12/TDR/하트비트 단절 중 하나)와 pod-b.
        let s = spec(Task::Embedding);
        let q = req(Task::Embedding, json!({"input":"x"}));
        let picks =
            |r: &HealthAwareEndpointRouter| -> BTreeSet<String> { (0..20).map(|_| id_of(&r.pick(&s, &q))).collect() };

        // P10 → 감쇠: HEALTHY pod-b가 있는 동안 pod-a는 선택되지 않음
        let (r, table, clock) = router(vec![
            snap("pod-a", "m", RoutingState::Degraded, 0, 0.0, NOW),
            healthy("pod-b", 0, 0.0),
        ]);
        assert_eq!(picks(&r), BTreeSet::from(["pod-b".to_string()]));

        // P12 / RSD 오류 → 차단
        table.replace_snapshots(vec![
            snap("pod-a", "m", RoutingState::CircuitOpen, 0, 0.0, NOW),
            healthy("pod-b", 0, 0.0),
        ]);
        assert_eq!(picks(&r), BTreeSet::from(["pod-b".to_string()]));

        // TDR_EVENT 긴급 브로드캐스트 → 스냅샷은 아직 HEALTHY여도 즉시 차단
        table.replace_snapshots(vec![healthy("pod-a", 0, 0.0), healthy("pod-b", 0, 0.0)]);
        assert_eq!(picks(&r).len(), 2);
        table.apply_circuit_event(CircuitEvent {
            endpoint_id: "pod-a".into(),
            reason: "TDR_EVENT".into(),
            at_unix_ms: NOW + 1,
        });
        assert_eq!(picks(&r), BTreeSet::from(["pod-b".to_string()]));

        // 하트비트 단절: pod-a만 갱신이 멈춤 → 15s 초과 DEGRADED, 30s 초과 CIRCUIT_OPEN
        table.replace_snapshots(vec![healthy("pod-a", 0, 0.0), healthy("pod-b", 0, 0.0)]);
        clock.store(NOW + 20_000, Ordering::SeqCst);
        table.replace_snapshots(vec![
            healthy("pod-a", 0, 0.0),
            snap("pod-b", "m", RoutingState::Healthy, 0, 0.0, NOW + 20_000),
        ]);
        assert_eq!(
            picks(&r),
            BTreeSet::from(["pod-b".to_string()]),
            "pod-a는 DEGRADED(stale)"
        );
        clock.store(NOW + 31_000, Ordering::SeqCst);
        table.replace_snapshots(vec![
            healthy("pod-a", 0, 0.0),
            snap("pod-b", "m", RoutingState::Healthy, 0, 0.0, NOW + 31_000),
        ]);
        assert_eq!(table.state_of("pod-a"), Some(RoutingState::CircuitOpen));
        assert_eq!(picks(&r), BTreeSet::from(["pod-b".to_string()]));
    }

    fn pd_snaps(
        prefill: &[(&str, RoutingState)],
        decode: &[(&str, RoutingState)],
    ) -> Vec<nopsy_common::NpuEndpointHealthSnapshot> {
        let mut v = Vec::new();
        for (role, list) in [(ServingRole::Prefill, prefill), (ServingRole::Decode, decode)] {
            for (id, st) in list {
                let mut s = snap(id, "m", *st, 0, 0.0, NOW);
                s.serving_role = role;
                v.push(s);
            }
        }
        v
    }

    fn pool_spec() -> ModelSpec {
        ModelSpec {
            pool_endpoint: Some("http://pool.example:80".into()),
            ..spec(Task::Chat)
        }
    }

    #[test]
    fn pd_pool_is_one_logical_endpoint_and_survives_partial_failure() {
        use RoutingState::*;
        let (r, table, _) = router(pd_snaps(
            &[("p0", Healthy), ("p1", Healthy)],
            &[("d0", Healthy), ("d1", Healthy)],
        ));
        let q = chat(&system_prompt(1), 1);
        let p = r.pick(&pool_spec(), &q).expect("pool");
        assert_eq!(p.endpoint.base_url, "http://pool.example:80");
        assert_eq!(p.mode, "pool");
        // 같은 풀을 가리키므로 개별 Pod가 아닌 풀 하나의 in-flight만 센다.
        let p2 = r.pick(&pool_spec(), &q).unwrap();
        assert_eq!(p.endpoint.id, p2.endpoint.id);
        // 일부 Pod 차단: 풀 유지.
        table.replace_snapshots(pd_snaps(
            &[("p0", CircuitOpen), ("p1", Healthy)],
            &[("d0", CircuitOpen), ("d1", Degraded)],
        ));
        assert!(r.pick(&pool_spec(), &q).is_some());
    }

    #[test]
    fn pd_pool_opens_when_a_whole_role_is_down_or_missing() {
        use RoutingState::*;
        let q = chat(&system_prompt(1), 1);
        let (r, table, _) = router(pd_snaps(
            &[("p0", CircuitOpen), ("p1", CircuitOpen)],
            &[("d0", Healthy)],
        ));
        assert!(r.pick(&pool_spec(), &q).is_none(), "prefill 전멸");
        table.replace_snapshots(pd_snaps(&[("p0", Healthy)], &[("d0", CircuitOpen)]));
        assert!(r.pick(&pool_spec(), &q).is_none(), "decode 전멸");
        table.replace_snapshots(pd_snaps(&[("p0", Healthy)], &[]));
        assert!(r.pick(&pool_spec(), &q).is_none(), "decode 스냅샷 없음");
        table.replace_snapshots(pd_snaps(&[("p0", Healthy)], &[("d0", Healthy)]));
        assert!(r.pick(&pool_spec(), &q).is_some(), "복구");
        // 긴급 서킷 이벤트로 decode 전멸 → 즉시 차단.
        table.apply_circuit_event(CircuitEvent {
            endpoint_id: "d0".into(),
            reason: "TDR_EVENT".into(),
            at_unix_ms: NOW + 1,
        });
        assert!(r.pick(&pool_spec(), &q).is_none());
    }

    #[test]
    fn agg_endpoints_do_not_make_a_pd_pool_routable() {
        let (r, _, _) = router(vec![healthy("a", 0, 0.0)]);
        assert!(r.pick(&pool_spec(), &chat(&system_prompt(1), 1)).is_none());
    }
}
