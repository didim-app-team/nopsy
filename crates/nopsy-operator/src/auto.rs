//! `placement.mode: auto` 조정 경로(M7.3~7.5). 결정은 순수 모듈(`inventory`·`planner`·`placement`·`verify`·`defrag`)이 하고
//! 이 모듈은 API I/O(재고 읽기·관측·적용·지표 스크랩)만 한다. 수동 모드는 `controller::reconcile_once`의 기존 경로 그대로다.

use std::fmt::Debug;
use std::time::Duration;

use k8s_openapi::api::core::v1::{ConfigMap, Pod};
use k8s_openapi::api::resource::v1::{ResourceClaim, ResourceClaimTemplate, ResourceSlice};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use kube::{Api, Client, Resource, ResourceExt};
use serde::de::DeserializeOwned;

use crate::controller::{Error, apply, apply_value, delete_stale_warmups, observe, patch_status, sync_catalog};
use crate::crd::{Condition, NopsyModel, NopsyModelStatus, Phase, PlacementAttempt, PlacementChoice, PlacementStatus};
use crate::defrag::{DefragConfig, Movable, Waiting, parse_and_validate_defrag, plan_moves};
use crate::inventory::{
    DEFRAG_KEY, Inventory, ProductSpec, SPECS_CONFIGMAP, SPECS_KEY, build_inventory, builtin_specs, merge_specs,
};
use crate::metrics;
use crate::placement::{
    DecideInput, MOVE_ANNOTATION, MoveRequest, MoveVerdict, WarmupOutcome, accept_move, decide, instance,
    parse_measure, provisional_spec, spec_key, validate_auto,
};
use crate::plan::{JobState, Observed, Plan, Step, merge, plan};
use crate::planner::min_fit_group;
use crate::render::{Placed, Rendered, render_with};
use crate::validate::validate;
use crate::verify::{VllmSnapshot, build_report, parse_vllm_metrics, verify_allocation};

const REQUEUE_PENDING: Duration = Duration::from_secs(30);

async fn list_all<K>(client: &Client) -> Result<Vec<K>, Error>
where
    K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug,
{
    let api: Api<K> = Api::all(client.clone());
    match api.list(&ListParams::default()).await {
        Ok(l) => Ok(l.items),
        // DRA(`resource.k8s.io`)가 없는 클러스터: 재고 없음으로 본다.
        Err(kube::Error::Api(s)) if s.code == 404 => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// 관리자 스위치·한도(환경 변수). 기본은 꺼짐.
pub fn defrag_config() -> DefragConfig {
    let on = std::env::var("NOPSY_DEFRAG").is_ok_and(|v| matches!(v.as_str(), "on" | "true" | "1"));
    let num = |k: &str, d: usize| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d);
    DefragConfig {
        enabled: on,
        max_moves: num("NOPSY_DEFRAG_MAX_MOVES", 1),
        min_available: u32::try_from(num("NOPSY_DEFRAG_MIN_AVAILABLE", 1)).unwrap_or(1),
    }
}

async fn load_inventory(
    client: &Client,
    ns: &str,
) -> Result<(Inventory, Vec<ProductSpec>, Vec<ResourceClaim>, Option<DefragConfig>), Error> {
    let slices: Vec<ResourceSlice> = list_all(client).await?;
    let claims: Vec<ResourceClaim> = list_all(client).await?;
    let cms: Api<ConfigMap> = Api::namespaced(client.clone(), ns);
    let cm_data = cms.get_opt(SPECS_CONFIGMAP).await?.and_then(|c| c.data);
    let over = cm_data.as_ref().and_then(|d| d.get(SPECS_KEY).cloned());
    let cm_defrag = cm_data
        .as_ref()
        .and_then(|d| d.get(DEFRAG_KEY))
        .and_then(|y| match parse_and_validate_defrag(y) {
            Ok(cfg) => Some(cfg),
            Err(errs) => {
                tracing::warn!(errors = ?errs, "invalid defrag.yaml in ConfigMap; falling back to env");
                None
            }
        });
    let specs = merge_specs(builtin_specs(), over.as_deref());
    let inv = build_inventory(&slices, &claims, &specs);
    Ok((inv, specs, claims, cm_defrag))
}

/// Warm-up Job Pod의 종료 메시지에서 TTFT·ITL 측정값을 읽는다.
async fn warmup_measure(client: &Client, ns: &str, job: &str) -> Option<crate::placement::Measure> {
    let pods: Api<Pod> = Api::namespaced(client.clone(), ns);
    let list = pods
        .list(&ListParams::default().labels(&format!("job-name={job}")))
        .await
        .ok()?;
    list.items.iter().find_map(|p| {
        p.status.as_ref()?.container_statuses.as_ref()?.iter().find_map(|c| {
            c.state
                .as_ref()?
                .terminated
                .as_ref()?
                .message
                .as_deref()
                .and_then(parse_measure)
        })
    })
}

/// 서빙 Pod의 `/metrics`를 API 서버 프록시로 읽어 합친다(실패한 Pod는 건너뜀).
async fn scrape_vllm(client: &Client, ns: &str, model: &str, port: i32) -> Option<VllmSnapshot> {
    let pods: Api<Pod> = Api::namespaced(client.clone(), ns);
    let lp = ListParams::default().labels(&format!("nopsy.ai/model={model},nopsy.ai/role=agg"));
    let list = pods.list(&lp).await.ok()?;
    let mut total: Option<VllmSnapshot> = None;
    for p in list.items {
        if p.status.as_ref().and_then(|s| s.phase.as_deref()) != Some("Running") {
            continue;
        }
        let uri = format!("/api/v1/namespaces/{ns}/pods/{}:{port}/proxy/metrics", p.name_any());
        let Ok(req) = http::Request::get(uri).body(Vec::new()) else {
            continue;
        };
        let Ok(text) = client.request_text(req).await else {
            continue;
        };
        let snap = parse_vllm_metrics(&text);
        match &mut total {
            Some(t) => t.merge(&snap),
            None => total = Some(snap),
        }
    }
    total
}

fn set_condition(pl: &mut PlacementStatus, type_: &str, ok: bool, reason: &str, msg: Option<String>) {
    pl.conditions.retain(|c| c.type_ != type_);
    pl.conditions.push(Condition {
        type_: type_.into(),
        status: if ok { "True" } else { "False" }.into(),
        reason: Some(reason.into()),
        message: msg,
    });
}

fn move_request(nm: &NopsyModel) -> Option<MoveRequest> {
    serde_json::from_str(nm.metadata.annotations.as_ref()?.get(MOVE_ANNOTATION)?).ok()
}

fn status_with(nm: &NopsyModel, phase: Phase, msg: Option<String>, pl: PlacementStatus) -> NopsyModelStatus {
    let prev = nm.status.clone().unwrap_or_default();
    NopsyModelStatus {
        phase,
        message: msg,
        placement: Some(pl),
        ..prev
    }
}

pub(crate) async fn reconcile_auto(
    nm: &NopsyModel,
    client: &Client,
    defrag_override: Option<&DefragConfig>,
) -> Result<Duration, Error> {
    let ns = nm.namespace().ok_or(Error::NoNamespace)?;
    let name = nm.name_any();
    let spec = &nm.spec;
    let inst = instance(&ns, &name);
    let m = metrics::global();

    // ---- 검증 ----
    let mut errs = validate_auto(spec);
    if let Err(e) = validate(&provisional_spec(spec)) {
        errs.extend(e);
    }
    if !errs.is_empty() {
        let st = NopsyModelStatus {
            phase: Phase::Invalid,
            message: Some(errs.join("; ")),
            ..nm.status.clone().unwrap_or_default()
        };
        patch_status(client, &ns, &name, &st).await?;
        sync_catalog(client, &ns, None).await?;
        return Ok(Duration::from_secs(300));
    }

    // ---- 재고·결정 ----
    let (inv, specs, claims, cm_defrag) = load_inventory(client, &ns).await?;
    let effective_defrag = defrag_override.cloned().or(cm_defrag).unwrap_or_else(defrag_config);
    m.observe_inventory(&inv);
    for w in &inv.warnings {
        tracing::warn!(warning = %w, "inventory");
    }
    let prev = nm.status.as_ref().and_then(|s| s.placement.clone());
    let decide_with = |pl: Option<&PlacementStatus>, warmup: Option<WarmupOutcome>| {
        decide(&DecideInput {
            instance: &inst,
            spec,
            inventory: &inv,
            specs: &specs,
            prev: pl,
            warmup,
        })
    };
    let mut pl = decide_with(prev.as_ref(), None);

    // ---- 재배치 요청(어노테이션) ----
    let mut just_accepted = false;
    if let Some(req) = move_request(nm) {
        match accept_move(&pl, &req, &inv, &inst) {
            MoveVerdict::Accepted(n) => {
                pl = *n;
                just_accepted = true;
                set_condition(
                    &mut pl,
                    "MoveRequest",
                    true,
                    "Accepted",
                    Some(format!("revision {}", req.revision)),
                );
            }
            MoveVerdict::Rejected(why) => set_condition(&mut pl, "MoveRequest", false, "Rejected", Some(why)),
            MoveVerdict::Ignored => {}
        }
    }

    // ---- 렌더·관측 (Warm-up 실패 시 다음 후보로 한 번 더) ----
    let mut current: Option<(Rendered, Vec<Observed>)> = None;
    for _ in 0..=crate::placement::MAX_ATTEMPTS {
        let Some(choice) = pl.selected.clone() else { break };
        let r = match render_with(
            nm,
            Some(&Placed {
                choice: &choice,
                moving: pl.moving,
            }),
        ) {
            Ok(mut r) => {
                crate::profile::apply_drain(nm, &mut r);
                r
            }
            Err(errs) => {
                let st = status_with(nm, Phase::Invalid, Some(errs.join("; ")), pl);
                patch_status(client, &ns, &name, &st).await?;
                return Ok(Duration::from_secs(300));
            }
        };
        let mut obs = Vec::new();
        for u in &r.units {
            obs.push(observe(client, &ns, u).await?);
        }
        let o = &obs[0];
        let serving_current = o
            .deployment
            .as_ref()
            .is_some_and(|d| d.spec_hash.as_deref() == Some(r.spec_hash.as_str()));
        let outcome = match &o.warmup {
            Some(JobState::Failed(why)) if !serving_current => Some(WarmupOutcome::Failed(why.clone())),
            Some(JobState::Succeeded) => Some(WarmupOutcome::Succeeded(
                warmup_measure(client, &ns, &r.units[0].warmup.name_any()).await,
            )),
            _ => None,
        };
        let conds = pl.conditions.clone();
        let next = decide_with(Some(&pl), outcome);
        let same = next.selected == pl.selected;
        pl = next;
        for c in conds.into_iter().filter(|c| c.type_ == "MoveRequest") {
            pl.conditions.push(c);
        }
        if same {
            current = Some((r, obs));
            break;
        }
    }

    // ---- 배치 불가: Pending(재고 부족·대기)/Degraded(Warm-up 후보 소진) ----
    let Some((rendered, observed)) = current else {
        let phase = if pl.failed_sizes.is_empty() {
            Phase::Pending
        } else {
            Phase::Degraded
        };
        let msg = pl.message.clone();
        m.observe_model(&ns, &name, &pl, 0);
        if phase == Phase::Pending {
            try_defrag(client, nm, &inv, &specs, &ns, &effective_defrag).await?;
        }
        let st = status_with(nm, phase, msg, pl);
        patch_status(client, &ns, &name, &st).await?;
        sync_catalog(client, &ns, None).await?;
        return Ok(REQUEUE_PENDING);
    };

    // ---- 계획·적용 ----
    let plans: Vec<Plan> = rendered
        .units
        .iter()
        .zip(&observed)
        .map(|(u, o)| plan(&rendered.spec_hash, u.replicas, o))
        .collect();
    drop(apply(client, &ns, &rendered.pvc).await?);
    for svc in &rendered.services {
        drop(apply(client, &ns, svc).await?);
    }
    for x in &rendered.extras {
        apply_value(client, &ns, x).await?;
    }
    for (u, p) in rendered.units.iter().zip(&plans) {
        for step in &p.steps {
            match step {
                Step::Claim => drop(apply(client, &ns, &u.claim).await?),
                Step::Warmup => drop(apply(client, &ns, &u.warmup).await?),
                Step::Deployment => drop(apply(client, &ns, &u.deployment).await?),
                Step::Pvc | Step::Service => {}
            }
        }
    }
    let mut status = merge(&plans);
    // 이동 롤아웃이 끝났으면(새 템플릿 기준 전 replica Ready) 해제. 방금 채택한 이동은 아직 시작도 안 했다.
    if pl.moving && !just_accepted && status.phase == Phase::Ready {
        pl.moving = false;
    }

    // ---- 검증·성적표 ----
    let choice: PlacementChoice = pl.selected.clone().expect("rendered implies selected");
    let mismatches = verify_allocation(&choice, &inv, &claims, &inst);
    set_condition(
        &mut pl,
        "Allocated",
        mismatches.is_empty(),
        if mismatches.is_empty() {
            "MatchesPlan"
        } else {
            "Mismatch"
        },
        (!mismatches.is_empty()).then(|| mismatches.join("; ")),
    );
    if status.phase == Phase::Ready && !pl.moving {
        let port = rendered.units[0]
            .deployment
            .spec
            .as_ref()
            .and_then(|s| s.template.spec.as_ref())
            .and_then(|p| p.containers.first())
            .and_then(|c| c.ports.as_ref())
            .and_then(|p| p.first())
            .map_or(8000, |p| p.container_port);
        if let Some(snap) = scrape_vllm(client, &ns, &spec.served_model_name, port).await {
            let attempt: Option<&PlacementAttempt> = pl
                .attempts
                .iter()
                .rev()
                .find(|a| a.group_size == choice.group_size && a.outcome == "warm-up ok");
            pl.report = Some(build_report(
                &snap,
                spec.placement.as_ref().and_then(|p| p.slo),
                attempt,
            ));
        }
    }
    m.observe_model(&ns, &name, &pl, mismatches.len());
    debug_assert_eq!(pl.spec_key, spec_key(spec));
    status.placement = Some(pl.clone());
    patch_status(client, &ns, &name, &status).await?;
    sync_catalog(client, &ns, None).await?;
    if status.phase == Phase::Ready {
        delete_stale_warmups(client, &ns, &spec.served_model_name, &rendered.spec_hash).await?;
        if !pl.moving {
            delete_stale_claim_templates(client, &ns, &spec.served_model_name, &rendered).await?;
        }
        Ok(Duration::from_secs(60))
    } else {
        Ok(Duration::from_secs(10))
    }
}

/// 핀이 바뀌어 더 이상 쓰이지 않는 claim 템플릿 정리(Ready·이동 완료 후에만).
async fn delete_stale_claim_templates(client: &Client, ns: &str, model: &str, r: &Rendered) -> Result<(), Error> {
    let api: Api<ResourceClaimTemplate> = Api::namespaced(client.clone(), ns);
    let keep: Vec<String> = r.units.iter().map(|u| u.claim.name_any()).collect();
    let lp = ListParams::default().labels(&format!("nopsy.ai/model={model}"));
    for t in api.list(&lp).await?.items {
        if !keep.contains(&t.name_any()) {
            api.delete(&t.name_any(), &DeleteParams::background()).await?;
        }
    }
    Ok(())
}

/// 후보 없음으로 대기 중일 때, 같은 네임스페이스의 `auto` 모델 이동으로 풀 수 있으면 계획한다(지표는 항상, 실행은 스위치가 켜졌을 때만).
async fn try_defrag(
    client: &Client,
    nm: &NopsyModel,
    inv: &Inventory,
    specs: &[ProductSpec],
    ns: &str,
    cfg: &DefragConfig,
) -> Result<(), Error> {
    let spec = &nm.spec;
    let name = nm.name_any();
    let Some(profile) = spec.placement.as_ref().and_then(|p| p.profile.as_ref()) else {
        return Ok(());
    };
    let product = spec.npu.product.as_str();
    let Some(ps) = specs.iter().find(|p| p.product == product) else {
        return Ok(());
    };
    let mem = inv
        .nodes_of(product)
        .next()
        .map_or(ps.device_memory_gib, |n| n.device_memory_gib);
    let excl = crate::placement::forced_excludes(spec);
    let Some(g) = min_fit_group(profile, spec.engine.max_model_len, ps, mem, &excl) else {
        return Ok(());
    };
    let api: Api<NopsyModel> = Api::namespaced(client.clone(), ns);
    let others = api.list(&ListParams::default()).await?.items;
    let mut movable = Vec::new();
    let mut revs = std::collections::BTreeMap::new();
    for o in others
        .iter()
        .filter(|o| o.name_any() != name && o.metadata.deletion_timestamp.is_none())
    {
        let Some(st) = o.status.as_ref().and_then(|s| s.placement.as_ref()) else {
            continue;
        };
        let Some(sel) = &st.selected else { continue };
        let inst = instance(ns, &o.name_any());
        revs.insert(
            inst.clone(),
            (o.name_any(), st.revision, o.metadata.annotations.clone()),
        );
        movable.push(Movable {
            instance: inst,
            product: sel.product.clone(),
            group_size: sel.group_size,
            replicas: sel.replicas,
            cards: sel.cards.clone(),
            spans_cards: sel.spans_cards,
            moving: st.moving,
        });
    }
    let w = Waiting {
        instance: instance(ns, &name),
        product: product.to_string(),
        group_size: g,
    };
    let suggested = plan_moves(
        inv,
        &w,
        &movable,
        &DefragConfig {
            enabled: true,
            ..cfg.clone()
        },
    );
    metrics::global().set_defrag_moves(ns, &name, suggested.len());
    if !cfg.enabled || suggested.is_empty() {
        return Ok(());
    }
    for mv in suggested.iter().take(cfg.max_moves) {
        let Some((target, rev, ann)) = revs.get(&mv.instance) else {
            continue;
        };
        let req = MoveRequest {
            revision: rev + 1,
            cards: mv.new_cards.clone(),
        };
        let value = serde_json::to_string(&req).expect("serializable");
        if ann.as_ref().and_then(|a| a.get(MOVE_ANNOTATION)) == Some(&value) {
            continue; // 이미 요청함
        }
        tracing::info!(target = %target, from = %mv.from_card, to = %mv.to_card, "requesting placement move to unblock {name}");
        api.patch(
            target,
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({"metadata": {"annotations": {MOVE_ANNOTATION: value}}})),
        )
        .await?;
    }
    Ok(())
}
