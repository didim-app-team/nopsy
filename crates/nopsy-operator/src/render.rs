//! 순수 함수 렌더러: `NopsyModel` → 서빙 리소스 (ARCHITECTURE.md §3.10). K8s API를 호출하지 않는다.

use std::collections::BTreeMap;

use k8s_openapi::api::apps::v1::{Deployment, DeploymentSpec, DeploymentStrategy, RollingUpdateDeployment};
use k8s_openapi::api::batch::v1::{Job, JobSpec};
use k8s_openapi::api::core::v1::{
    Container, ContainerPort, EmptyDirVolumeSource, EnvVar, HTTPGetAction, PersistentVolumeClaim,
    PersistentVolumeClaimSpec, PersistentVolumeClaimVolumeSource, PodResourceClaim, PodSpec, PodTemplateSpec, Probe,
    ResourceClaim, ResourceRequirements, Service, ServicePort, ServiceSpec, Volume, VolumeMount,
    VolumeResourceRequirements,
};
use k8s_openapi::api::resource::v1::{
    CELDeviceSelector, DeviceClaim, DeviceConstraint, DeviceRequest, DeviceSelector, ExactDeviceRequest,
    ResourceClaimSpec, ResourceClaimTemplate, ResourceClaimTemplateSpec,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{LabelSelector, ObjectMeta};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::Resource;
use nopsy_common::ModelSpec;

use crate::args::{self, CACHE_ROOT, PORT};
use crate::crd::{NopsyModel, NopsyModelSpec, OffloadTier};
use crate::hash::observed_spec_hash;
use crate::validate::{effective_impl, validate};

pub const DEVICE_CLASS: &str = "npu.rebellions.ai";
pub const PCIE_ROOT_ATTR: &str = "resource.kubernetes.io/pcieRoot";
pub const MANAGED_BY: &str = "nopsy-operator";
pub const CATALOG_CONFIGMAP: &str = "nopsy-model-catalog";
/// Warm-up Job 라벨(앞 16자)·Deployment Pod 템플릿 어노테이션(전체)에 기록하는 `observedSpecHash` 키.
pub const HASH_KEY: &str = "nopsy.ai/spec-hash";

/// Cold Compile을 견디는 기동 프로브: 10s × 360 = 최대 1시간.
const STARTUP_FAILURE_THRESHOLD: i32 = 360;

#[derive(Debug, Clone)]
pub struct Rendered {
    pub spec_hash: String,
    pub claim: ResourceClaimTemplate,
    /// 소유자 참조를 붙이지 않는다(CR 삭제 시에도 컴파일 캐시 보존).
    pub pvc: PersistentVolumeClaim,
    pub warmup: Job,
    pub deployment: Deployment,
    pub service: Service,
    /// 게이트웨이 `models.yaml`의 항목.
    pub catalog: ModelSpec,
}

fn labels(model: &str, extra: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut l: BTreeMap<String, String> = [("app.kubernetes.io/managed-by", MANAGED_BY), ("nopsy.ai/model", model)]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    l.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    l
}

fn env(pairs: &[(String, String)]) -> Vec<EnvVar> {
    pairs
        .iter()
        .map(|(k, v)| EnvVar {
            name: k.clone(),
            value: Some(v.clone()),
            ..EnvVar::default()
        })
        .collect()
}

/// Warm-up 컨테이너 스크립트: 서버를 띄워 `/health`가 응답하면(컴파일·warm-up 완료) 서버를 종료하고 성공으로 끝낸다.
const WARMUP_SCRIPT: &str = "vllm \"$@\" & pid=$!; \
until curl -sf http://127.0.0.1:8000/health >/dev/null; do \
kill -0 $pid 2>/dev/null || { wait $pid; exit 1; }; sleep 5; done; \
kill $pid; wait $pid; exit 0";

struct Ctx<'a> {
    cr_name: &'a str,
    spec: &'a NopsyModelSpec,
    serve: args::Serve,
}

fn pod_spec(c: &Ctx, warmup: bool) -> PodSpec {
    let spec = c.spec;
    let mut limits: BTreeMap<String, Quantity> = BTreeMap::new();
    if let Some(m) = spec.resources.memory_gb {
        limits.insert("memory".into(), Quantity(format!("{m}Gi")));
    }
    if let Some(cpu) = &spec.resources.cpu {
        limits.insert("cpu".into(), Quantity(cpu.clone()));
    }
    let main = Container {
        name: "vllm".into(),
        image: Some(spec.image.clone()),
        command: Some(if warmup {
            vec![
                "/bin/sh".into(),
                "-c".into(),
                WARMUP_SCRIPT.into(),
                "vllm-warmup".into(),
            ]
        } else {
            vec!["vllm".into()]
        }),
        args: Some(c.serve.args.clone()),
        env: Some(env(&c.serve.env)),
        ports: Some(vec![ContainerPort {
            name: Some("http".into()),
            container_port: i32::from(PORT),
            ..ContainerPort::default()
        }]),
        resources: Some(ResourceRequirements {
            claims: Some(vec![ResourceClaim {
                name: "npu".into(),
                ..ResourceClaim::default()
            }]),
            limits: (!limits.is_empty()).then_some(limits),
            ..ResourceRequirements::default()
        }),
        volume_mounts: Some(vec![
            VolumeMount {
                name: "compile-cache".into(),
                mount_path: CACHE_ROOT.into(),
                ..VolumeMount::default()
            },
            VolumeMount {
                name: "dshm".into(),
                mount_path: "/dev/shm".into(),
                ..VolumeMount::default()
            },
        ]),
        startup_probe: (!warmup).then(|| health_probe(10, STARTUP_FAILURE_THRESHOLD)),
        readiness_probe: (!warmup).then(|| health_probe(10, 3)),
        ..Container::default()
    };
    let rds = c
        .spec
        .engine
        .kv_cache
        .offload
        .as_ref()
        .is_some_and(|o| o.tier == OffloadTier::Rds);
    let init = rds.then(|| Container {
        name: "check-rblnfs".into(),
        image: Some(spec.image.clone()),
        command: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            // `/dev/rblnfs*` 미마운트 시 vllm-rbln이 무경고로 Ready가 되는 사일런트 저하를 막는다.
            "ls /dev/rblnfs* >/dev/null".into(),
        ]),
        ..Container::default()
    });
    PodSpec {
        containers: vec![main],
        init_containers: init.map(|i| vec![i]),
        resource_claims: Some(vec![PodResourceClaim {
            name: "npu".into(),
            resource_claim_template_name: Some(format!("{}-npu", c.cr_name)),
            ..PodResourceClaim::default()
        }]),
        node_selector: rds.then(|| BTreeMap::from([("rebellions.ai/rds.present".to_string(), "true".to_string())])),
        restart_policy: warmup.then(|| "Never".to_string()),
        volumes: Some(vec![
            Volume {
                name: "compile-cache".into(),
                persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                    claim_name: format!("{}-compile-cache", c.cr_name),
                    ..PersistentVolumeClaimVolumeSource::default()
                }),
                ..Volume::default()
            },
            Volume {
                name: "dshm".into(),
                empty_dir: Some(EmptyDirVolumeSource {
                    medium: Some("Memory".into()),
                    ..EmptyDirVolumeSource::default()
                }),
                ..Volume::default()
            },
        ]),
        ..PodSpec::default()
    }
}

fn health_probe(period: i32, failures: i32) -> Probe {
    Probe {
        http_get: Some(HTTPGetAction {
            path: Some("/health".into()),
            port: IntOrString::Int(i32::from(PORT)),
            ..HTTPGetAction::default()
        }),
        period_seconds: Some(period),
        failure_threshold: Some(failures),
        ..Probe::default()
    }
}

pub fn render(nm: &NopsyModel) -> Result<Rendered, Vec<String>> {
    let spec = &nm.spec;
    validate(spec)?;
    let cr_name = nm.metadata.name.clone().unwrap_or_default();
    let ns = nm.metadata.namespace.clone();
    let hash = observed_spec_hash(spec);
    let model = spec.served_model_name.as_str();
    let ctx = Ctx {
        cr_name: &cr_name,
        spec,
        serve: args::serve(spec),
    };
    let owner = nm.controller_owner_ref(&()).map(|o| vec![o]);
    let meta = |name: String, l: BTreeMap<String, String>, own: bool| ObjectMeta {
        name: Some(name),
        namespace: ns.clone(),
        labels: Some(l),
        owner_references: if own { owner.clone() } else { None },
        ..ObjectMeta::default()
    };
    let agg = [
        ("nopsy.ai/role", "agg"),
        ("app.kubernetes.io/instance", cr_name.as_str()),
    ];
    let selector: BTreeMap<String, String> = labels(model, &agg);

    // ---- DRA ResourceClaimTemplate ----
    let expr = format!(
        "device.attributes[\"{DEVICE_CLASS}\"].productName == \"{}\"",
        spec.npu.product.as_str()
    );
    let claim = ResourceClaimTemplate {
        metadata: meta(format!("{cr_name}-npu"), labels(model, &[]), true),
        spec: ResourceClaimTemplateSpec {
            spec: ResourceClaimSpec {
                devices: Some(DeviceClaim {
                    requests: Some(vec![DeviceRequest {
                        name: "npu".into(),
                        exactly: Some(ExactDeviceRequest {
                            device_class_name: DEVICE_CLASS.into(),
                            allocation_mode: Some("ExactCount".into()),
                            count: Some(i64::from(spec.npu.devices_per_replica)),
                            selectors: Some(vec![DeviceSelector {
                                cel: Some(CELDeviceSelector { expression: expr }),
                            }]),
                            ..ExactDeviceRequest::default()
                        }),
                        ..DeviceRequest::default()
                    }]),
                    constraints: spec.npu.same_pcie_root.then(|| {
                        vec![DeviceConstraint {
                            requests: Some(vec!["npu".into()]),
                            match_attribute: Some(PCIE_ROOT_ATTR.into()),
                            ..DeviceConstraint::default()
                        }]
                    }),
                    ..DeviceClaim::default()
                }),
            },
            ..ResourceClaimTemplateSpec::default()
        },
    };

    // ---- 컴파일 캐시 PVC ----
    let pvc = PersistentVolumeClaim {
        metadata: meta(format!("{cr_name}-compile-cache"), labels(model, &[]), false),
        spec: Some(PersistentVolumeClaimSpec {
            access_modes: Some(vec!["ReadWriteMany".into()]),
            storage_class_name: spec.compile_cache.storage_class_name.clone(),
            resources: Some(VolumeResourceRequirements {
                requests: Some(BTreeMap::from([(
                    "storage".to_string(),
                    Quantity(spec.compile_cache.size.clone()),
                )])),
                ..VolumeResourceRequirements::default()
            }),
            ..PersistentVolumeClaimSpec::default()
        }),
        ..PersistentVolumeClaim::default()
    };

    // ---- Warm-up Job: 서빙과 같은 이미지·인자 ----
    // Pod에는 `nopsy.ai/model`을 붙이지 않아 telemetry·Service가 서빙 엔드포인트로 오인하지 않게 한다.
    let warm_labels: BTreeMap<String, String> = [
        ("app.kubernetes.io/managed-by", MANAGED_BY),
        ("nopsy.ai/role", "warmup"),
        ("app.kubernetes.io/instance", cr_name.as_str()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let warmup = Job {
        metadata: meta(
            format!("{cr_name}-warmup-{}", &hash[..8]),
            {
                let mut l = labels(model, &[("nopsy.ai/role", "warmup")]);
                l.insert(HASH_KEY.into(), hash[..16].to_string());
                l
            },
            true,
        ),
        spec: Some(JobSpec {
            backoff_limit: Some(1),
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(warm_labels),
                    ..ObjectMeta::default()
                }),
                spec: Some(pod_spec(&ctx, true)),
            },
            ..JobSpec::default()
        }),
        ..Job::default()
    };

    // ---- 서빙 Deployment: NPU가 한정되어 있으므로 maxSurge 0 ----
    let deployment = Deployment {
        metadata: meta(cr_name.clone(), labels(model, &agg), true),
        spec: Some(DeploymentSpec {
            replicas: Some(spec.replicas),
            selector: LabelSelector {
                match_labels: Some(selector.clone()),
                ..LabelSelector::default()
            },
            strategy: Some(DeploymentStrategy {
                type_: Some("RollingUpdate".into()),
                rolling_update: Some(RollingUpdateDeployment {
                    max_surge: Some(IntOrString::Int(0)),
                    max_unavailable: Some(IntOrString::Int(1)),
                }),
            }),
            template: PodTemplateSpec {
                metadata: Some(ObjectMeta {
                    labels: Some(selector.clone()),
                    annotations: Some(BTreeMap::from([(HASH_KEY.to_string(), hash.clone())])),
                    ..ObjectMeta::default()
                }),
                spec: Some(pod_spec(&ctx, false)),
            },
            ..DeploymentSpec::default()
        }),
        ..Deployment::default()
    };

    let service = Service {
        metadata: meta(cr_name.clone(), labels(model, &agg), true),
        spec: Some(ServiceSpec {
            selector: Some(selector),
            ports: Some(vec![ServicePort {
                name: Some("http".into()),
                port: i32::from(PORT),
                target_port: Some(IntOrString::Int(i32::from(PORT))),
                ..ServicePort::default()
            }]),
            ..ServiceSpec::default()
        }),
        ..Service::default()
    };

    let eng = &spec.engine;
    let catalog = ModelSpec {
        name: model.to_string(),
        task: spec.task.into(),
        modalities: spec.modalities.iter().map(|m| (*m).into()).collect(),
        model_impl: Some(effective_impl(spec).as_str().to_string()),
        max_model_len: eng.max_model_len,
        sub_block_size: eng
            .kv_cache
            .prefix_caching
            .then(|| eng.kv_cache.sub_block_size.or(eng.max_num_batched_tokens))
            .flatten(),
        mm_limits: eng.mm_limits.map(Into::into),
    };

    Ok(Rendered {
        spec_hash: hash,
        claim,
        pvc,
        warmup,
        deployment,
        service,
        catalog,
    })
}
