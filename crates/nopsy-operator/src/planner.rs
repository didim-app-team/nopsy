//! 배치 플래너(M7.2): 재고 + 모델 프로파일 + 목표 → 순위가 매겨진 후보. 순수 함수(ARCHITECTURE.md §3.10).
//!
//! 규칙: (1) 카드 경계는 지킨다 — 카드 분할 금지 제품은 카드 단위 이상의 그룹만. (2) 메모리에 맞는 그룹만 후보.
//! (3) 카드를 넘는 그룹(`spans_cards`)은 카드 안에서 끝나는 후보보다 앞서지 않는다. (4) 재고 선택은 best-fit —
//! 이미 일부 쓰는 카드·노드부터 채워 큰 그룹용 빈 카드를 보존한다.

use crate::crd::{ModelProfile, Objective, WeightDtype};
use crate::inventory::{Inventory, NodeInv, ProductSpec};

/// RSD 그룹 크기(RBLN_NPUS_PER_DEVICE 허용값).
pub const GROUP_SIZES: [u32; 6] = [1, 2, 4, 8, 16, 32];
/// 장치 메모리 중 런타임·활성화 몫(가정): 가중치+KV가 장치 메모리의 이 비율 이하여야 한다.
pub const USABLE_FRACTION: f64 = 0.9;

const GIB: f64 = 1_073_741_824.0;

pub struct PlanInput<'a> {
    /// 재계획 시 자기 인스턴스가 쥔 장치는 빈 것으로 본다(`<ns>.<cr>`).
    pub instance: &'a str,
    pub profile: &'a ModelProfile,
    pub max_model_len: u32,
    pub objective: Objective,
    pub max_replicas: u32,
    /// 지정하면 이 제품만 본다.
    pub product: Option<&'a str>,
    pub specs: &'a [ProductSpec],
    pub inventory: &'a Inventory,
    /// Warm-up 실패로 제외할 그룹 크기.
    pub exclude_sizes: &'a [u32],
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub product: String,
    pub group_size: u32,
    pub spans_cards: bool,
    pub replicas: u32,
    /// 사용할 카드(`sid`), 정렬·중복 제거.
    pub cards: Vec<String>,
    pub nodes: Vec<String>,
    pub weights_gib: f64,
    pub kv_gib: f64,
    pub headroom_gib: f64,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rejection {
    pub product: String,
    pub group_size: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanResult {
    pub candidates: Vec<Candidate>,
    pub rejections: Vec<Rejection>,
}

pub fn dtype_bytes(d: WeightDtype) -> f64 {
    match d {
        WeightDtype::Fp16 | WeightDtype::Bf16 => 2.0,
        WeightDtype::Int8 | WeightDtype::Fp8 => 1.0,
    }
}

pub fn weights_gib(p: &ModelProfile) -> f64 {
    p.params_b * 1e9 * dtype_bytes(p.weight_dtype) / GIB
}

pub fn kv_gib(p: &ModelProfile, max_model_len: u32) -> f64 {
    p.kv_bytes_per_token as f64 * f64::from(max_model_len) * f64::from(p.min_concurrent_seqs.max(1)) / GIB
}

/// 한 replica가 쓸 슬롯: (노드, 사용 카드 sid들).
type Slot = (String, Vec<String>);

/// best-fit으로 최대 `want`개 슬롯을 고른다.
fn select_slots(node_list: &[&NodeInv], g: u32, me: &str, want: u32) -> Vec<Slot> {
    let mut slots: Vec<Slot> = Vec::new();
    if want == 0 {
        return slots;
    }
    let Some(first) = node_list.first() else { return slots };
    let dpc = first.devices_per_card;
    if g <= dpc {
        // 카드 안 그룹: 빈 칸이 적은(= 이미 많이 쓰는) 카드부터.
        let mut cards: Vec<(usize, &str, &str)> = Vec::new();
        for n in node_list {
            for c in &n.cards {
                let free = c.free_for(me);
                if free >= g as usize {
                    cards.push((free, n.name.as_str(), c.sid.as_str()));
                }
            }
        }
        cards.sort();
        for (free, node, sid) in cards {
            for _ in 0..(free / g as usize) {
                if slots.len() as u32 >= want {
                    return slots;
                }
                slots.push((node.to_string(), vec![sid.to_string()]));
            }
        }
    } else {
        // 카드를 넘는 그룹: 같은 노드의 완전히 빈 카드 k장. 빈 카드가 적은 노드부터.
        let k = (g / dpc) as usize;
        let mut nodes: Vec<(usize, &str, Vec<&str>)> = Vec::new();
        for n in node_list {
            let whole: Vec<&str> = n
                .cards
                .iter()
                .filter(|c| c.free_for(me) == dpc as usize)
                .map(|c| c.sid.as_str())
                .collect();
            if whole.len() >= k {
                nodes.push((whole.len(), n.name.as_str(), whole));
            }
        }
        nodes.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        for (_, node, whole) in nodes {
            for chunk in whole.chunks_exact(k) {
                if slots.len() as u32 >= want {
                    return slots;
                }
                slots.push((node.to_string(), chunk.iter().map(|s| s.to_string()).collect()));
            }
        }
    }
    slots
}

fn rank_key(c: &Candidate, o: Objective) -> (u8, i64, i64, i64, String) {
    let spans = u8::from(c.spans_cards);
    let reps = i64::from(c.replicas);
    let g = i64::from(c.group_size);
    match o {
        // 처리량: 카드 경계 → replica 많이 → 작은 그룹(칩 절약).
        Objective::Throughput => (spans, -reps, g, 0, c.product.clone()),
        // 지연: 카드 경계 → 큰 그룹 → replica 많이.
        Objective::Latency => (spans, -g, -reps, 0, c.product.clone()),
    }
}

/// 제품 규칙상 쓸 수 없는 그룹 크기면 사유.
fn size_rule(ps: &ProductSpec, g: u32) -> Option<String> {
    let dpc = ps.devices_per_card;
    if g < ps.min_group() {
        Some(format!("카드 분할 금지: 그룹 최소 {}", ps.min_group()))
    } else if g > dpc && !g.is_multiple_of(dpc) {
        Some(format!("그룹 {g}은 카드당 장치 {dpc}의 배수가 아님"))
    } else if g < dpc && !dpc.is_multiple_of(g) {
        Some(format!("그룹 {g}은 카드당 장치 {dpc}의 약수가 아님"))
    } else {
        None
    }
}

/// 재고와 무관하게 크기 규칙·메모리만으로 맞는 가장 작은 그룹 크기(재배치로 확보해야 할 크기 산정용).
pub fn min_fit_group(
    profile: &ModelProfile,
    max_model_len: u32,
    ps: &ProductSpec,
    device_memory_gib: f64,
    exclude_sizes: &[u32],
) -> Option<u32> {
    if !ps.dtypes.contains(&profile.weight_dtype) {
        return None;
    }
    let need = weights_gib(profile) + kv_gib(profile, max_model_len);
    GROUP_SIZES.into_iter().find(|g| {
        size_rule(ps, *g).is_none()
            && !exclude_sizes.contains(g)
            && need <= f64::from(*g) * device_memory_gib * USABLE_FRACTION
    })
}

pub fn plan(input: &PlanInput<'_>) -> PlanResult {
    let mut out = PlanResult::default();
    let w = weights_gib(input.profile);
    let kv = kv_gib(input.profile, input.max_model_len);
    let need = w + kv;
    let mut products: Vec<&ProductSpec> = input
        .specs
        .iter()
        .filter(|s| input.product.is_none_or(|p| p == s.product))
        .collect();
    products.sort_by(|a, b| a.product.cmp(&b.product));
    for ps in products {
        let nodes: Vec<&NodeInv> = input.inventory.nodes_of(&ps.product).collect();
        let reject = |out: &mut PlanResult, g: u32, why: String| {
            out.rejections.push(Rejection {
                product: ps.product.clone(),
                group_size: g,
                reason: why,
            });
        };
        if nodes.is_empty() {
            reject(&mut out, 0, format!("{} 재고 없음", ps.product));
            continue;
        }
        if !ps.dtypes.contains(&input.profile.weight_dtype) {
            reject(
                &mut out,
                0,
                format!(
                    "{} 는 {:?} 가중치를 지원하지 않음",
                    ps.product, input.profile.weight_dtype
                ),
            );
            continue;
        }
        let mem = nodes[0].device_memory_gib;
        let dpc = ps.devices_per_card;
        for g in GROUP_SIZES {
            if let Some(why) = size_rule(ps, g) {
                reject(&mut out, g, why);
                continue;
            }
            if input.exclude_sizes.contains(&g) {
                reject(&mut out, g, "Warm-up 실패로 제외".into());
                continue;
            }
            let usable = f64::from(g) * mem * USABLE_FRACTION;
            if need > usable {
                reject(
                    &mut out,
                    g,
                    format!("메모리 부족: 가중치 {w:.1} + KV {kv:.1} = {need:.1} GiB > 사용 가능 {usable:.1} GiB"),
                );
                continue;
            }
            let slots = select_slots(&nodes, g, input.instance, input.max_replicas.max(1));
            if slots.is_empty() {
                reject(&mut out, g, "재고 부족: 빈 그룹을 만들 수 없음".into());
                continue;
            }
            let mut cards: Vec<String> = slots.iter().flat_map(|s| s.1.clone()).collect();
            cards.sort();
            cards.dedup();
            let mut node_names: Vec<String> = slots.iter().map(|s| s.0.clone()).collect();
            node_names.sort();
            node_names.dedup();
            let spans = g > dpc;
            let replicas = slots.len() as u32;
            out.candidates.push(Candidate {
                product: ps.product.clone(),
                group_size: g,
                spans_cards: spans,
                replicas,
                headroom_gib: usable - need,
                weights_gib: w,
                kv_gib: kv,
                rationale: format!(
                    "{} 그룹 {g}칩{} × {replicas} replica, 노드 {}개·카드 {}장, 여유 {:.1} GiB",
                    ps.product,
                    if spans { "(카드 경유)" } else { "(카드 내)" },
                    node_names.len(),
                    cards.len(),
                    usable - need
                ),
                cards,
                nodes: node_names,
            });
        }
    }
    out.candidates.sort_by_key(|a| rank_key(a, input.objective));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::{build_inventory, builtin_specs, tests as fx};

    fn profile(params_b: f64, dt: WeightDtype, kv_per_tok: u64) -> ModelProfile {
        ModelProfile {
            params_b,
            weight_dtype: dt,
            kv_bytes_per_token: kv_per_tok,
            min_concurrent_seqs: 4,
        }
    }

    fn two_nodes() -> Inventory {
        build_inventory(
            &[
                fx::slice("n1", "RBLN-CA25", 4, 4, true),
                fx::slice("n2", "RBLN-CA25", 4, 4, true),
            ],
            &[],
            &builtin_specs(),
        )
    }

    fn run(
        p: &ModelProfile,
        objective: Objective,
        max_replicas: u32,
        inv: &Inventory,
        specs: &[ProductSpec],
        exclude: &[u32],
    ) -> PlanResult {
        plan(&PlanInput {
            instance: "ns.m",
            profile: p,
            max_model_len: 8192,
            objective,
            max_replicas,
            product: Some("RBLN-CA25"),
            specs,
            inventory: inv,
            exclude_sizes: exclude,
        })
    }

    #[test]
    fn memory_formula() {
        let p = profile(32.0, WeightDtype::Int8, 262_144);
        assert!((weights_gib(&p) - 29.80).abs() < 0.01);
        assert!((kv_gib(&p, 8192) - 8.0).abs() < 1e-9); // 256KiB × 8192 × 4 seq
    }

    #[test]
    fn small_models_use_one_card_per_replica_at_most_replicas() {
        let inv = two_nodes();
        for (b, kv) in [(7.0, 131_072), (14.0, 163_840)] {
            let r = run(
                &profile(b, WeightDtype::Fp16, kv),
                Objective::Throughput,
                8,
                &inv,
                &builtin_specs(),
                &[],
            );
            let top = &r.candidates[0];
            assert_eq!(
                (top.group_size, top.spans_cards, top.replicas),
                (4, false, 8),
                "{b}B: {r:?}"
            );
            assert_eq!(top.cards.len(), 8);
            // 카드 분할 금지: 1·2칩은 후보에서 빠지고 사유가 남는다.
            assert!(
                r.rejections
                    .iter()
                    .any(|x| x.group_size == 1 && x.reason.contains("카드 분할 금지"))
            );
        }
    }

    #[test]
    fn int8_32b_fits_one_card_but_fp16_32b_needs_two_cards() {
        let inv = two_nodes();
        let i8 = run(
            &profile(32.0, WeightDtype::Int8, 262_144),
            Objective::Throughput,
            8,
            &inv,
            &builtin_specs(),
            &[],
        );
        assert_eq!((i8.candidates[0].group_size, i8.candidates[0].replicas), (4, 8));
        // 같은 장치로 INT8이 FP16보다 처음부터 카드 1장에 들어간다.
        let f16 = run(
            &profile(32.0, WeightDtype::Fp16, 262_144),
            Objective::Throughput,
            8,
            &inv,
            &builtin_specs(),
            &[],
        );
        let top = &f16.candidates[0];
        assert_eq!((top.group_size, top.spans_cards, top.replicas), (8, true, 4));
        assert!(
            f16.rejections
                .iter()
                .any(|x| x.group_size == 4 && x.reason.contains("메모리 부족"))
        );
        // 카드를 넘는 후보는 항상 카드 내 후보 뒤.
        let o = run(
            &profile(32.0, WeightDtype::Int8, 262_144),
            Objective::Latency,
            8,
            &inv,
            &builtin_specs(),
            &[],
        );
        let first_span = o.candidates.iter().position(|c| c.spans_cards).unwrap();
        assert!(o.candidates[..first_span].iter().all(|c| !c.spans_cards));
        assert_eq!(o.candidates[0].group_size, 4);
    }

    #[test]
    fn objective_changes_order_only_among_same_boundary() {
        let mut specs = builtin_specs();
        specs[0].allow_card_split = true; // CA25 칩 단위 분할 허용 override
        let inv = two_nodes();
        let p = profile(7.0, WeightDtype::Int8, 131_072); // 6.5 GiB + 2 GiB
        let t = run(&p, Objective::Throughput, 32, &inv, &specs, &[]);
        assert_eq!((t.candidates[0].group_size, t.candidates[0].replicas), (1, 32));
        let l = run(&p, Objective::Latency, 32, &inv, &specs, &[]);
        assert_eq!(l.candidates[0].group_size, 4); // 카드 안에서 가장 큰 그룹
        assert!(!l.candidates[0].spans_cards);
    }

    #[test]
    fn exhausted_inventory_returns_rejections_with_reasons() {
        let inv = two_nodes();
        // 70B fp16 = 130 GiB > 어떤 4칩 그룹도(57.6) · 8칩(115.2) · 16칩(230) 중 16칩만 가능하나 한 노드는 16칩뿐 → OK
        let r = run(
            &profile(70.0, WeightDtype::Fp16, 327_680),
            Objective::Throughput,
            1,
            &inv,
            &builtin_specs(),
            &[],
        );
        assert_eq!(r.candidates[0].group_size, 16);
        // 재고(한 노드 16칩)보다 큰 모델 → 후보 없음, 사유 존재.
        let r = run(
            &profile(400.0, WeightDtype::Fp16, 327_680),
            Objective::Throughput,
            1,
            &inv,
            &builtin_specs(),
            &[],
        );
        assert!(r.candidates.is_empty());
        assert!(r.rejections.iter().all(|x| !x.reason.is_empty()));
        // 빈 재고.
        let empty = Inventory::default();
        let r = run(
            &profile(7.0, WeightDtype::Fp16, 131_072),
            Objective::Throughput,
            1,
            &empty,
            &builtin_specs(),
            &[],
        );
        assert!(r.candidates.is_empty() && r.rejections[0].reason.contains("재고 없음"));
    }

    #[test]
    fn unsupported_dtype_is_rejected() {
        let inv = two_nodes();
        let r = run(
            &profile(7.0, WeightDtype::Fp8, 131_072),
            Objective::Throughput,
            1,
            &inv,
            &builtin_specs(),
            &[],
        );
        assert!(r.candidates.is_empty());
        assert!(r.rejections[0].reason.contains("지원하지 않음"));
    }

    #[test]
    fn failed_warmup_sizes_are_excluded_and_next_candidate_wins() {
        let inv = two_nodes();
        let p = profile(32.0, WeightDtype::Int8, 262_144);
        let r = run(&p, Objective::Throughput, 2, &inv, &builtin_specs(), &[4]);
        assert_eq!(r.candidates[0].group_size, 8);
        assert!(
            r.rejections
                .iter()
                .any(|x| x.group_size == 4 && x.reason.contains("Warm-up"))
        );
    }

    #[test]
    fn best_fit_fills_partially_used_cards_first_and_keeps_whole_cards() {
        // n1: card0은 다른 워크로드가 2칩 사용 → 남은 2칩. 분할 허용 override에서 2칩 그룹은 그 카드에 먼저 들어가야 한다.
        let mut specs = builtin_specs();
        specs[0].allow_card_split = true;
        let inv = build_inventory(
            &[fx::slice("n1", "RBLN-CA25", 2, 4, true)],
            &[fx::claim("ns", "ext", "n1", &["rbln0", "rbln1"], None)],
            &specs,
        );
        let r = run(
            &profile(7.0, WeightDtype::Int8, 131_072),
            Objective::Throughput,
            1,
            &inv,
            &specs,
            &[],
        );
        // 처리량 1순위는 1칩이지만 replica 1개 → 이미 쓰는 card0 (남은 2칩)에 배치.
        let top = &r.candidates[0];
        assert_eq!(
            (top.group_size, top.cards.as_slice()),
            (1, ["n1-card0".to_string()].as_slice())
        );
        // 카드를 넘는 그룹은 완전히 빈 카드만: card0 부분 사용 → 8칩(카드 2장) 불가.
        assert!(
            r.rejections
                .iter()
                .any(|x| x.group_size == 8 && x.reason.contains("재고 부족"))
        );
    }

    #[test]
    fn replan_treats_own_devices_as_free_and_others_as_busy() {
        let inv = build_inventory(
            &[fx::slice("n1", "RBLN-CA25", 2, 4, true)],
            &[
                fx::claim("ns", "mine", "n1", &["rbln0", "rbln1", "rbln2", "rbln3"], Some("ns.m")),
                fx::claim(
                    "ns",
                    "theirs",
                    "n1",
                    &["rbln4", "rbln5", "rbln6", "rbln7"],
                    Some("ns.other"),
                ),
            ],
            &builtin_specs(),
        );
        let r = run(
            &profile(7.0, WeightDtype::Fp16, 131_072),
            Objective::Throughput,
            2,
            &inv,
            &builtin_specs(),
            &[],
        );
        assert_eq!(r.candidates[0].replicas, 1);
        assert_eq!(r.candidates[0].cards, vec!["n1-card0".to_string()]);
    }

    #[test]
    fn cr13_cross_card_groups_stay_on_one_node() {
        let inv = build_inventory(
            &[
                fx::slice("n1", "RBLN-CR13", 1, 1, false),
                fx::slice("n2", "RBLN-CR13", 2, 1, false),
            ],
            &[],
            &builtin_specs(),
        );
        // 140 GiB × 0.9 = 126 < 200 → 1장 불가, 2장 그룹은 카드 2장짜리 노드(n2)에만.
        let r = plan(&PlanInput {
            instance: "ns.m",
            profile: &profile(100.0, WeightDtype::Fp16, 327_680),
            max_model_len: 8192,
            objective: Objective::Throughput,
            max_replicas: 4,
            product: Some("RBLN-CR13"),
            specs: &builtin_specs(),
            inventory: &inv,
            exclude_sizes: &[],
        });
        let top = &r.candidates[0];
        assert_eq!(
            (top.group_size, top.replicas, top.nodes.as_slice()),
            (2, 1, ["n2".to_string()].as_slice())
        );
    }
}
