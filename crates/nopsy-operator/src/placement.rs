//! 배치 결정(M7.3): 플래너 후보 → `status.placement`·유효 spec. 순수 함수(ARCHITECTURE.md §3.10).
//!
//! 한 번 고른 배치는 spec 지문(`spec_key`)이 같은 동안 유지한다(재고가 변해도 흔들리지 않음).
//! Warm-up 실패 시에만 다음 후보로 넘어가며 시도는 [`MAX_ATTEMPTS`]회로 제한한다.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::crd::{
    Condition, ModelImpl, NopsyModelSpec, Objective, Parallelism, PlacementAttempt, PlacementChoice, PlacementMode,
    PlacementStatus,
};
use crate::inventory::{Inventory, ProductSpec};
use crate::planner::{self, GROUP_SIZES, PlanInput};
use crate::validate::effective_impl;

/// 재배치 요청 어노테이션(`MoveRequest` JSON).
pub const MOVE_ANNOTATION: &str = "nopsy.ai/placement-move";
/// 같은 spec 지문에서 Warm-up 실패를 허용하는 최대 횟수.
pub const MAX_ATTEMPTS: usize = 3;

pub fn instance(ns: &str, name: &str) -> String {
    format!("{ns}.{name}")
}

fn sha_hex(bytes: &[u8], n: usize) -> String {
    Sha256::digest(bytes)
        .iter()
        .take(n)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 플래너 입력의 지문: 이 값이 바뀌면 재계획한다.
pub fn spec_key(spec: &NopsyModelSpec) -> String {
    let p = spec.placement.clone().unwrap_or_default();
    let v = serde_json::json!({
        "product": spec.npu.product,
        "profile": p.profile,
        "objective": p.objective,
        "maxReplicas": max_replicas(spec),
        "maxModelLen": spec.engine.max_model_len,
        "modelImpl": spec.engine.model_impl,
    });
    sha_hex(&serde_json::to_vec(&v).expect("serializable"), 8)
}

/// 목표 replica 상한(`placement.maxReplicas`, 생략 시 `spec.replicas`, 최소 1).
pub fn max_replicas(spec: &NopsyModelSpec) -> u32 {
    spec.placement
        .as_ref()
        .and_then(|p| p.max_replicas)
        .unwrap_or_else(|| u32::try_from(spec.replicas.max(1)).unwrap_or(1))
        .max(1)
}

/// 카드 고정 claim 템플릿 이름 접미: 핀이 바뀌면 이름이 바뀐다(`ResourceClaimTemplate.spec`은 불변).
pub fn pin_hash(c: &PlacementChoice) -> String {
    let mut cards = c.cards.clone();
    cards.sort();
    sha_hex(
        &serde_json::to_vec(&(c.group_size, c.spans_cards, cards)).expect("serializable"),
        4,
    )
}

/// 유효 spec: 플래너가 정한 값으로 `npu`·`replicas`(·CR13 병렬화)를 덮어쓴다. 해시·렌더링은 이것을 기준으로 한다.
pub fn effective_spec(spec: &NopsyModelSpec, c: &PlacementChoice) -> NopsyModelSpec {
    let mut s = spec.clone();
    s.npu.devices_per_replica = c.group_size;
    s.npu.same_pcie_root = false;
    s.replicas = i32::try_from(c.replicas).unwrap_or(i32::MAX);
    if !s.npu.product.is_atom() && effective_impl(&s) == ModelImpl::Vllm && c.group_size > 1 {
        s.engine.parallelism = Some(Parallelism {
            tensor: c.group_size,
            pipeline: 1,
            data: 1,
        });
    }
    s
}

/// 배치 전 검증용 임시 spec(그룹 1칩): 장치 수와 무관한 나머지 검증을 그대로 쓴다.
pub fn provisional_spec(spec: &NopsyModelSpec) -> NopsyModelSpec {
    let mut s = spec.clone();
    s.npu.devices_per_replica = 1;
    s.npu.same_pcie_root = false;
    s
}

/// `placement.mode: auto` 전용 검증(위반 사유 목록).
pub fn validate_auto(spec: &NopsyModelSpec) -> Vec<String> {
    let mut e = Vec::new();
    let Some(p) = spec.placement.as_ref().filter(|p| p.mode == PlacementMode::Auto) else {
        return e;
    };
    match &p.profile {
        None => e.push("placement.profile is required when placement.mode is auto".into()),
        Some(pr) => {
            if pr.params_b.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
                e.push("placement.profile.paramsB must be > 0".into());
            }
            if pr.kv_bytes_per_token == 0 {
                e.push("placement.profile.kvBytesPerToken must be > 0".into());
            }
            if pr.min_concurrent_seqs == 0 {
                e.push("placement.profile.minConcurrentSeqs must be >= 1".into());
            }
        }
    }
    if p.max_replicas == Some(0) {
        e.push("placement.maxReplicas must be >= 1".into());
    }
    if spec.disaggregation.is_some() {
        e.push("placement.mode auto does not support disaggregation yet".into());
    }
    if spec.engine.parallelism.is_some() {
        e.push("engine.parallelism is decided by the planner when placement.mode is auto".into());
    }
    e
}

/// 제품·엔진 제약상 쓸 수 없는 그룹 크기(CR13 + transformers는 1칩만).
pub fn forced_excludes(spec: &NopsyModelSpec) -> Vec<u32> {
    if !spec.npu.product.is_atom() && effective_impl(spec) == ModelImpl::Transformers {
        GROUP_SIZES.iter().copied().filter(|g| *g != 1).collect()
    } else {
        Vec::new()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Measure {
    pub ttft_ms: f64,
    pub itl_ms: f64,
}

/// Warm-up Pod 종료 메시지(`ttft_ms=310.0 itl_ms=22.50`) → 측정값.
pub fn parse_measure(msg: &str) -> Option<Measure> {
    let get = |k: &str| {
        msg.split_whitespace()
            .find_map(|kv| kv.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
            .and_then(|v| v.parse::<f64>().ok())
    };
    Some(Measure {
        ttft_ms: get("ttft_ms")?,
        itl_ms: get("itl_ms")?,
    })
}

/// 현재 선택에 대한 Warm-up 결과.
#[derive(Debug, Clone, PartialEq)]
pub enum WarmupOutcome {
    Succeeded(Option<Measure>),
    Failed(String),
}

pub struct DecideInput<'a> {
    pub instance: &'a str,
    pub spec: &'a NopsyModelSpec,
    pub inventory: &'a Inventory,
    pub specs: &'a [ProductSpec],
    pub prev: Option<&'a PlacementStatus>,
    pub warmup: Option<WarmupOutcome>,
}

fn cond(t: &str, ok: bool, reason: &str, msg: &Option<String>) -> Condition {
    Condition {
        type_: t.into(),
        status: if ok { "True" } else { "False" }.into(),
        reason: Some(reason.into()),
        message: msg.clone(),
    }
}

pub fn decide(i: &DecideInput<'_>) -> PlacementStatus {
    let key = spec_key(i.spec);
    let mut st = match i.prev {
        Some(p) if p.spec_key == key => p.clone(),
        Some(p) => PlacementStatus {
            spec_key: key.clone(),
            revision: p.revision,
            ..PlacementStatus::default()
        },
        None => PlacementStatus {
            spec_key: key.clone(),
            ..PlacementStatus::default()
        },
    };
    match (&i.warmup, st.selected.clone()) {
        (Some(WarmupOutcome::Failed(why)), Some(c)) => {
            st.failed_sizes.push(c.group_size);
            st.attempts.push(PlacementAttempt {
                group_size: c.group_size,
                spans_cards: c.spans_cards,
                outcome: format!("warm-up failed: {why}"),
                warmup_ttft_ms: None,
                warmup_itl_ms: None,
            });
            st.selected = None;
            st.moving = false;
            st.report = None;
        }
        (Some(WarmupOutcome::Succeeded(m)), Some(c)) => {
            let done = st
                .attempts
                .last()
                .is_some_and(|a| a.group_size == c.group_size && a.outcome == "warm-up ok");
            if !done {
                st.attempts.push(PlacementAttempt {
                    group_size: c.group_size,
                    spans_cards: c.spans_cards,
                    outcome: "warm-up ok".into(),
                    warmup_ttft_ms: m.as_ref().map(|m| m.ttft_ms),
                    warmup_itl_ms: m.as_ref().map(|m| m.itl_ms),
                });
            }
        }
        _ => {}
    }
    if st.selected.is_none() {
        st.message = None;
        if st.failed_sizes.len() >= MAX_ATTEMPTS {
            st.message = Some(format!(
                "placement attempts exhausted ({MAX_ATTEMPTS}): warm-up failed for group sizes {:?}",
                st.failed_sizes
            ));
        } else {
            let p = i.spec.placement.clone().unwrap_or_default();
            let Some(profile) = p.profile.as_ref() else {
                st.message = Some("placement.profile is required".into());
                return finish(st);
            };
            let mut exclude = st.failed_sizes.clone();
            exclude.extend(forced_excludes(i.spec));
            let product = i.spec.npu.product.as_str();
            let r = planner::plan(&PlanInput {
                instance: i.instance,
                profile,
                max_model_len: i.spec.engine.max_model_len,
                objective: p.objective,
                max_replicas: max_replicas(i.spec),
                product: Some(product),
                specs: i.specs,
                inventory: i.inventory,
                exclude_sizes: &exclude,
            });
            match r.candidates.first() {
                Some(c) => {
                    st.selected = Some(PlacementChoice {
                        product: c.product.clone(),
                        group_size: c.group_size,
                        replicas: c.replicas,
                        spans_cards: c.spans_cards,
                        cards: c.cards.clone(),
                        nodes: c.nodes.clone(),
                        rationale: format!(
                            "{} [objective={}, 후보 {}개 중 1순위]",
                            c.rationale,
                            match p.objective {
                                Objective::Throughput => "throughput",
                                Objective::Latency => "latency",
                            },
                            r.candidates.len()
                        ),
                    });
                }
                None => {
                    let why: Vec<String> = r
                        .rejections
                        .iter()
                        .map(|x| {
                            if x.group_size == 0 {
                                x.reason.clone()
                            } else {
                                format!("{}칩: {}", x.group_size, x.reason)
                            }
                        })
                        .collect();
                    st.message = Some(format!("no placement candidate — {}", why.join("; ")));
                }
            }
        }
    }
    finish(st)
}

fn finish(mut st: PlacementStatus) -> PlacementStatus {
    let ok = st.selected.is_some();
    st.conditions = vec![cond(
        "Placed",
        ok,
        if ok { "Selected" } else { "NoCandidate" },
        &st.message,
    )];
    st
}

/// 재배치 요청(어노테이션 값).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoveRequest {
    pub revision: u64,
    /// 새 카드 집합(현재 선택과 같은 개수).
    pub cards: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MoveVerdict {
    /// 이미 처리했거나 오래된 리비전.
    Ignored,
    Rejected(String),
    Accepted(Box<PlacementStatus>),
}

/// 재배치 요청을 검증하고 채택한다. 안전장치: 이동 중이 아니어야 하고, 같은 크기의 카드 내 그룹만,
/// 목적지는 재고에 있는 빈(또는 자기) 카드, replica 1개면 현재 카드와 겹치면 안 된다(옛 Pod가 새 Pod 전에 내려가지 않게).
pub fn accept_move(st: &PlacementStatus, req: &MoveRequest, inv: &Inventory, me: &str) -> MoveVerdict {
    if req.revision <= st.revision {
        return MoveVerdict::Ignored;
    }
    let reject = |m: String| MoveVerdict::Rejected(m);
    let Some(sel) = &st.selected else {
        return reject("no current placement to move".into());
    };
    if st.moving {
        return reject("a move is already in progress".into());
    }
    if sel.spans_cards {
        return reject("moving card-spanning groups is not supported".into());
    }
    let mut cards = req.cards.clone();
    cards.sort();
    cards.dedup();
    if cards.len() != sel.cards.len() {
        return reject(format!(
            "move must keep the card count ({} != {})",
            cards.len(),
            sel.cards.len()
        ));
    }
    let mut nodes = Vec::new();
    for sid in &cards {
        let found = inv.nodes_of(&sel.product).find_map(|n| n.card(sid).map(|c| (n, c)));
        let Some((n, c)) = found else {
            return reject(format!("card {sid} is not in the {} inventory", sel.product));
        };
        let own = sel.cards.contains(sid);
        if !own && c.free_for(me) < n.devices_per_card as usize {
            return reject(format!("card {sid} is not free"));
        }
        nodes.push(n.name.clone());
    }
    nodes.sort();
    nodes.dedup();
    let overlap = cards.iter().any(|c| sel.cards.contains(c));
    if overlap && sel.replicas < 2 {
        return reject("a single replica cannot move onto its current cards (no make-before-break)".into());
    }
    let mut next = st.clone();
    let c = next.selected.as_mut().expect("checked");
    c.cards = cards;
    c.nodes = nodes;
    c.rationale = format!("{} [moved, revision {}]", c.rationale, req.revision);
    next.revision = req.revision;
    next.moving = true;
    next.report = None;
    MoveVerdict::Accepted(Box::new(next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crd::NopsyModelSpec;
    use crate::inventory::{build_inventory, builtin_specs, tests as fx};

    const AUTO: &str = r#"
servedModelName: exaone
source: { hfId: LGAI/EXAONE, revision: abc123 }
task: chat
image: repo/rbln-serve:0.12.1
npu: { product: RBLN-CA25, devicesPerReplica: 1 }
replicas: 4
engine: { modelImpl: transformers, maxModelLen: 8192, blockSize: 4096, maxNumBatchedTokens: 128, maxNumSeqs: 4 }
compileCache: { size: 100Gi }
placement:
  mode: auto
  objective: throughput
  profile: { paramsB: 32, weightDtype: int8, kvBytesPerToken: 262144, minConcurrentSeqs: 4 }
"#;

    fn spec(y: &str) -> NopsyModelSpec {
        serde_yaml::from_str(y).unwrap()
    }

    fn inv(nodes: usize) -> Inventory {
        let s: Vec<_> = (1..=nodes)
            .map(|i| fx::slice(&format!("n{i}"), "RBLN-CA25", 4, 4, true))
            .collect();
        build_inventory(&s, &[], &builtin_specs())
    }

    fn input<'a>(
        sp: &'a NopsyModelSpec,
        inv: &'a Inventory,
        specs: &'a [ProductSpec],
        prev: Option<&'a PlacementStatus>,
        warmup: Option<WarmupOutcome>,
    ) -> DecideInput<'a> {
        DecideInput {
            instance: "ns.exaone",
            spec: sp,
            inventory: inv,
            specs,
            prev,
            warmup,
        }
    }

    #[test]
    fn first_decision_selects_top_candidate_with_conditions() {
        let (sp, i, specs) = (spec(AUTO), inv(2), builtin_specs());
        let st = decide(&input(&sp, &i, &specs, None, None));
        let c = st.selected.clone().unwrap();
        assert_eq!((c.group_size, c.replicas, c.spans_cards), (4, 4, false));
        assert_eq!(c.cards.len(), 4);
        assert!(c.rationale.contains("1순위"));
        assert_eq!(st.conditions[0].status, "True");
        assert_eq!(st.spec_key, spec_key(&sp));
    }

    #[test]
    fn selection_is_sticky_until_spec_key_changes() {
        let (sp, specs) = (spec(AUTO), builtin_specs());
        let first = decide(&input(&sp, &inv(2), &specs, None, None));
        // 재고가 완전히 바뀌어도(1노드) 같은 지문이면 선택 유지.
        let again = decide(&input(&sp, &inv(1), &specs, Some(&first), None));
        assert_eq!(again.selected, first.selected);
        // replicas(상한)는 지문에 포함 → 재계획, 개정 번호는 유지.
        let mut changed = sp.clone();
        changed.replicas = 2;
        let re = decide(&input(&changed, &inv(2), &specs, Some(&first), None));
        assert_eq!(re.selected.as_ref().unwrap().replicas, 2);
        assert_eq!(re.revision, first.revision);
        // 지문이 달라지면 실패 이력도 초기화.
        let mut failed = first.clone();
        failed.failed_sizes = vec![4];
        let re2 = decide(&input(&changed, &inv(2), &specs, Some(&failed), None));
        assert!(re2.failed_sizes.is_empty());
    }

    #[test]
    fn warmup_failure_moves_to_next_candidate_then_exhausts() {
        let (sp, i, specs) = (spec(AUTO), inv(2), builtin_specs());
        let s1 = decide(&input(&sp, &i, &specs, None, None));
        assert_eq!(s1.selected.as_ref().unwrap().group_size, 4);
        let s2 = decide(&input(
            &sp,
            &i,
            &specs,
            Some(&s1),
            Some(WarmupOutcome::Failed("OOM".into())),
        ));
        assert_eq!(s2.selected.as_ref().unwrap().group_size, 8);
        assert_eq!(s2.failed_sizes, vec![4]);
        assert!(s2.attempts[0].outcome.contains("OOM"));
        let s3 = decide(&input(
            &sp,
            &i,
            &specs,
            Some(&s2),
            Some(WarmupOutcome::Failed("OOM".into())),
        ));
        assert_eq!(s3.selected.as_ref().unwrap().group_size, 16);
        let s4 = decide(&input(
            &sp,
            &i,
            &specs,
            Some(&s3),
            Some(WarmupOutcome::Failed("OOM".into())),
        ));
        assert!(s4.selected.is_none());
        assert!(s4.message.as_ref().unwrap().contains("exhausted"), "{:?}", s4.message);
        assert_eq!(s4.conditions[0].status, "False");
        // 소진은 안정: 다시 결정해도 같은 상태.
        assert_eq!(decide(&input(&sp, &i, &specs, Some(&s4), None)), s4);
    }

    #[test]
    fn warmup_success_is_recorded_once_with_measure() {
        let (sp, i, specs) = (spec(AUTO), inv(2), builtin_specs());
        let s1 = decide(&input(&sp, &i, &specs, None, None));
        let m = Some(Measure {
            ttft_ms: 310.0,
            itl_ms: 22.5,
        });
        let s2 = decide(&input(
            &sp,
            &i,
            &specs,
            Some(&s1),
            Some(WarmupOutcome::Succeeded(m.clone())),
        ));
        let s3 = decide(&input(&sp, &i, &specs, Some(&s2), Some(WarmupOutcome::Succeeded(m))));
        assert_eq!(s3.attempts.len(), 1);
        assert_eq!(s3.attempts[0].warmup_ttft_ms, Some(310.0));
        assert_eq!(s3.attempts[0].outcome, "warm-up ok");
    }

    #[test]
    fn parses_termination_message() {
        assert_eq!(
            parse_measure("ttft_ms=310.5 itl_ms=22.25"),
            Some(Measure {
                ttft_ms: 310.5,
                itl_ms: 22.25
            })
        );
        assert_eq!(parse_measure("itl_ms=1"), None);
        assert_eq!(parse_measure("garbage"), None);
    }

    #[test]
    fn no_candidate_reports_reasons() {
        let (sp, specs) = (spec(AUTO), builtin_specs());
        let st = decide(&input(&sp, &Inventory::default(), &specs, None, None));
        assert!(st.selected.is_none());
        let m = st.message.unwrap();
        assert!(m.contains("no placement candidate") && m.contains("재고 없음"), "{m}");
    }

    #[test]
    fn cr13_transformers_is_limited_to_one_chip() {
        let y = AUTO
            .replace("RBLN-CA25", "RBLN-CR13")
            .replace("paramsB: 32", "paramsB: 20");
        let sp = spec(&y);
        let i = build_inventory(&[fx::slice("n1", "RBLN-CR13", 4, 1, false)], &[], &builtin_specs());
        let st = decide(&input(&sp, &i, &builtin_specs(), None, None));
        assert_eq!(st.selected.unwrap().group_size, 1);
        assert_eq!(forced_excludes(&sp), vec![2, 4, 8, 16, 32]);
    }

    #[test]
    fn effective_spec_overrides_devices_replicas_and_cr13_parallelism() {
        let sp = spec(AUTO);
        let choice = PlacementChoice {
            product: "RBLN-CA25".into(),
            group_size: 8,
            replicas: 2,
            spans_cards: true,
            cards: vec!["a".into(), "b".into()],
            nodes: vec!["n1".into()],
            rationale: String::new(),
        };
        let e = effective_spec(&sp, &choice);
        assert_eq!(
            (e.npu.devices_per_replica, e.replicas, e.engine.parallelism),
            (8, 2, None)
        );
        let cr13 = spec(
            &AUTO
                .replace("RBLN-CA25", "RBLN-CR13")
                .replace("modelImpl: transformers", "modelImpl: vllm"),
        );
        let e = effective_spec(&cr13, &choice);
        assert_eq!(e.engine.parallelism.unwrap().tensor, 8);
        // 핀 해시는 카드 순서와 무관하고 카드가 다르면 달라진다.
        let mut c2 = choice.clone();
        c2.cards.reverse();
        assert_eq!(pin_hash(&choice), pin_hash(&c2));
        c2.cards = vec!["a".into(), "c".into()];
        assert_ne!(pin_hash(&choice), pin_hash(&c2));
    }

    #[test]
    fn validate_auto_table() {
        assert!(validate_auto(&spec(AUTO)).is_empty());
        let mut manual = spec(AUTO);
        manual.placement = None;
        assert!(validate_auto(&manual).is_empty());
        for (y, needle) in [
            (
                AUTO.replace(
                    "  profile: { paramsB: 32, weightDtype: int8, kvBytesPerToken: 262144, minConcurrentSeqs: 4 }\n",
                    "",
                ),
                "profile is required",
            ),
            (AUTO.replace("paramsB: 32", "paramsB: 0"), "paramsB"),
            (
                AUTO.replace("kvBytesPerToken: 262144", "kvBytesPerToken: 0"),
                "kvBytesPerToken",
            ),
            (
                AUTO.replace("objective: throughput", "objective: throughput\n  maxReplicas: 0"),
                "maxReplicas",
            ),
            (
                AUTO.replace("maxNumSeqs: 4 }", "maxNumSeqs: 4, parallelism: { tensor: 2 } }"),
                "parallelism",
            ),
        ] {
            let e = validate_auto(&spec(&y)).join(";");
            assert!(e.contains(needle), "{needle}: {e}");
        }
    }

    fn selected(cards: &[&str], replicas: u32) -> PlacementStatus {
        PlacementStatus {
            spec_key: "k".into(),
            revision: 1,
            selected: Some(PlacementChoice {
                product: "RBLN-CA25".into(),
                group_size: 4,
                replicas,
                spans_cards: false,
                cards: cards.iter().map(|s| s.to_string()).collect(),
                nodes: vec!["n1".into()],
                rationale: "r".into(),
            }),
            ..PlacementStatus::default()
        }
    }

    #[test]
    fn move_acceptance_rails() {
        let i = inv(2);
        let me = "ns.exaone";
        let mv = |rev, cards: &[&str]| MoveRequest {
            revision: rev,
            cards: cards.iter().map(|s| s.to_string()).collect(),
        };
        // 단일 replica: 겹치지 않는 목적지만.
        let one = selected(&["n1-card0"], 1);
        assert_eq!(accept_move(&one, &mv(1, &["n2-card0"]), &i, me), MoveVerdict::Ignored);
        let MoveVerdict::Accepted(n) = accept_move(&one, &mv(2, &["n2-card0"]), &i, me) else {
            panic!()
        };
        assert_eq!((n.revision, n.moving), (2, true));
        assert_eq!(n.selected.unwrap().nodes, vec!["n2".to_string()]);
        // replica 2: 카드 한 장만 교체(겹침)는 최소 가용 replica가 남으므로 허용.
        let two = selected(&["n1-card0", "n1-card1"], 2);
        assert!(matches!(
            accept_move(&two, &mv(2, &["n1-card1", "n2-card0"]), &i, me),
            MoveVerdict::Accepted(_)
        ));
        // 단일 replica 겹침·카드 수 변경·없는 카드·이동 중·선택 없음은 거절.
        let reject = |st: &PlacementStatus, r: MoveRequest| match accept_move(st, &r, &i, me) {
            MoveVerdict::Rejected(m) => m,
            v => panic!("{v:?}"),
        };
        assert!(
            reject(
                &selected(&["n1-card0", "n1-card1"], 1),
                mv(2, &["n1-card1", "n2-card0"])
            )
            .contains("single replica")
        );
        assert!(reject(&two, mv(2, &["n2-card0"])).contains("card count"));
        assert!(reject(&one, mv(2, &["nope"])).contains("not in"));
        let mut moving = one.clone();
        moving.moving = true;
        assert!(reject(&moving, mv(2, &["n2-card0"])).contains("in progress"));
        assert!(reject(&PlacementStatus::default(), mv(2, &["n2-card0"])).contains("no current"));
    }

    #[test]
    fn move_rejects_busy_destination() {
        let i = build_inventory(
            &[fx::slice("n1", "RBLN-CA25", 2, 4, true)],
            &[fx::claim("ns", "x", "n1", &["rbln4"], None)],
            &builtin_specs(),
        );
        let st = selected(&["n1-card0"], 1);
        let r = MoveRequest {
            revision: 2,
            cards: vec!["n1-card1".into()],
        };
        assert!(matches!(accept_move(&st, &r, &i, "ns.exaone"), MoveVerdict::Rejected(m) if m.contains("not free")));
    }
}
