//! 조각모음 계획(M7.5). 순수 함수: 큰 모델이 후보 없음으로 대기 중이고 이동으로 해소될 수 있을 때만 최소 이동을 계획한다.
//!
//! 예방(best-fit)은 플래너가 맡는다. 여기서는 이동만 다룬다. 이동 실행은 대상 CR 어노테이션(`placement::MoveRequest`)을 거쳐
//! 새 카드에 먼저 띄운 뒤(make-before-break) 옛 Pod를 내리는 롤아웃을 쓴다.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::inventory::{CardInv, Inventory, NodeInv};

fn default_one_usize() -> usize {
    1
}
fn default_one_u32() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefragConfig {
    /// 관리자 스위치(기본 꺼짐: 계획만 보고하고 실행하지 않는다).
    #[serde(default)]
    pub enabled: bool,
    /// 한 번에 시작하는 이동 수 상한.
    #[serde(default = "default_one_usize")]
    pub max_moves: usize,
    /// 이동 중에도 모델별로 남겨야 하는 가용 replica 수.
    #[serde(default = "default_one_u32")]
    pub min_available: u32,
}

pub fn parse_and_validate_defrag(yaml: &str) -> Result<DefragConfig, Vec<String>> {
    let cfg: DefragConfig = serde_yaml::from_str(yaml).map_err(|e| vec![format!("defrag.yaml: {e}")])?;
    validate_defrag(&cfg)?;
    Ok(cfg)
}

pub fn validate_defrag(cfg: &DefragConfig) -> Result<(), Vec<String>> {
    let mut errs = Vec::new();
    if cfg.max_moves == 0 {
        errs.push("maxMoves must be >= 1".into());
    }
    if cfg.min_available == 0 {
        errs.push("minAvailable must be >= 1".into());
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

impl Default for DefragConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_moves: 1,
            min_available: 1,
        }
    }
}

/// 이동 후보가 될 수 있는 `auto` 인스턴스(현재 선택 요약).
#[derive(Debug, Clone, PartialEq)]
pub struct Movable {
    pub instance: String,
    pub product: String,
    pub group_size: u32,
    pub replicas: u32,
    pub cards: Vec<String>,
    pub spans_cards: bool,
    /// 이미 이동 중이면 건드리지 않는다.
    pub moving: bool,
}

/// 후보 없음으로 대기 중인 모델이 필요로 하는 자원.
#[derive(Debug, Clone, PartialEq)]
pub struct Waiting {
    pub instance: String,
    pub product: String,
    pub group_size: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Move {
    pub instance: String,
    pub from_card: String,
    pub from_node: String,
    pub to_card: String,
    pub to_node: String,
    /// 이동 후 이 인스턴스의 카드 집합.
    pub new_cards: Vec<String>,
}

/// 이동 계획. 비어 있으면 (비활성·이미 배치 가능·이득 없음·여유/안전장치 부족) 이동하지 않는다.
pub fn plan_moves(inv: &Inventory, w: &Waiting, movable: &[Movable], cfg: &DefragConfig) -> Vec<Move> {
    if !cfg.enabled || cfg.max_moves == 0 {
        return Vec::new();
    }
    let by_inst: BTreeMap<&str, &Movable> = movable
        .iter()
        .filter(|m| !m.moving && !m.spans_cards && m.product == w.product)
        .map(|m| (m.instance.as_str(), m))
        .collect();
    let nodes: Vec<&NodeInv> = inv.nodes_of(&w.product).collect();
    let Some(first) = nodes.first() else { return Vec::new() };
    let dpc = first.devices_per_card as usize;
    let k = ((w.group_size as usize).div_ceil(dpc)).max(1);
    let whole_free = |n: &NodeInv| n.cards.iter().filter(|c| c.free_for(&w.instance) == dpc).count();
    if nodes.iter().any(|n| whole_free(n) >= k) {
        return Vec::new(); // 이동 없이 배치 가능
    }
    let mut best: Option<Vec<Move>> = None;
    for a in &nodes {
        let deficit = k - whole_free(a);
        let clearable: Vec<&CardInv> = a
            .cards
            .iter()
            .filter(|c| c.free_for(&w.instance) != dpc && owners_movable(c, &by_inst))
            .collect();
        if clearable.len() < deficit {
            continue;
        }
        for combo in combinations(&clearable, deficit) {
            if let Some(mv) = assign(inv, &nodes, a, &combo, &by_inst, cfg, w, dpc)
                && mv.len() <= cfg.max_moves
                && best.as_ref().is_none_or(|b| mv.len() < b.len())
            {
                best = Some(mv);
            }
        }
    }
    best.unwrap_or_default()
}

fn owners_movable(c: &CardInv, by_inst: &BTreeMap<&str, &Movable>) -> bool {
    c.devices.iter().all(|d| match d.owner.as_deref() {
        None => true,
        Some(o) => by_inst.get(o).is_some_and(|m| m.cards.contains(&c.sid)),
    })
}

fn combinations<'a, T>(items: &[&'a T], k: usize) -> Vec<Vec<&'a T>> {
    if k == 0 {
        return vec![Vec::new()];
    }
    if items.len() < k {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (i, it) in items.iter().enumerate() {
        for mut rest in combinations(&items[i + 1..], k - 1) {
            rest.insert(0, *it);
            out.push(rest);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn assign(
    _inv: &Inventory,
    nodes: &[&NodeInv],
    a: &NodeInv,
    clear: &[&CardInv],
    by_inst: &BTreeMap<&str, &Movable>,
    cfg: &DefragConfig,
    w: &Waiting,
    dpc: usize,
) -> Option<Vec<Move>> {
    // 비울 카드의 소유 인스턴스(이동 1회씩): 인스턴스마다 한 장만 옮길 수 있다.
    let mut jobs: Vec<(&Movable, &CardInv, usize)> = Vec::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for c in clear {
        let mut owners: BTreeMap<&str, usize> = BTreeMap::new();
        for d in &c.devices {
            if let Some(o) = d.owner.as_deref() {
                *owners.entry(o).or_default() += 1;
            }
        }
        for (o, n) in owners {
            if !seen.insert(o) {
                return None; // 같은 인스턴스를 두 번 옮길 수 없다
            }
            jobs.push((by_inst[o], c, n));
        }
    }
    // 목적지 후보: 비울 카드·A의 완전히 빈 카드(= 대기 모델 몫)를 제외한 카드. 일부 쓰는 카드(best-fit) 먼저.
    let cleared: BTreeSet<&str> = clear.iter().map(|c| c.sid.as_str()).collect();
    let mut free: Vec<(usize, String, String, String)> = Vec::new(); // (빈 장치 수, node, sid, 정렬키)
    for n in nodes {
        for c in &n.cards {
            if cleared.contains(c.sid.as_str()) && n.name == a.name {
                continue;
            }
            let strictly_free = c.devices.iter().filter(|d| d.owner.is_none()).count();
            if n.name == a.name && c.free_for(&w.instance) == dpc {
                continue; // 대기 모델이 쓸 빈 카드는 건드리지 않는다
            }
            if strictly_free > 0 {
                free.push((strictly_free, n.name.clone(), c.sid.clone(), String::new()));
            }
        }
    }
    free.sort();
    let mut moves = Vec::new();
    for (m, from, n_dev) in jobs {
        // 비어 있는 카드가 아닌 곳 중 장치 수가 충분한 가장 꽉 찬 카드.
        let idx = free.iter().position(|(f, _, sid, _)| *f >= n_dev && *sid != from.sid)?;
        let (f, node, sid, key) = free.remove(idx);
        if f > n_dev {
            free.push((f - n_dev, node.clone(), sid.clone(), key));
            free.sort();
        }
        let mut new_cards: Vec<String> = m.cards.iter().filter(|c| **c != from.sid).cloned().collect();
        new_cards.push(sid.clone());
        new_cards.sort();
        new_cards.dedup();
        // 안전장치: 현재 카드와 겹치는 이동은 롤아웃 중 replica 1개가 내려가므로 최소 가용 replica를 지킬 때만 한다.
        let overlap = m.cards.iter().any(|c| new_cards.contains(c));
        if overlap && m.replicas.saturating_sub(1) < cfg.min_available {
            return None;
        }
        moves.push(Move {
            instance: m.instance.clone(),
            from_card: from.sid.clone(),
            from_node: a.name.clone(),
            to_card: sid,
            to_node: node,
            new_cards,
        });
    }
    moves.sort_by(|x, y| x.instance.cmp(&y.instance));
    Some(moves)
}

/// 조각화 지표: 제품별 `(전체 빈 장치, 부분 사용 카드에 갇힌 빈 장치, 완전히 빈 카드 수)`.
pub fn fragmentation(inv: &Inventory, product: &str) -> (usize, usize, usize) {
    let (mut free, mut stranded, mut whole) = (0, 0, 0);
    for n in inv.nodes_of(product) {
        for c in &n.cards {
            let f = c.devices.iter().filter(|d| d.owner.is_none()).count();
            free += f;
            if f == c.devices.len() {
                whole += 1;
            } else {
                stranded += f;
            }
        }
    }
    (free, stranded, whole)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crd::{ModelProfile, Objective, WeightDtype};
    use crate::inventory::{ProductSpec, build_inventory, builtin_specs, tests as fx};
    use crate::planner::{PlanInput, plan};

    fn split_specs() -> Vec<ProductSpec> {
        let mut s = builtin_specs();
        s[0].allow_card_split = true;
        s
    }

    fn on(on: bool) -> DefragConfig {
        DefragConfig {
            enabled: on,
            ..DefragConfig::default()
        }
    }

    /// `n1`에 카드 4장. 1칩 모델 m1..m4가 카드마다 1칩씩 흩어져 있다.
    fn scattered() -> (Inventory, Vec<Movable>) {
        let claims: Vec<_> = (0..4)
            .map(|i| {
                fx::claim(
                    "ns",
                    &format!("c{i}"),
                    "n1",
                    &[&format!("rbln{}", i * 4)],
                    Some(&format!("ns.m{i}")),
                )
            })
            .collect();
        let inv = build_inventory(&[fx::slice("n1", "RBLN-CA25", 4, 4, true)], &claims, &split_specs());
        let movable = (0..4)
            .map(|i| Movable {
                instance: format!("ns.m{i}"),
                product: "RBLN-CA25".into(),
                group_size: 1,
                replicas: 1,
                cards: vec![format!("n1-card{i}")],
                spans_cards: false,
                moving: false,
            })
            .collect();
        (inv, movable)
    }

    fn waiting() -> Waiting {
        Waiting {
            instance: "ns.big".into(),
            product: "RBLN-CA25".into(),
            group_size: 4,
        }
    }

    #[test]
    fn scattered_single_chip_models_are_consolidated_with_one_move() {
        let (inv, movable) = scattered();
        // 대기 모델: 완전히 빈 카드가 없어 배치 불가.
        assert_eq!(fragmentation(&inv, "RBLN-CA25"), (12, 12, 0));
        let mv = plan_moves(&inv, &waiting(), &movable, &on(true));
        assert_eq!(mv.len(), 1, "{mv:?}");
        let m = &mv[0];
        // 가장 꽉 찬(= 이미 쓰는) 카드로 합쳐 한 카드를 비운다. 같은 노드 안의 이동.
        assert_eq!((m.from_node.as_str(), m.to_node.as_str()), ("n1", "n1"));
        assert_ne!(m.from_card, m.to_card);
        assert_eq!(m.new_cards, vec![m.to_card.clone()]);
    }

    #[test]
    fn applying_the_move_makes_the_waiting_model_placeable() {
        let (inv, movable) = scattered();
        let mv = &plan_moves(&inv, &waiting(), &movable, &on(true))[0];
        // 이동 결과 재고: 이동한 인스턴스를 옮겨 새로 구성.
        let mut claims = Vec::new();
        for m in &movable {
            let sid = if m.instance == mv.instance {
                &mv.to_card
            } else {
                &m.cards[0]
            };
            let idx: usize = sid.trim_start_matches("n1-card").parse().unwrap();
            // 같은 카드에 이미 있는 장치 번호와 겹치지 않게 다음 빈 칸 선택.
            let n_before = claims.iter().filter(|(_, d): &&(String, usize)| *d / 4 == idx).count();
            claims.push((m.instance.clone(), idx * 4 + n_before));
        }
        let cl: Vec<_> = claims
            .iter()
            .enumerate()
            .map(|(i, (inst, dev))| fx::claim("ns", &format!("c{i}"), "n1", &[&format!("rbln{dev}")], Some(inst)))
            .collect();
        let after = build_inventory(&[fx::slice("n1", "RBLN-CA25", 4, 4, true)], &cl, &split_specs());
        let r = plan(&PlanInput {
            instance: "ns.big",
            profile: &ModelProfile {
                params_b: 7.0,
                weight_dtype: WeightDtype::Fp16,
                kv_bytes_per_token: 131_072,
                min_concurrent_seqs: 4,
            },
            max_model_len: 8192,
            objective: Objective::Throughput,
            max_replicas: 1,
            product: Some("RBLN-CA25"),
            specs: &split_specs(),
            inventory: &after,
            exclude_sizes: &[1, 2],
        });
        assert_eq!(r.candidates[0].group_size, 4, "{r:?}");
    }

    #[test]
    fn no_plan_without_benefit_capacity_or_permission() {
        let (inv, movable) = scattered();
        // 비활성 스위치.
        assert!(plan_moves(&inv, &waiting(), &movable, &on(false)).is_empty());
        // 이동 상한 0.
        assert!(
            plan_moves(
                &inv,
                &waiting(),
                &movable,
                &DefragConfig {
                    enabled: true,
                    max_moves: 0,
                    min_available: 1
                }
            )
            .is_empty()
        );
        // 이득 없음: 이미 빈 카드가 있으면 계획 없음.
        let free = build_inventory(&[fx::slice("n1", "RBLN-CA25", 5, 4, true)], &[], &split_specs());
        assert!(plan_moves(&free, &waiting(), &[], &on(true)).is_empty());
        // 여유 없음: 모든 카드가 꽉 차 목적지가 없다.
        let claims: Vec<_> = (0..4)
            .map(|i| {
                let devs: Vec<String> = (0..4).map(|d| format!("rbln{}", i * 4 + d)).collect();
                let refs: Vec<&str> = devs.iter().map(String::as_str).collect();
                fx::claim("ns", &format!("c{i}"), "n1", &refs, Some(&format!("ns.m{i}")))
            })
            .collect();
        let full = build_inventory(&[fx::slice("n1", "RBLN-CA25", 4, 4, true)], &claims, &split_specs());
        assert!(plan_moves(&full, &waiting(), &movable, &on(true)).is_empty());
        // 외부(소유 불명) 워크로드가 있는 카드는 옮길 수 없다.
        let ext: Vec<_> = (0..4)
            .map(|i| fx::claim("ns", &format!("c{i}"), "n1", &[&format!("rbln{}", i * 4)], None))
            .collect();
        let inv_ext = build_inventory(&[fx::slice("n1", "RBLN-CA25", 4, 4, true)], &ext, &split_specs());
        assert!(plan_moves(&inv_ext, &waiting(), &movable, &on(true)).is_empty());
        // 이동 중이거나 카드를 넘는 그룹은 대상이 아니다.
        let mut busy = movable.clone();
        busy.iter_mut().for_each(|m| m.moving = true);
        assert!(plan_moves(&inv, &waiting(), &busy, &on(true)).is_empty());
        let mut spans = movable.clone();
        spans.iter_mut().for_each(|m| m.spans_cards = true);
        assert!(plan_moves(&inv, &waiting(), &spans, &on(true)).is_empty());
    }

    #[test]
    fn move_count_is_capped_and_minimal() {
        // 2노드, 각 카드 2장에 1칩씩 흩어짐 + 대기 모델은 2카드(8칩) 그룹 → 한 노드의 카드 2장을 비워야 한다(이동 2).
        let claims: Vec<_> = (0..2)
            .map(|i| {
                fx::claim(
                    "ns",
                    &format!("c{i}"),
                    "n1",
                    &[&format!("rbln{}", i * 4)],
                    Some(&format!("ns.m{i}")),
                )
            })
            .collect();
        let inv = build_inventory(
            &[
                fx::slice("n1", "RBLN-CA25", 2, 4, true),
                fx::slice("n2", "RBLN-CA25", 2, 4, true),
            ],
            &claims,
            &split_specs(),
        );
        let movable: Vec<_> = (0..2)
            .map(|i| Movable {
                instance: format!("ns.m{i}"),
                product: "RBLN-CA25".into(),
                group_size: 1,
                replicas: 1,
                cards: vec![format!("n1-card{i}")],
                spans_cards: false,
                moving: false,
            })
            .collect();
        let w = Waiting {
            instance: "ns.big".into(),
            product: "RBLN-CA25".into(),
            group_size: 8,
        };
        // n2는 이미 카드 2장이 비어 있으므로 이동 없이 가능.
        assert!(plan_moves(&inv, &w, &movable, &on(true)).is_empty());
        // n2의 한 카드가 외부에 점유되면 n1을 비워야 한다: 이동 2, 목적지는 n2의 남은 카드.
        let mut c2 = claims.clone();
        c2.push(fx::claim("x", "ext", "n2", &["rbln0"], None));
        let inv2 = build_inventory(
            &[
                fx::slice("n1", "RBLN-CA25", 2, 4, true),
                fx::slice("n2", "RBLN-CA25", 2, 4, true),
            ],
            &c2,
            &split_specs(),
        );
        let mv = plan_moves(
            &inv2,
            &w,
            &movable,
            &DefragConfig {
                enabled: true,
                max_moves: 2,
                min_available: 1,
            },
        );
        assert_eq!(mv.len(), 2, "{mv:?}");
        assert!(mv.iter().all(|m| m.from_node == "n1"));
        assert!(plan_moves(&inv2, &w, &movable, &on(true)).is_empty(), "상한 1 < 필요 2");
    }

    #[test]
    fn min_available_blocks_overlapping_moves_for_few_replicas() {
        // m0은 replica 2: card0·card1에 1칩씩. card2는 외부가 가득 사용 → card0의 칩을 card1로 합쳐 card0을 비운다(겹치는 이동).
        let mut claims = vec![
            fx::claim("ns", "a", "n1", &["rbln0"], Some("ns.m0")),
            fx::claim("ns", "b", "n1", &["rbln4"], Some("ns.m0")),
        ];
        claims.push(fx::claim(
            "x",
            "ext",
            "n1",
            &["rbln8", "rbln9", "rbln10", "rbln11"],
            None,
        ));
        let inv = build_inventory(&[fx::slice("n1", "RBLN-CA25", 3, 4, true)], &claims, &split_specs());
        let mv = vec![Movable {
            instance: "ns.m0".into(),
            product: "RBLN-CA25".into(),
            group_size: 1,
            replicas: 2,
            cards: vec!["n1-card0".into(), "n1-card1".into()],
            spans_cards: false,
            moving: false,
        }];
        let ok = plan_moves(
            &inv,
            &waiting(),
            &mv,
            &DefragConfig {
                enabled: true,
                max_moves: 1,
                min_available: 1,
            },
        );
        assert_eq!(ok.len(), 1, "{ok:?}");
        assert_eq!(ok[0].new_cards.len(), 1);
        let blocked = plan_moves(
            &inv,
            &waiting(),
            &mv,
            &DefragConfig {
                enabled: true,
                max_moves: 1,
                min_available: 2,
            },
        );
        assert!(blocked.is_empty());
    }

    /// 같은 요청 순서(1칩 모델 4개)를 best-fit 플래너와 "가장 한가한 카드 우선(spread)" 기준선으로 배치해 비교한다.
    #[test]
    fn prevention_best_fit_scatters_less_than_spreading() {
        let specs = split_specs();
        let profile = ModelProfile {
            params_b: 3.0,
            weight_dtype: WeightDtype::Int8,
            kv_bytes_per_token: 65_536,
            min_concurrent_seqs: 1,
        };
        let slices = [fx::slice("n1", "RBLN-CA25", 4, 4, true)];
        let mut best_fit_claims = Vec::new();
        let mut spread_claims = Vec::new();
        for i in 0..4 {
            // best-fit(플래너)
            let inv = build_inventory(&slices, &best_fit_claims, &specs);
            let r = plan(&PlanInput {
                instance: &format!("ns.m{i}"),
                profile: &profile,
                max_model_len: 4096,
                objective: Objective::Throughput,
                max_replicas: 1,
                product: Some("RBLN-CA25"),
                specs: &specs,
                inventory: &inv,
                exclude_sizes: &[2, 4, 8, 16, 32],
            });
            let card = r.candidates[0].cards[0].clone();
            let n = &inv.nodes[0];
            let dev = n
                .card(&card)
                .unwrap()
                .devices
                .iter()
                .find(|d| d.owner.is_none())
                .unwrap()
                .name
                .clone();
            best_fit_claims.push(fx::claim(
                "ns",
                &format!("b{i}"),
                "n1",
                &[&dev],
                Some(&format!("ns.m{i}")),
            ));
            // 기준선: 빈 장치가 가장 많은 카드.
            let inv = build_inventory(&slices, &spread_claims, &specs);
            let n = &inv.nodes[0];
            let card = n
                .cards
                .iter()
                .max_by_key(|c| {
                    (
                        c.devices.iter().filter(|d| d.owner.is_none()).count(),
                        std::cmp::Reverse(c.sid.clone()),
                    )
                })
                .unwrap();
            let dev = card.devices.iter().find(|d| d.owner.is_none()).unwrap().name.clone();
            spread_claims.push(fx::claim(
                "ns",
                &format!("s{i}"),
                "n1",
                &[&dev],
                Some(&format!("ns.m{i}")),
            ));
        }
        let bf = fragmentation(&build_inventory(&slices, &best_fit_claims, &specs), "RBLN-CA25");
        let sp = fragmentation(&build_inventory(&slices, &spread_claims, &specs), "RBLN-CA25");
        assert_eq!(bf, (12, 0, 3), "best-fit: 한 카드에 모으고 빈 카드 3장 보존");
        assert_eq!(sp, (12, 12, 0), "spread: 빈 카드 없음 → 4칩 그룹 불가");
        assert!(bf.1 < sp.1 && bf.2 > sp.2);
    }
}
