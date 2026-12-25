//! 가속기 재고(M7.1): DRA `ResourceSlice`·`ResourceClaim` + 제품 사양표 → 노드 → 카드 → 장치.
//! 순수 함수이며 K8s API를 호출하지 않는다(ARCHITECTURE.md §1.11, §3.10).

use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::resource::v1::{Device, ResourceClaim, ResourceSlice};
use serde::{Deserialize, Serialize};

use crate::crd::WeightDtype;

/// Rebellions NPU DRA 드라이버 이름(= 속성 도메인 = DeviceClass 이름).
pub const DRIVER: &str = "npu.rebellions.ai";
/// 관리자가 제품 사양을 덮어쓰는 ConfigMap(같은 네임스페이스).
pub const SPECS_CONFIGMAP: &str = "nopsy-placement-specs";
pub const SPECS_KEY: &str = "products.yaml";
pub const DEFRAG_KEY: &str = "defrag.yaml";
/// 생성한 claim(템플릿)에 붙여 소유 인스턴스(`<ns>.<cr>`)를 식별한다.
pub const INSTANCE_LABEL: &str = "nopsy.ai/placement-instance";

/// 제품 사양표 항목. `RBLN-CA25` 값은 Rebellions 공식 문서 기준이며 슬라이스 `capacity`가 있으면 그 값이 우선한다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductSpec {
    pub product: String,
    pub devices_per_card: u32,
    /// 장치(칩) 하나의 메모리(GiB).
    pub device_memory_gib: f64,
    /// `false`면 카드 안의 장치를 여러 워크로드로 나누지 않는다(카드 단위 이상의 그룹만).
    #[serde(default)]
    pub allow_card_split: bool,
    pub dtypes: Vec<WeightDtype>,
}

impl ProductSpec {
    /// 플래너가 쓸 수 있는 최소 그룹 크기.
    pub fn min_group(&self) -> u32 {
        if self.allow_card_split {
            1
        } else {
            self.devices_per_card
        }
    }
}

pub fn builtin_specs() -> Vec<ProductSpec> {
    use WeightDtype::{Bf16, Fp8, Fp16, Int8};
    vec![
        ProductSpec {
            product: "RBLN-CA25".into(),
            devices_per_card: 4,
            device_memory_gib: 16.0,
            allow_card_split: false,
            dtypes: vec![Fp16, Bf16, Int8],
        },
        ProductSpec {
            product: "RBLN-CA22".into(),
            devices_per_card: 1,
            device_memory_gib: 16.0,
            allow_card_split: true,
            dtypes: vec![Fp16, Bf16, Int8],
        },
        ProductSpec {
            product: "RBLN-CR13".into(),
            devices_per_card: 1,
            device_memory_gib: 140.0,
            allow_card_split: true,
            dtypes: vec![Fp16, Bf16, Int8, Fp8],
        },
    ]
}

/// ConfigMap `products.yaml`(항목 목록)을 내장 사양표 위에 덮어쓴다(제품 이름 기준). 파싱 실패는 내장값을 유지한다.
pub fn merge_specs(base: Vec<ProductSpec>, overrides_yaml: Option<&str>) -> Vec<ProductSpec> {
    let Some(y) = overrides_yaml else { return base };
    let Ok(over) = serde_yaml::from_str::<Vec<ProductSpec>>(y) else {
        return base;
    };
    let mut map: BTreeMap<String, ProductSpec> = base.into_iter().map(|s| (s.product.clone(), s)).collect();
    for o in over {
        map.insert(o.product.clone(), o);
    }
    map.into_values().collect()
}

/// 사양표 목록을 파싱·검증한다(`admin` 사전 검증과 `operator`가 공유).
pub fn parse_and_validate_specs(yaml: &str) -> Result<Vec<ProductSpec>, Vec<String>> {
    let specs: Vec<ProductSpec> = serde_yaml::from_str(yaml).map_err(|e| vec![format!("products.yaml: {e}")])?;
    validate_specs(&specs)?;
    Ok(specs)
}

pub fn validate_specs(specs: &[ProductSpec]) -> Result<(), Vec<String>> {
    let mut errs = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, s) in specs.iter().enumerate() {
        let prod = s.product.trim();
        if prod.is_empty() {
            errs.push(format!("products[{i}].product must not be empty"));
        } else if !seen.insert(prod) {
            errs.push(format!("products[{i}].product `{prod}` is duplicate"));
        }
        if s.devices_per_card == 0 || !s.devices_per_card.is_power_of_two() {
            errs.push(format!(
                "products[{i}] ({}): devicesPerCard ({}) must be a power of two >= 1",
                s.product, s.devices_per_card
            ));
        }
        if !s.device_memory_gib.is_finite() || s.device_memory_gib <= 0.0 {
            errs.push(format!("products[{i}] ({}): deviceMemoryGib must be > 0", s.product));
        }
        if s.dtypes.is_empty() {
            errs.push(format!("products[{i}] ({}): dtypes must not be empty", s.product));
        }
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInv {
    pub name: String,
    /// 이 장치를 쓰는 인스턴스(`<ns>.<cr>` 또는 `external:<ns>/<claim>`). 비어 있으면 빈 장치.
    pub owner: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardInv {
    pub sid: String,
    pub devices: Vec<DeviceInv>,
}

/// 한 노드의 한 제품 묶음(혼합 노드는 제품별로 항목이 나뉜다).
#[derive(Debug, Clone, PartialEq)]
pub struct NodeInv {
    pub name: String,
    pub product: String,
    pub devices_per_card: u32,
    pub device_memory_gib: f64,
    pub cards: Vec<CardInv>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Inventory {
    pub nodes: Vec<NodeInv>,
    pub warnings: Vec<String>,
}

impl DeviceInv {
    /// `me`(자기 인스턴스)가 쓰는 장치는 재계획에서 빈 것으로 본다.
    pub fn is_free_for(&self, me: &str) -> bool {
        self.owner.as_deref().is_none_or(|o| o == me)
    }
}

impl CardInv {
    pub fn free_for(&self, me: &str) -> usize {
        self.devices.iter().filter(|d| d.is_free_for(me)).count()
    }
}

impl NodeInv {
    pub fn card(&self, sid: &str) -> Option<&CardInv> {
        self.cards.iter().find(|c| c.sid == sid)
    }
}

impl Inventory {
    pub fn nodes_of<'a>(&'a self, product: &'a str) -> impl Iterator<Item = &'a NodeInv> {
        self.nodes.iter().filter(move |n| n.product == product)
    }
}

fn attr(dev: &Device, name: &str) -> Option<String> {
    let a = dev.attributes.as_ref()?;
    let v = a.get(name).or_else(|| a.get(&format!("{DRIVER}/{name}")))?;
    v.string.clone()
}

/// `16Gi`·`16G`·`17179869184` 같은 수량을 GiB로.
pub fn quantity_gib(q: &str) -> Option<f64> {
    let q = q.trim();
    let (num, mult): (&str, f64) = [
        ("Ti", 1024.0),
        ("Gi", 1.0),
        ("Mi", 1.0 / 1024.0),
        ("Ki", 1.0 / (1024.0 * 1024.0)),
        ("T", 1e12 / 1_073_741_824.0),
        ("G", 1e9 / 1_073_741_824.0),
        ("M", 1e6 / 1_073_741_824.0),
        ("K", 1e3 / 1_073_741_824.0),
    ]
    .iter()
    .find_map(|(suf, m)| q.strip_suffix(suf).map(|n| (n, *m)))
    .unwrap_or((q, 1.0 / 1_073_741_824.0));
    num.parse::<f64>().ok().map(|n| n * mult)
}

fn capacity_gib(dev: &Device) -> Option<f64> {
    let c = dev.capacity.as_ref()?;
    let v = c.get("memory").or_else(|| c.get(&format!("{DRIVER}/memory")))?;
    quantity_gib(&v.value.0)
}

type CardMap = BTreeMap<String, Vec<DeviceInv>>;

/// 슬라이스·claim·사양표로 재고를 만든다. 사양표에 없는 제품과 카드를 식별할 수 없는 장치는 제외하고 경고한다.
pub fn build_inventory(slices: &[ResourceSlice], claims: &[ResourceClaim], specs: &[ProductSpec]) -> Inventory {
    let mut warnings = Vec::new();
    let mut groups: BTreeMap<(String, String), (f64, u32, CardMap)> = BTreeMap::new();
    let mut warned: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for s in slices.iter().filter(|s| s.spec.driver == DRIVER) {
        let node = s.spec.node_name.clone().unwrap_or_else(|| s.spec.pool.name.clone());
        for dev in s.spec.devices.iter().flatten() {
            let Some(product) = attr(dev, "productName") else {
                if warned.insert(format!("{node}/{}", dev.name)) {
                    warnings.push(format!("{node}/{}: productName 속성이 없어 제외", dev.name));
                }
                continue;
            };
            let Some(ps) = specs.iter().find(|p| p.product == product) else {
                if warned.insert(format!("product:{product}")) {
                    warnings.push(format!("제품 {product}: 사양표에 없어 배치 대상에서 제외"));
                }
                continue;
            };
            let sid = match attr(dev, "sid") {
                Some(s) => s,
                None if ps.devices_per_card == 1 => format!("{node}/{}", dev.name),
                None => {
                    if warned.insert(format!("sid:{node}:{product}")) {
                        warnings.push(format!(
                            "{node} {product}: 카드 식별 속성(sid)이 없어 카드 정렬 불가 — 장치 제외"
                        ));
                    }
                    continue;
                }
            };
            let mem = capacity_gib(dev).unwrap_or(ps.device_memory_gib);
            let e = groups
                .entry((node.clone(), product))
                .or_insert((mem, ps.devices_per_card, CardMap::new()));
            e.2.entry(sid).or_default().push(DeviceInv {
                name: dev.name.clone(),
                owner: None,
            });
        }
    }
    // 할당 표시: (node=pool, device) → 소유자.
    let mut owner: BTreeMap<(String, String), String> = BTreeMap::new();
    for c in claims {
        let Some(results) = c
            .status
            .as_ref()
            .and_then(|s| s.allocation.as_ref())
            .and_then(|a| a.devices.as_ref())
            .and_then(|d| d.results.as_ref())
        else {
            continue;
        };
        let who = c
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(INSTANCE_LABEL).cloned())
            .unwrap_or_else(|| {
                format!(
                    "external:{}/{}",
                    c.metadata.namespace.clone().unwrap_or_default(),
                    c.metadata.name.clone().unwrap_or_default()
                )
            });
        for r in results.iter().filter(|r| r.driver == DRIVER) {
            owner.insert((r.pool.clone(), r.device.clone()), who.clone());
        }
    }
    let nodes = groups
        .into_iter()
        .map(|((name, product), (mem, dpc, cards))| NodeInv {
            cards: cards
                .into_iter()
                .map(|(sid, mut devices)| {
                    devices.sort_by(|a, b| a.name.cmp(&b.name));
                    for d in &mut devices {
                        d.owner = owner.get(&(name.clone(), d.name.clone())).cloned();
                    }
                    CardInv { sid, devices }
                })
                .collect(),
            name,
            product,
            devices_per_card: dpc,
            device_memory_gib: mem,
        })
        .collect();
    Inventory { nodes, warnings }
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// `cards`장 × `dpc`개 장치. `with_sid`가 거짓이면 `sid` 속성을 게시하지 않는다.
    pub fn slice(node: &str, product: &str, cards: usize, dpc: usize, with_sid: bool) -> ResourceSlice {
        let mut devices: Vec<Value> = Vec::new();
        for c in 0..cards {
            for d in 0..dpc {
                let idx = c * dpc + d;
                let mut attrs = json!({"productName": {"string": product}});
                if with_sid {
                    attrs["sid"] = json!({"string": format!("{node}-card{c}")});
                }
                devices.push(json!({"name": format!("{product_l}{idx}", product_l = "rbln"), "attributes": attrs}));
            }
        }
        serde_json::from_value(json!({
            "apiVersion": "resource.k8s.io/v1", "kind": "ResourceSlice",
            "metadata": {"name": format!("{node}-{product}")},
            "spec": {"driver": DRIVER, "nodeName": node,
                     "pool": {"name": node, "generation": 1, "resourceSliceCount": 1},
                     "devices": devices}
        }))
        .unwrap()
    }

    pub fn claim(ns: &str, name: &str, node: &str, devices: &[&str], instance: Option<&str>) -> ResourceClaim {
        let mut labels = json!({});
        if let Some(i) = instance {
            labels[INSTANCE_LABEL] = json!(i);
        }
        let results: Vec<Value> = devices
            .iter()
            .map(|d| json!({"request": "npu", "driver": DRIVER, "pool": node, "device": d}))
            .collect();
        serde_json::from_value(json!({
            "apiVersion": "resource.k8s.io/v1", "kind": "ResourceClaim",
            "metadata": {"name": name, "namespace": ns, "labels": labels},
            "spec": {"devices": {"requests": []}},
            "status": {"allocation": {"devices": {"results": results}}}
        }))
        .unwrap()
    }

    #[test]
    fn atom_max_two_nodes_four_cards_four_chips() {
        let inv = build_inventory(
            &[
                slice("n1", "RBLN-CA25", 4, 4, true),
                slice("n2", "RBLN-CA25", 4, 4, true),
            ],
            &[],
            &builtin_specs(),
        );
        assert_eq!(inv.nodes.len(), 2);
        assert!(inv.warnings.is_empty());
        let n1 = &inv.nodes[0];
        assert_eq!((n1.name.as_str(), n1.product.as_str()), ("n1", "RBLN-CA25"));
        assert_eq!(
            (n1.cards.len(), n1.devices_per_card, n1.device_memory_gib),
            (4, 4, 16.0)
        );
        assert!(n1.cards.iter().all(|c| c.devices.len() == 4));
        assert_eq!(n1.cards[0].sid, "n1-card0");
        assert!(inv.nodes_of("RBLN-CA25").count() == 2 && inv.nodes_of("RBLN-CR13").count() == 0);
    }

    #[test]
    fn mixed_node_splits_by_product_and_cr13_card_is_one_device() {
        let inv = build_inventory(
            &[
                slice("n1", "RBLN-CA25", 1, 4, true),
                slice("n1", "RBLN-CR13", 2, 1, false),
            ],
            &[],
            &builtin_specs(),
        );
        assert_eq!(inv.nodes.len(), 2);
        let cr13 = inv.nodes_of("RBLN-CR13").next().unwrap();
        // CR13은 카드당 장치 1개: sid가 없어도 장치 하나가 카드 하나.
        assert_eq!(cr13.cards.len(), 2);
        assert!(cr13.cards.iter().all(|c| c.devices.len() == 1));
        assert!(inv.warnings.is_empty(), "{:?}", inv.warnings);
    }

    #[test]
    fn unknown_product_and_missing_sid_are_excluded_with_warnings() {
        let inv = build_inventory(
            &[
                slice("n1", "RBLN-XX99", 1, 1, true),
                slice("n2", "RBLN-CA25", 1, 4, false),
                slice("n3", "RBLN-CA25", 1, 4, true),
            ],
            &[],
            &builtin_specs(),
        );
        assert_eq!(inv.nodes.len(), 1);
        assert_eq!(inv.nodes[0].name, "n3");
        let w = inv.warnings.join("\n");
        assert!(w.contains("RBLN-XX99") && w.contains("사양표에 없어"), "{w}");
        assert!(w.contains("n2") && w.contains("카드 정렬 불가"), "{w}");
    }

    #[test]
    fn slice_capacity_overrides_table_and_other_drivers_are_ignored() {
        let mut s = slice("n1", "RBLN-CA25", 1, 4, true);
        for d in s.spec.devices.as_mut().unwrap() {
            d.capacity = Some(BTreeMap::from([(
                "memory".to_string(),
                k8s_openapi::api::resource::v1::DeviceCapacity {
                    value: k8s_openapi::apimachinery::pkg::api::resource::Quantity("32Gi".into()),
                    ..Default::default()
                },
            )]));
        }
        let mut other = slice("n9", "RBLN-CA25", 1, 4, true);
        other.spec.driver = "gpu.nvidia.com".into();
        let inv = build_inventory(&[s, other], &[], &builtin_specs());
        assert_eq!(inv.nodes.len(), 1);
        assert_eq!(inv.nodes[0].device_memory_gib, 32.0);
    }

    #[test]
    fn allocations_mark_owners_and_unlabeled_claims_are_external() {
        let inv = build_inventory(
            &[slice("n1", "RBLN-CA25", 2, 4, true)],
            &[
                claim(
                    "ns",
                    "c1",
                    "n1",
                    &["rbln0", "rbln1", "rbln2", "rbln3"],
                    Some("ns.llama"),
                ),
                claim("other", "c2", "n1", &["rbln4"], None),
            ],
            &builtin_specs(),
        );
        let n = &inv.nodes[0];
        assert!(
            n.cards[0]
                .devices
                .iter()
                .all(|d| d.owner.as_deref() == Some("ns.llama"))
        );
        assert_eq!(n.cards[1].devices[0].owner.as_deref(), Some("external:other/c2"));
        assert_eq!(n.cards[1].devices[1].owner, None);
        // 자기 인스턴스는 재계획에서 빈 것으로 본다.
        assert_eq!(n.cards[0].free_for("ns.llama"), 4);
        assert_eq!(n.cards[0].free_for("ns.other"), 0);
        assert_eq!(n.cards[1].free_for("ns.llama"), 3);
    }

    #[test]
    fn config_map_overrides_merge_over_builtin_and_bad_yaml_is_ignored() {
        let over = "- {product: RBLN-CA25, devicesPerCard: 4, deviceMemoryGib: 20.0, allowCardSplit: true, dtypes: [fp16]}\n\
                    - {product: RBLN-NEW, devicesPerCard: 2, deviceMemoryGib: 8.0, dtypes: [fp16]}\n";
        let m = merge_specs(builtin_specs(), Some(over));
        let ca25 = m.iter().find(|p| p.product == "RBLN-CA25").unwrap();
        assert_eq!(
            (ca25.device_memory_gib, ca25.allow_card_split, ca25.min_group()),
            (20.0, true, 1)
        );
        assert!(m.iter().any(|p| p.product == "RBLN-NEW" && !p.allow_card_split));
        assert!(m.iter().any(|p| p.product == "RBLN-CR13"));
        assert_eq!(merge_specs(builtin_specs(), Some("not: [valid")), builtin_specs());
        assert_eq!(merge_specs(builtin_specs(), None), builtin_specs());
        // 기본 사양: CA25는 카드 분할 금지 → 최소 그룹은 카드당 장치 수.
        assert_eq!(builtin_specs()[0].min_group(), 4);
    }

    #[test]
    fn quantity_parsing() {
        assert_eq!(quantity_gib("16Gi"), Some(16.0));
        assert_eq!(quantity_gib("140Gi"), Some(140.0));
        assert_eq!(quantity_gib("1024Mi"), Some(1.0));
        assert_eq!(quantity_gib("1073741824"), Some(1.0));
        assert_eq!(quantity_gib("junk"), None);
    }

    #[test]
    fn validate_specs_rejects_duplicate_product_names() {
        let mut dup = builtin_specs();
        dup.push(dup[0].clone());
        let e = validate_specs(&dup).expect_err("중복 제품 거절").join(" | ");
        assert!(e.contains("duplicate"), "{e}");
    }
}
