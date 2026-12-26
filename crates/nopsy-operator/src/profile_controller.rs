//! `NopsyProfile` 조정: 검증 → spare/drain → 프로파일 Pod → Ready. 삭제·TTL 때 회수한다.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::api::resource::v1::{ResourceClaim, ResourceClaimTemplate, ResourceSlice};
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::runtime::controller::Action;
use kube::runtime::finalizer::{Event, finalizer};
use kube::runtime::watcher;
use kube::{Api, Client, ResourceExt};

use crate::controller::Error;
use crate::crd::NopsyModel;
use crate::inventory::{SPECS_CONFIGMAP, SPECS_KEY, build_inventory, builtin_specs, merge_specs};
use crate::profile::{
    DRAIN_ANNOTATION, FILE_PORT, NopsyProfile, NopsyProfileStatus, ProfileMode, ProfilePhase, choose_mode,
    free_devices, render_profile, validate_session,
};

const FINALIZER: &str = "nopsy.ai/profile-finalizer";

pub async fn reconcile_once(profile: &NopsyProfile, client: &Client) -> Result<Duration, Error> {
    let ns = profile.namespace().ok_or(Error::NoNamespace)?;
    let name = profile.name_any();
    if expired(profile) {
        let api: Api<NopsyProfile> = Api::namespaced(client.clone(), &ns);
        let _ = api.delete(&name, &DeleteParams::default()).await;
        return Ok(Duration::from_secs(5));
    }

    let models: Api<NopsyModel> = Api::namespaced(client.clone(), &ns);
    let model = models.get_opt(&profile.spec.model).await?;
    let profiles: Api<NopsyProfile> = Api::namespaced(client.clone(), &ns);
    let others = profiles
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|p| p.name_any() != name)
        .count();
    let role = match validate_session(&profile.spec, model.as_ref(), others) {
        Ok(role) => role,
        Err(errs) => {
            patch_status(
                client,
                &ns,
                &name,
                NopsyProfileStatus {
                    phase: ProfilePhase::Failed,
                    message: Some(errs.join("; ")),
                    ..profile.status.clone().unwrap_or_default()
                },
            )
            .await?;
            return Ok(Duration::from_secs(30));
        }
    };
    let nm = model.expect("validated");
    let free = spare_free_async(client, &ns, nm.spec.npu.product.as_str())
        .await
        .unwrap_or(0);
    let mode = profile
        .status
        .as_ref()
        .and_then(|s| s.mode)
        .unwrap_or_else(|| choose_mode(free, crate::profile::devices_needed(&nm)));

    if mode == ProfileMode::Drain {
        set_drain(client, &ns, &nm.name_any(), role.as_str(), true).await?;
        if !drain_ready(client, &ns, &nm, role).await? {
            patch_status(
                client,
                &ns,
                &name,
                NopsyProfileStatus {
                    phase: ProfilePhase::Preparing,
                    mode: Some(mode),
                    message: Some("waiting for serving replica drain".into()),
                    ..Default::default()
                },
            )
            .await?;
            return Ok(Duration::from_secs(5));
        }
    }

    let rendered = match render_profile(&nm, profile, role) {
        Ok(r) => r,
        Err(errs) => {
            patch_status(
                client,
                &ns,
                &name,
                NopsyProfileStatus {
                    phase: ProfilePhase::Failed,
                    mode: Some(mode),
                    message: Some(errs.join("; ")),
                    ..Default::default()
                },
            )
            .await?;
            return Ok(Duration::from_secs(30));
        }
    };
    ensure_claim(client, &ns, &rendered.claim).await?;
    ensure_pod(client, &ns, &rendered.pod).await?;
    let pod_name = rendered.pod.metadata.name.clone().unwrap_or_default();
    let pods: Api<Pod> = Api::namespaced(client.clone(), &ns);
    let ready = pods
        .get_opt(&pod_name)
        .await?
        .and_then(|p| p.status)
        .and_then(|s| s.conditions)
        .is_some_and(|cs| cs.iter().any(|c| c.type_ == "Ready" && c.status == "True"));
    patch_status(
        client,
        &ns,
        &name,
        NopsyProfileStatus {
            phase: if ready {
                ProfilePhase::Ready
            } else {
                ProfilePhase::Preparing
            },
            mode: Some(mode),
            pod: Some(pod_name),
            vllm_port: Some(rendered.vllm_port),
            file_port: Some(FILE_PORT as u16),
            message: None,
        },
    )
    .await?;
    Ok(Duration::from_secs(if ready { 30 } else { 5 }))
}

pub async fn cleanup(profile: &NopsyProfile, client: &Client) -> Result<(), Error> {
    let ns = profile.namespace().ok_or(Error::NoNamespace)?;
    let session = profile.name_any();
    let pods: Api<Pod> = Api::namespaced(client.clone(), &ns);
    let claims: Api<ResourceClaimTemplate> = Api::namespaced(client.clone(), &ns);
    let _ = pods.delete(&format!("{session}-pod"), &DeleteParams::default()).await;
    let _ = claims.delete(&format!("{session}-npu"), &DeleteParams::default()).await;
    if profile.status.as_ref().and_then(|s| s.mode) == Some(ProfileMode::Drain)
        || profile.status.as_ref().and_then(|s| s.mode).is_none()
    {
        let role = profile.spec.role.clone();
        set_drain(client, &ns, &profile.spec.model, &role, false).await?;
    }
    Ok(())
}

fn expired(profile: &NopsyProfile) -> bool {
    let Some(created) = profile.metadata.creation_timestamp.as_ref() else {
        return false;
    };
    let ttl = profile.spec.ttl_seconds.max(1) as i64;
    let age = chrono_age_secs(created);
    age > ttl
}

fn chrono_age_secs(created: &k8s_openapi::apimachinery::pkg::apis::meta::v1::Time) -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    now - created.0.as_second()
}

async fn spare_free_async(client: &Client, ns: &str, product: &str) -> Result<usize, Error> {
    let slices = list_or_empty::<ResourceSlice>(client).await?;
    let claims = list_or_empty::<ResourceClaim>(client).await?;
    let cms: Api<k8s_openapi::api::core::v1::ConfigMap> = Api::namespaced(client.clone(), ns);
    let over = cms
        .get_opt(SPECS_CONFIGMAP)
        .await?
        .and_then(|c| c.data)
        .and_then(|d| d.get(SPECS_KEY).cloned());
    let specs = merge_specs(builtin_specs(), over.as_deref());
    let inv = build_inventory(&slices, &claims, &specs);
    Ok(free_devices(&inv, product))
}

async fn list_or_empty<K>(client: &Client) -> Result<Vec<K>, Error>
where
    K: kube::Resource<DynamicType = ()> + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
{
    let api: Api<K> = Api::all(client.clone());
    match api.list(&ListParams::default()).await {
        Ok(l) => Ok(l.items),
        Err(kube::Error::Api(s)) if s.code == 404 => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

async fn drain_ready(client: &Client, ns: &str, nm: &NopsyModel, role: crate::args::Role) -> Result<bool, Error> {
    let dep_name = if role == crate::args::Role::Agg {
        nm.name_any()
    } else {
        format!("{}-{}", nm.name_any(), role.as_str())
    };
    let deps: Api<k8s_openapi::api::apps::v1::Deployment> = Api::namespaced(client.clone(), ns);
    let Some(dep) = deps.get_opt(&dep_name).await? else {
        return Ok(false);
    };
    let want = crate::profile::role_replicas(nm, role).saturating_sub(1);
    let got = dep.spec.and_then(|s| s.replicas).unwrap_or(0);
    let ready = dep.status.and_then(|s| s.ready_replicas).unwrap_or(0);
    Ok(got == want && ready <= want)
}

async fn set_drain(client: &Client, ns: &str, model: &str, role: &str, on: bool) -> Result<(), Error> {
    let api: Api<NopsyModel> = Api::namespaced(client.clone(), ns);
    if api.get_opt(model).await?.is_none() {
        return Ok(());
    }
    let patch = serde_json::json!({
        "metadata": { "annotations": { DRAIN_ANNOTATION: if on { serde_json::Value::String(role.into()) } else { serde_json::Value::Null } } }
    });
    api.patch(model, &PatchParams::default(), &Patch::Merge(&patch)).await?;
    Ok(())
}

async fn ensure_claim(client: &Client, ns: &str, claim: &ResourceClaimTemplate) -> Result<(), Error> {
    let api: Api<ResourceClaimTemplate> = Api::namespaced(client.clone(), ns);
    let name = claim.metadata.name.clone().unwrap_or_default();
    if api.get_opt(&name).await?.is_none() {
        api.create(&PostParams::default(), claim).await?;
    }
    Ok(())
}

async fn ensure_pod(client: &Client, ns: &str, pod: &Pod) -> Result<(), Error> {
    let api: Api<Pod> = Api::namespaced(client.clone(), ns);
    let name = pod.metadata.name.clone().unwrap_or_default();
    if api.get_opt(&name).await?.is_none() {
        api.create(&PostParams::default(), pod).await?;
    }
    Ok(())
}

async fn patch_status(client: &Client, ns: &str, name: &str, status: NopsyProfileStatus) -> Result<(), Error> {
    let api: Api<NopsyProfile> = Api::namespaced(client.clone(), ns);
    let patch = serde_json::json!({ "status": status });
    api.patch_status(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await?;
    Ok(())
}

async fn reconcile(profile: Arc<NopsyProfile>, client: Arc<Client>) -> Result<Action, Error> {
    let ns = profile.namespace().ok_or(Error::NoNamespace)?;
    let api: Api<NopsyProfile> = Api::namespaced((*client).clone(), &ns);
    finalizer(&api, FINALIZER, profile, |ev| async {
        match ev {
            Event::Apply(p) => reconcile_once(&p, &client).await.map(Action::requeue),
            Event::Cleanup(p) => cleanup(&p, &client).await.map(|()| Action::await_change()),
        }
    })
    .await
    .map_err(|e| Error::Finalizer(e.to_string()))
}

fn on_error(_p: Arc<NopsyProfile>, err: &Error, _c: Arc<Client>) -> Action {
    tracing::warn!(error = %err, "profile reconcile failed; retrying");
    Action::requeue(Duration::from_secs(10))
}

pub async fn run(client: Client) {
    let api: Api<NopsyProfile> = Api::all(client.clone());
    kube::runtime::Controller::new(api, watcher::Config::default())
        .owns(Api::<Pod>::all(client.clone()), watcher::Config::default())
        .run(reconcile, on_error, Arc::new(client))
        .for_each(|r| async move {
            if let Err(e) = r {
                tracing::warn!(error = %e, "profile controller error");
            }
        })
        .await;
}
