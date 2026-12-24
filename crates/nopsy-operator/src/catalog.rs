//! 모델 카탈로그 `ConfigMap`(`models.yaml`) 집계: 네임스페이스의 모든 `NopsyModel`을 한 목록으로.
//!
//! 항목은 **현재 스펙이 Ready로 서빙 중일 때만** 갱신한다. 새 스펙 롤아웃 중·Warm-up 실패 시에는
//! 직전 항목을 유지해 게이트웨이가 실제 서빙 중인 사양과 어긋나지 않게 한다. CR이 사라지면 항목도 사라진다.

use nopsy_common::ModelSpec;

use crate::crd::{NopsyModel, Phase};
use crate::hash::observed_spec_hash;
use crate::render::render;

/// `existing`: 현재 ConfigMap의 목록. `crs`: 네임스페이스의 (삭제 중이 아닌) CR들(최신 status 포함).
pub fn merge(existing: &[ModelSpec], crs: &[NopsyModel]) -> Vec<ModelSpec> {
    let mut out: Vec<ModelSpec> = Vec::new();
    for cr in crs {
        let name = &cr.spec.served_model_name;
        let st = cr.status.clone().unwrap_or_default();
        let current = st.phase == Phase::Ready
            && st.ready_replicas > 0
            && st.observed_spec_hash.as_deref() == Some(observed_spec_hash(&cr.spec).as_str());
        let fresh = current.then(|| render(cr).ok().map(|r| r.catalog)).flatten();
        if let Some(entry) = fresh.or_else(|| existing.iter().find(|m| &m.name == name).cloned()) {
            out.push(entry);
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn to_yaml(models: &[ModelSpec]) -> String {
    serde_yaml::to_string(models).expect("catalog yaml")
}

pub fn from_yaml(s: &str) -> Vec<ModelSpec> {
    serde_yaml::from_str(s).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crd::NopsyModelStatus;
    use crate::validate::tests::{ATOM_CHAT, spec};

    fn cr(name: &str, model: &str, ready: Option<(i32, bool)>) -> NopsyModel {
        let mut s = spec(ATOM_CHAT);
        s.served_model_name = model.into();
        let mut nm = NopsyModel::new(name, s);
        if let Some((n, current)) = ready {
            let h = observed_spec_hash(&nm.spec);
            nm.status = Some(NopsyModelStatus {
                phase: Phase::Ready,
                ready_replicas: n,
                observed_spec_hash: Some(if current { h } else { "stale".into() }),
                ..Default::default()
            });
        }
        nm
    }

    fn entry(name: &str, len: u32) -> ModelSpec {
        serde_yaml::from_str(&format!("{{ name: {name}, task: chat, max_model_len: {len} }}")).unwrap()
    }

    #[test]
    fn ready_current_cr_is_added_and_not_ready_is_not() {
        let out = merge(&[], &[cr("a", "a-model", Some((1, true))), cr("b", "b-model", None)]);
        assert_eq!(out.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["a-model"]);
    }

    #[test]
    fn rollout_in_progress_keeps_previous_entry() {
        let prev = entry("a-model", 1111);
        let out = merge(std::slice::from_ref(&prev), &[cr("a", "a-model", Some((1, false)))]);
        assert_eq!(out, vec![prev]);
    }

    #[test]
    fn deleted_cr_entry_is_dropped() {
        let out = merge(&[entry("gone", 1), entry("a-model", 1)], &[cr("a", "a-model", None)]);
        assert_eq!(out.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["a-model"]);
    }

    #[test]
    fn current_ready_cr_overrides_previous_values() {
        let out = merge(&[entry("a-model", 1)], &[cr("a", "a-model", Some((1, true)))]);
        assert_ne!(out[0].max_model_len, 1);
    }

    #[test]
    fn yaml_roundtrip_and_sorted() {
        let out = merge(
            &[],
            &[cr("z", "z-model", Some((1, true))), cr("a", "a-model", Some((1, true)))],
        );
        assert_eq!(out[0].name, "a-model");
        assert_eq!(from_yaml(&to_yaml(&out)), out);
        assert!(from_yaml("not: [a list").is_empty());
    }
}
