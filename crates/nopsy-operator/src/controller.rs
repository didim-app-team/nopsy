//! kube-rs 조정 루프. 단계 결정은 `plan`(순수), 렌더링은 `render`(순수)이고 이 모듈은 API I/O만 한다.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use k8s_openapi::NamespaceResourceScope;
use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::ConfigMap;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use kube::runtime::controller::Action;
use kube::runtime::finalizer::{Event, finalizer};
use kube::runtime::watcher;
use kube::{Api, Client, Resource, ResourceExt};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::catalog;
use crate::crd::{NopsyModel, NopsyModelStatus, Phase};
use crate::plan::{DeployObs, JobState, Observed, Plan, Step, merge, plan};
use crate::render::{CATALOG_CONFIGMAP, HASH_KEY, Unit, render};

pub(crate) const MANAGER: &str = "nopsy-operator";
const FINALIZER: &str = "nopsy.ai/finalizer";
const CATALOG_KEY: &str = "models.yaml";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("kubernetes api: {0}")]
    Kube(#[from] kube::Error),
    #[error("finalizer: {0}")]
    Finalizer(String),
    #[error("NopsyModel has no namespace")]
    NoNamespace,
}

pub(crate) async fn apply<K>(client: &Client, ns: &str, obj: &K) -> Result<K, Error>
where
    K: Resource<Scope = NamespaceResourceScope> + Clone + DeserializeOwned + Serialize + Debug,
    K::DynamicType: Default,
{
    let api: Api<K> = Api::namespaced(client.clone(), ns);
    let name = obj.meta().name.clone().unwrap_or_default();
    Ok(api
        .patch(&name, &PatchParams::apply(MANAGER).force(), &Patch::Apply(obj))
        .await?)
}

pub(crate) fn job_state(job: &Job) -> JobState {
    let st = job.status.clone().unwrap_or_default();
    if st.succeeded.unwrap_or(0) > 0 {
        return JobState::Succeeded;
    }
    let failed = st
        .conditions
        .unwrap_or_default()
        .into_iter()
        .find(|c| c.type_ == "Failed" && c.status == "True");
    match failed {
        Some(c) => JobState::Failed(c.message.or(c.reason).unwrap_or_else(|| "job failed".into())),
        None => JobState::Running,
    }
}

pub(crate) fn deploy_obs(d: &Deployment) -> DeployObs {
    let st = d.status.clone().unwrap_or_default();
    let mut ready = st.ready_replicas.unwrap_or(0);
    // 컨트롤러가 최신 세대를 아직 관측하지 않았다면 상태(`updatedReplicas` 등)는 이전 템플릿의 것이다.
    if let (Some(g), Some(og)) = (d.metadata.generation, st.observed_generation)
        && og < g
    {
        ready = 0;
    }
    DeployObs {
        spec_hash: d
            .spec
            .as_ref()
            .and_then(|s| s.template.metadata.as_ref())
            .and_then(|m| m.annotations.as_ref())
            .and_then(|a| a.get(HASH_KEY).cloned()),
        ready_replicas: ready.min(st.updated_replicas.unwrap_or(ready)),
    }
}

pub(crate) async fn observe(client: &Client, ns: &str, u: &Unit) -> Result<Observed, Error> {
    let jobs: Api<Job> = Api::namespaced(client.clone(), ns);
    let deps: Api<Deployment> = Api::namespaced(client.clone(), ns);
    let job = jobs.get_opt(&u.warmup.name_any()).await?;
    let dep = deps.get_opt(&u.deployment.name_any()).await?;
    Ok(Observed {
        warmup: job.as_ref().map(job_state),
        deployment: dep.as_ref().map(deploy_obs),
    })
}

/// 렌더러가 만든 JSON 오브젝트(Gateway API·InferencePool 등 `k8s-openapi`에 없는 종류 포함)를 적용한다.
pub(crate) async fn apply_value(client: &Client, ns: &str, v: &serde_json::Value) -> Result<(), Error> {
    let api_version = v["apiVersion"].as_str().unwrap_or_default();
    let kind = v["kind"].as_str().unwrap_or_default();
    let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
    let plural = match kind {
        "ServiceAccount" => "serviceaccounts".to_string(),
        "Role" => "roles".into(),
        "RoleBinding" => "rolebindings".into(),
        "ConfigMap" => "configmaps".into(),
        "Deployment" => "deployments".into(),
        "Service" => "services".into(),
        "InferencePool" => "inferencepools".into(),
        "Gateway" => "gateways".into(),
        "HTTPRoute" => "httproutes".into(),
        "DestinationRule" => "destinationrules".into(),
        other => format!("{}s", other.to_lowercase()),
    };
    let gvk = kube::api::GroupVersionKind::gvk(group, version, kind);
    let ar = kube::api::ApiResource::from_gvk_with_plural(&gvk, &plural);
    let api: Api<kube::api::DynamicObject> = Api::namespaced_with(client.clone(), ns, &ar);
    let name = v["metadata"]["name"].as_str().unwrap_or_default();
    api.patch(name, &PatchParams::apply(MANAGER).force(), &Patch::Apply(v))
        .await?;
    Ok(())
}

pub(crate) async fn patch_status(
    client: &Client,
    ns: &str,
    name: &str,
    status: &NopsyModelStatus,
) -> Result<(), Error> {
    let api: Api<NopsyModel> = Api::namespaced(client.clone(), ns);
    api.patch_status(
        name,
        &PatchParams::default(),
        &Patch::Merge(&serde_json::json!({ "status": status })),
    )
    .await?;
    Ok(())
}

/// 네임스페이스의 모든 CR로 카탈로그 ConfigMap을 다시 만든다(`exclude`는 삭제 중인 CR).
pub(crate) async fn sync_catalog(client: &Client, ns: &str, exclude: Option<&str>) -> Result<(), Error> {
    let crs_api: Api<NopsyModel> = Api::namespaced(client.clone(), ns);
    let cms: Api<ConfigMap> = Api::namespaced(client.clone(), ns);
    let crs: Vec<NopsyModel> = crs_api
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|c| c.metadata.deletion_timestamp.is_none() && Some(c.name_any().as_str()) != exclude)
        .collect();
    let existing_cm = cms.get_opt(CATALOG_CONFIGMAP).await?;
    let existing_yaml = existing_cm
        .as_ref()
        .and_then(|c| c.data.as_ref())
        .and_then(|d| d.get(CATALOG_KEY))
        .cloned();
    let existing = existing_yaml.as_deref().map(catalog::from_yaml).unwrap_or_default();
    let yaml = catalog::to_yaml(&catalog::merge(&existing, &crs));
    if existing_yaml.as_deref() == Some(yaml.as_str()) {
        return Ok(());
    }
    let mut cm = ConfigMap::default();
    cm.metadata.name = Some(CATALOG_CONFIGMAP.into());
    cm.metadata.namespace = Some(ns.into());
    cm.metadata.labels = Some(BTreeMap::from([(
        "app.kubernetes.io/managed-by".to_string(),
        MANAGER.to_string(),
    )]));
    cm.data = Some(BTreeMap::from([(CATALOG_KEY.to_string(), yaml)]));
    apply(client, ns, &cm).await?;
    Ok(())
}

/// 현재 해시가 아닌 Warm-up Job 정리(Ready 이후에만).
pub(crate) async fn delete_stale_warmups(client: &Client, ns: &str, model: &str, hash: &str) -> Result<(), Error> {
    let jobs: Api<Job> = Api::namespaced(client.clone(), ns);
    let lp = ListParams::default().labels(&format!("nopsy.ai/model={model},nopsy.ai/role=warmup"));
    for j in jobs.list(&lp).await?.items {
        let h = j.labels().get(HASH_KEY).cloned().unwrap_or_default();
        if h != hash[..16] {
            let dp = DeleteParams::background();
            jobs.delete(&j.name_any(), &dp).await?;
        }
    }
    Ok(())
}

/// 한 번의 조정. 반환값은 다음 재조정까지의 대기. `nopsy-placement-specs`의 `defrag.yaml`이 있으면 환경변수보다 우선한다.
pub async fn reconcile_once(nm: &NopsyModel, client: &Client) -> Result<Duration, Error> {
    reconcile_inner(nm, client, None).await
}

/// `reconcile_once` + 조각모음 설정 주입(테스트·임베딩용). 수동 모드는 설정을 쓰지 않는다.
pub async fn reconcile_once_with(
    nm: &NopsyModel,
    client: &Client,
    defrag: &crate::defrag::DefragConfig,
) -> Result<Duration, Error> {
    reconcile_inner(nm, client, Some(defrag)).await
}

async fn reconcile_inner(
    nm: &NopsyModel,
    client: &Client,
    defrag_override: Option<&crate::defrag::DefragConfig>,
) -> Result<Duration, Error> {
    if nm.spec.is_auto() {
        return crate::auto::reconcile_auto(nm, client, defrag_override).await;
    }
    let ns = nm.namespace().ok_or(Error::NoNamespace)?;
    let name = nm.name_any();
    let rendered = match render(nm) {
        Ok(mut r) => {
            crate::profile::apply_drain(nm, &mut r);
            r
        }
        Err(errs) => {
            let st = NopsyModelStatus {
                phase: Phase::Invalid,
                message: Some(errs.join("; ")),
                ..nm.status.clone().unwrap_or_default()
            };
            patch_status(client, &ns, &name, &st).await?;
            sync_catalog(client, &ns, None).await?;
            return Ok(Duration::from_secs(300));
        }
    };
    let mut plans: Vec<Plan> = Vec::new();
    for u in &rendered.units {
        let obs = observe(client, &ns, u).await?;
        plans.push(plan(&rendered.spec_hash, u.replicas, &obs));
    }
    // 공통 리소스: PVC → Service → P/D 라우터. 그다음 역할별로 claim → Warm-up → 롤아웃.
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
    let status = merge(&plans);
    patch_status(client, &ns, &name, &status).await?;
    sync_catalog(client, &ns, None).await?;
    if status.phase == Phase::Ready {
        delete_stale_warmups(client, &ns, &nm.spec.served_model_name, &rendered.spec_hash).await?;
        Ok(Duration::from_secs(300))
    } else {
        Ok(Duration::from_secs(10))
    }
}

/// CR 삭제(finalizer): 카탈로그에서 제거만 한다. 하위 리소스는 ownerReference GC가 지우고
/// 컴파일 캐시 PVC는 ownerReference가 없어 보존된다.
pub async fn cleanup(nm: &NopsyModel, client: &Client) -> Result<(), Error> {
    let ns = nm.namespace().ok_or(Error::NoNamespace)?;
    sync_catalog(client, &ns, Some(&nm.name_any())).await
}

async fn reconcile(nm: Arc<NopsyModel>, client: Arc<Client>) -> Result<Action, Error> {
    let ns = nm.namespace().ok_or(Error::NoNamespace)?;
    let api: Api<NopsyModel> = Api::namespaced((*client).clone(), &ns);
    finalizer(&api, FINALIZER, nm, |ev| async {
        match ev {
            Event::Apply(nm) => reconcile_once(&nm, &client).await.map(Action::requeue),
            Event::Cleanup(nm) => cleanup(&nm, &client).await.map(|()| Action::await_change()),
        }
    })
    .await
    .map_err(|e| Error::Finalizer(e.to_string()))
}

fn on_error(_nm: Arc<NopsyModel>, err: &Error, _c: Arc<Client>) -> Action {
    tracing::warn!(error = %err, "reconcile failed; retrying");
    Action::requeue(Duration::from_secs(15))
}

/// 컨트롤러 실행(클러스터 전체의 `NopsyModel`과 소유 리소스를 감시).
pub async fn run(client: Client) {
    let crs: Api<NopsyModel> = Api::all(client.clone());
    let cfg = watcher::Config::default();
    let profile_client = client.clone();
    tokio::spawn(async move { crate::profile_controller::run(profile_client).await });
    kube::runtime::Controller::new(crs, cfg.clone())
        .owns(Api::<Deployment>::all(client.clone()), cfg.clone())
        .owns(Api::<Job>::all(client.clone()), cfg)
        .run(reconcile, on_error, Arc::new(client))
        .for_each(|r| async move {
            match r {
                Ok((obj, _)) => tracing::debug!(model = %obj.name, "reconciled"),
                Err(e) => tracing::warn!(error = %e, "controller error"),
            }
        })
        .await;
}
