//! 모델 카탈로그 + 가상 모델 `ModelRouter` (ARCHITECTURE.md §3.7).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use arc_swap::ArcSwap;
use nopsy_common::{
    CanonicalRequest, Modality, ModelRouter, ModelSpec, Resolution, RouteError, Rule, RuleWhen, Target, VirtualModel,
    VirtualModelsFile,
};
use serde_json::Value;

use crate::affinity::{fnv1a_64, splitmix64};

struct Table {
    models: Vec<ModelSpec>,
    virtuals: Vec<VirtualModel>,
}

/// 설정 로드 시 검증: 이름 중복, 존재하지 않는 타깃, 이종 `task` 타깃 혼입을 거부한다.
pub fn validate(models: &[ModelSpec], virtuals: &[VirtualModel]) -> Result<(), String> {
    let mut names = HashSet::new();
    for n in models.iter().map(|m| &m.name).chain(virtuals.iter().map(|v| &v.name)) {
        if !names.insert(n) {
            return Err(format!("duplicate model name `{n}`"));
        }
    }
    for v in virtuals {
        if v.default_targets.is_empty() {
            return Err(format!("virtual model `{}` has no default_targets", v.name));
        }
        let all = v
            .default_targets
            .iter()
            .chain(v.rules.iter().flat_map(|r| r.targets.iter()));
        for t in all {
            let spec = models
                .iter()
                .find(|m| m.name == t.model)
                .ok_or_else(|| format!("virtual model `{}` targets unknown model `{}`", v.name, t.model))?;
            if spec.task != v.task {
                return Err(format!(
                    "virtual model `{}` ({:?}) targets `{}` with task {:?}",
                    v.name, v.task, t.model, spec.task
                ));
            }
        }
        if let Some(r) = v.rules.iter().find(|r| r.targets.is_empty()) {
            return Err(format!("virtual model `{}` rule `{}` has no targets", v.name, r.name));
        }
    }
    Ok(())
}

pub struct CatalogRouter {
    table: ArcSwap<Table>,
}

fn has_tools(body: &Value) -> bool {
    body.get("tools")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
}

fn max_tokens(body: &Value) -> u64 {
    ["max_completion_tokens", "max_tokens"]
        .iter()
        .find_map(|k| body.get(*k).and_then(Value::as_u64))
        .unwrap_or(0)
}

fn matches(when: &RuleWhen, req: &CanonicalRequest, tokens: u64) -> bool {
    when.min_input_tokens.is_none_or(|m| tokens >= m)
        && when.max_input_tokens.is_none_or(|m| tokens <= m)
        && when.has_tools.is_none_or(|b| has_tools(&req.body) == b)
        && when
            .has_images
            .is_none_or(|b| req.input_modalities.contains(&Modality::Image) == b)
        && when.tenant_ids.as_ref().is_none_or(|t| t.contains(&req.tenant_id))
        && when
            .route_hint
            .as_ref()
            .is_none_or(|h| req.route_hint.as_ref() == Some(h))
}

/// 같은 `tier`의 후보 중 `weight` 비율로 하나를 고른다. `request_id` 해시로 결정적이다.
fn weighted_pick<'a>(targets: &[&'a Target], request_id: &str, tier: u32) -> &'a Target {
    let total: u64 = targets.iter().map(|t| t.weight as u64).sum();
    if total == 0 {
        return targets[0];
    }
    let mut x = splitmix64(fnv1a_64(request_id.as_bytes()) ^ tier as u64) % total;
    for t in targets {
        let w = t.weight as u64;
        if x < w {
            return t;
        }
        x -= w;
    }
    targets[targets.len() - 1]
}

impl CatalogRouter {
    /// 가상 모델 없는 카탈로그.
    pub fn new(models: Vec<ModelSpec>) -> Self {
        Self {
            table: ArcSwap::from_pointee(Table {
                models,
                virtuals: Vec::new(),
            }),
        }
    }

    pub fn try_new(models: Vec<ModelSpec>, virtuals: Vec<VirtualModel>) -> Result<Self, String> {
        validate(&models, &virtuals)?;
        Ok(Self {
            table: ArcSwap::from_pointee(Table { models, virtuals }),
        })
    }

    /// 검증을 통과한 경우에만 교체한다(실패 시 기존 테이블 유지).
    pub fn reload(&self, models: Vec<ModelSpec>, virtuals: Vec<VirtualModel>) -> Result<(), String> {
        validate(&models, &virtuals)?;
        self.table.store(std::sync::Arc::new(Table { models, virtuals }));
        Ok(())
    }

    pub fn reload_from(&self, models_path: &Path, virtual_path: Option<&Path>) -> Result<(), String> {
        let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
        let models: Vec<ModelSpec> =
            serde_yaml::from_str(&read(models_path)?).map_err(|e| format!("{}: {e}", models_path.display()))?;
        let virtuals = match virtual_path {
            Some(p) => {
                serde_yaml::from_str::<VirtualModelsFile>(&read(p)?)
                    .map_err(|e| format!("{}: {e}", p.display()))?
                    .virtual_models
            }
            None => Vec::new(),
        };
        self.reload(models, virtuals)
    }

    fn resolve_virtual(
        t: &Table,
        v: &VirtualModel,
        req: &CanonicalRequest,
        tokens: u64,
    ) -> Result<Resolution, RouteError> {
        if v.task != req.task {
            return Err(RouteError::TaskMismatch {
                endpoint: req.task,
                model: v.task,
            });
        }
        let (rule_name, targets): (&str, &[Target]) =
            match v.rules.iter().find(|r: &&Rule| matches(&r.when, req, tokens)) {
                Some(r) => (&r.name, &r.targets),
                None => ("default", &v.default_targets),
            };
        let spec_of = |name: &str| t.models.iter().find(|m| m.name == name);
        let supported: Vec<(&Target, &ModelSpec)> = targets
            .iter()
            .filter_map(|tg| spec_of(&tg.model).map(|s| (tg, s)))
            .filter(|(_, s)| req.input_modalities.iter().all(|m| s.supports_modality(*m)))
            .collect();
        if supported.is_empty() {
            let m = req
                .input_modalities
                .iter()
                .find(|m| {
                    !targets
                        .iter()
                        .filter_map(|tg| spec_of(&tg.model))
                        .all(|s| s.supports_modality(**m))
                })
                .copied()
                .unwrap_or(Modality::Text);
            return Err(RouteError::UnsupportedModality(m));
        }
        let need = tokens + max_tokens(&req.body);
        let eligible: Vec<(&Target, &ModelSpec)> = supported
            .into_iter()
            .filter(|(_, s)| s.max_model_len as u64 >= need)
            .collect();
        if eligible.is_empty() {
            return Err(RouteError::ContextLengthExceeded(need));
        }
        let mut tiers: BTreeMap<u32, Vec<&Target>> = BTreeMap::new();
        for (tg, _) in &eligible {
            tiers.entry(tg.tier).or_default().push(tg);
        }
        let candidates = tiers
            .iter()
            .take(v.max_fallback_attempts as usize + 1)
            .filter_map(|(tier, ts)| {
                let picked = weighted_pick(ts, &req.request_id, *tier);
                spec_of(&picked.model).cloned()
            })
            .collect();
        Ok(Resolution {
            candidates,
            route_rule: Some(rule_name.to_string()),
        })
    }
}

impl ModelRouter for CatalogRouter {
    fn resolve(&self, req: &CanonicalRequest, estimated_input_tokens: u64) -> Result<Resolution, RouteError> {
        let t = self.table.load();
        if let Some(v) = t.virtuals.iter().find(|v| v.name == req.model) {
            return Self::resolve_virtual(&t, v, req, estimated_input_tokens);
        }
        let spec = t
            .models
            .iter()
            .find(|m| m.name == req.model)
            .ok_or_else(|| RouteError::UnknownModel(req.model.clone()))?;
        if spec.task != req.task {
            return Err(RouteError::TaskMismatch {
                endpoint: req.task,
                model: spec.task,
            });
        }
        if let Some(m) = req.input_modalities.iter().find(|m| !spec.supports_modality(**m)) {
            return Err(RouteError::UnsupportedModality(*m));
        }
        Ok(Resolution {
            candidates: vec![spec.clone()],
            route_rule: None,
        })
    }

    fn catalog(&self) -> Vec<ModelSpec> {
        self.table.load().models.clone()
    }

    fn virtual_models(&self) -> Vec<VirtualModel> {
        self.table.load().virtuals.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, HashMap};

    use nopsy_common::{Protocol, Task};
    use serde_json::json;

    use super::*;

    const MODELS: &str = r#"
- { name: small, task: chat, max_model_len: 4096 }
- { name: big, task: chat, max_model_len: 32768 }
- { name: huge, task: chat, max_model_len: 262144 }
- { name: vlm, task: chat, modalities: [text, image], max_model_len: 32768 }
- { name: emb, task: embedding, max_model_len: 8192 }
"#;

    const VIRTUALS: &str = r#"
virtual_models:
  - name: auto
    task: chat
    rules:
      - { name: vision, when: { has_images: true }, targets: [{ model: vlm }] }
      - { name: long, when: { min_input_tokens: 8000 }, targets: [{ model: huge, tier: 0 }, { model: big, tier: 1 }] }
      - { name: tools, when: { has_tools: true }, targets: [{ model: big }] }
      - { name: vip, when: { tenant_ids: [ten_vip], route_hint: gold }, targets: [{ model: huge }] }
    default_targets:
      - { model: small, tier: 0, weight: 90 }
      - { model: big, tier: 0, weight: 10 }
      - { model: big, tier: 1 }
  - name: capped
    task: chat
    max_fallback_attempts: 0
    default_targets: [{ model: small, tier: 0 }, { model: big, tier: 1 }]
"#;

    fn models() -> Vec<ModelSpec> {
        serde_yaml::from_str(MODELS).unwrap()
    }
    fn virtuals() -> Vec<VirtualModel> {
        serde_yaml::from_str::<VirtualModelsFile>(VIRTUALS)
            .unwrap()
            .virtual_models
    }
    fn router() -> CatalogRouter {
        CatalogRouter::try_new(models(), virtuals()).unwrap()
    }

    fn req(model: &str, task: Task, id: &str) -> CanonicalRequest {
        CanonicalRequest {
            request_id: id.into(),
            protocol: Protocol::OpenAiChat,
            task,
            model: model.into(),
            stream: false,
            body: json!({"messages": []}),
            input_modalities: BTreeSet::new(),
            audio_bytes: None,
            tenant_id: "ten".into(),
            route_hint: None,
        }
    }

    fn names(r: &Resolution) -> Vec<&str> {
        r.candidates.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn rejects_hetero_task_unknown_target_duplicates_and_empty() {
        let bad = |yaml: &str| {
            let v = serde_yaml::from_str::<VirtualModelsFile>(yaml).unwrap().virtual_models;
            CatalogRouter::try_new(models(), v).err().unwrap()
        };
        assert!(
            bad("virtual_models: [{name: v, task: chat, default_targets: [{model: small}, {model: emb}]}]")
                .contains("task")
        );
        assert!(
            bad("virtual_models: [{name: v, task: chat, rules: [{name: r, targets: [{model: emb}]}], default_targets: [{model: small}]}]")
                .contains("task")
        );
        assert!(bad("virtual_models: [{name: v, task: chat, default_targets: [{model: nope}]}]").contains("unknown"));
        assert!(
            bad("virtual_models: [{name: small, task: chat, default_targets: [{model: big}]}]").contains("duplicate")
        );
        assert!(bad("virtual_models: [{name: v, task: chat, default_targets: []}]").contains("default_targets"));
    }

    #[test]
    fn real_models_resolve_directly_and_virtual_task_mismatch_is_rejected() {
        let r = router();
        let res = r.resolve(&req("big", Task::Chat, "1"), 10).unwrap();
        assert_eq!((names(&res), res.route_rule.clone()), (vec!["big"], None));
        assert!(matches!(
            r.resolve(&req("auto", Task::Embedding, "1"), 10),
            Err(RouteError::TaskMismatch { .. })
        ));
        assert!(matches!(
            r.resolve(&req("zzz", Task::Chat, "1"), 10),
            Err(RouteError::UnknownModel(_))
        ));
    }

    #[test]
    fn has_images_routes_to_vlm_and_text_only_targets_reject_images() {
        let r = router();
        let mut q = req("auto", Task::Chat, "1");
        q.input_modalities.insert(Modality::Image);
        let res = r.resolve(&q, 100).unwrap();
        assert_eq!((names(&res), res.route_rule.as_deref()), (vec!["vlm"], Some("vision")));

        // 이미지 규칙이 없는 가상 모델은 텍스트 전용 타깃뿐이라 거절.
        let mut q = req("capped", Task::Chat, "1");
        q.input_modalities.insert(Modality::Image);
        assert_eq!(
            r.resolve(&q, 100),
            Err(RouteError::UnsupportedModality(Modality::Image))
        );
        // 실제 텍스트 모델도 동일.
        let mut q = req("small", Task::Chat, "1");
        q.input_modalities.insert(Modality::Image);
        assert!(matches!(r.resolve(&q, 1), Err(RouteError::UnsupportedModality(_))));
    }

    #[test]
    fn rules_are_and_conditions_evaluated_in_order() {
        let r = router();
        // 토큰 기준
        let res = r.resolve(&req("auto", Task::Chat, "1"), 9000).unwrap();
        assert_eq!(
            (names(&res), res.route_rule.as_deref()),
            (vec!["huge", "big"], Some("long"))
        );
        // 도구 사용
        let mut q = req("auto", Task::Chat, "1");
        q.body = json!({"tools": [{"type": "function"}]});
        assert_eq!(r.resolve(&q, 10).unwrap().route_rule.as_deref(), Some("tools"));
        q.body = json!({"tools": []});
        assert_eq!(r.resolve(&q, 10).unwrap().route_rule.as_deref(), Some("default"));
        // 먼저 일치한 규칙 우선: long이 tools보다 앞
        q.body = json!({"tools": [{"type": "function"}]});
        assert_eq!(r.resolve(&q, 9000).unwrap().route_rule.as_deref(), Some("long"));
        // tenant AND route_hint
        let mut q = req("auto", Task::Chat, "1");
        q.tenant_id = "ten_vip".into();
        assert_eq!(r.resolve(&q, 10).unwrap().route_rule.as_deref(), Some("default"));
        q.route_hint = Some("gold".into());
        assert_eq!(r.resolve(&q, 10).unwrap().route_rule.as_deref(), Some("vip"));
        q.tenant_id = "other".into();
        assert_eq!(r.resolve(&q, 10).unwrap().route_rule.as_deref(), Some("default"));
    }

    #[test]
    fn max_model_len_filter_counts_input_and_max_tokens() {
        let r = router();
        // default: small(4096) tier0 w90, big(32768) tier0 w10, big tier1
        let mut q = req("auto", Task::Chat, "x");
        q.body = json!({"max_tokens": 1000});
        // 입력 3500 + 1000 > 4096 → small 제외, big만 남아 tier0/tier1 모두 big
        let res = r.resolve(&q, 3500).unwrap();
        assert_eq!(names(&res), vec!["big", "big"]);
        // 이미지 토큰 포함 추정치가 커서 모든 타깃을 초과하면 거절
        let mut q = req("capped", Task::Chat, "x");
        q.body = json!({"max_tokens": 1000});
        assert_eq!(r.resolve(&q, 40_000), Err(RouteError::ContextLengthExceeded(41_000)));
    }

    #[test]
    fn tiers_order_candidates_and_fallback_attempts_cap_them() {
        let r = router();
        let res = r.resolve(&req("auto", Task::Chat, "1"), 10).unwrap();
        assert_eq!(res.candidates.len(), 2, "tier0 하나 + tier1 하나");
        assert_eq!(res.candidates[1].name, "big");
        let res = r.resolve(&req("capped", Task::Chat, "1"), 10).unwrap();
        assert_eq!(names(&res), vec!["small"], "max_fallback_attempts=0이면 1순위만");
    }

    #[test]
    fn weighted_split_is_90_10() {
        let r = router();
        let mut counts: HashMap<String, u32> = HashMap::new();
        let n = 20_000;
        for i in 0..n {
            let res = r.resolve(&req("auto", Task::Chat, &format!("req-{i}")), 10).unwrap();
            *counts.entry(res.candidates[0].name.clone()).or_default() += 1;
        }
        let big = counts["big"] as f64 / n as f64;
        assert!((0.09..0.11).contains(&big), "big share {big}");
        // 같은 요청 ID는 항상 같은 결과(재시도 안정성)
        let a = r.resolve(&req("auto", Task::Chat, "same"), 10).unwrap();
        assert_eq!(a, r.resolve(&req("auto", Task::Chat, "same"), 10).unwrap());
    }

    #[test]
    fn reload_swaps_valid_tables_and_keeps_old_on_invalid() {
        let r = CatalogRouter::new(models());
        assert!(matches!(
            r.resolve(&req("auto", Task::Chat, "1"), 1),
            Err(RouteError::UnknownModel(_))
        ));
        r.reload(models(), virtuals()).unwrap();
        assert!(r.resolve(&req("auto", Task::Chat, "1"), 1).is_ok());
        let bad: Vec<VirtualModel> = serde_yaml::from_str::<VirtualModelsFile>(
            "virtual_models: [{name: auto, task: chat, default_targets: [{model: ghost}]}]",
        )
        .unwrap()
        .virtual_models;
        assert!(r.reload(models(), bad).is_err());
        assert!(r.resolve(&req("auto", Task::Chat, "1"), 1).is_ok(), "기존 테이블 유지");
        assert_eq!(r.catalog().len(), 5, "catalog()는 실제 모델만");
    }
}
