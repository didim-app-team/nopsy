//! 순수 함수 렌더러: `NopsyModel` → 서빙 리소스 (ARCHITECTURE.md §3.10). K8s API를 호출하지 않는다.

use std::collections::BTreeMap;

use k8s_openapi::api::apps::v1::{Deployment, DeploymentSpec, DeploymentStrategy, RollingUpdateDeployment};
use k8s_openapi::api::batch::v1::{Job, JobSpec};
use k8s_openapi::api::core::v1::{
    Affinity, Container, ContainerPort, EmptyDirVolumeSource, EnvVar, EnvVarSource, HTTPGetAction, NodeAffinity,
    NodeSelector, NodeSelectorRequirement, NodeSelectorTerm, ObjectFieldSelector, PersistentVolumeClaim,
    PersistentVolumeClaimSpec, PersistentVolumeClaimVolumeSource, PodResourceClaim, PodSpec, PodTemplateSpec, Probe,
    ResourceClaim, ResourceRequirements, Service, ServicePort, ServiceSpec, TCPSocketAction, Volume, VolumeMount,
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

use crate::args::{self, CACHE_ROOT, PORT, Role};
use crate::crd::{NopsyModel, NopsyModelSpec, OffloadTier, PlacementChoice, TaskKind};
use crate::hash::observed_spec_hash;
use crate::inventory::INSTANCE_LABEL;
use crate::placement::{self, pin_hash};
use crate::router;
use crate::validate::{effective_impl, validate};

pub const DEVICE_CLASS: &str = "npu.rebellions.ai";
pub const PCIE_ROOT_ATTR: &str = "resource.kubernetes.io/pcieRoot";
pub const NUMA_NODE_ATTR: &str = "resource.kubernetes.io/numaNode";
/// dranet(RoCE NIC DRA 드라이버) DeviceClass·드라이버 이름.
pub const NIC_DEVICE_CLASS: &str = "dranet";
pub const NIC_DRIVER: &str = "dra.net";
pub const MANAGED_BY: &str = "nopsy-operator";
pub const CATALOG_CONFIGMAP: &str = "nopsy-model-catalog";
/// Warm-up Job 라벨(앞 16자)·Deployment Pod 템플릿 어노테이션(전체)에 기록하는 `observedSpecHash` 키.
pub const HASH_KEY: &str = "nopsy.ai/spec-hash";

/// Cold Compile을 견디는 기동 프로브: 10s × 720 = 최대 2시간.
const STARTUP_FAILURE_THRESHOLD: i32 = 720;
const STARTUP_BUDGET_SECS: i32 = 7200;
const READY_PATH: &str = "/v1/models";
const LIVE_PATH: &str = "/health";

/// 하나의 Deployment 단위: 에이전트(`agg`) 1개 또는 P/D의 prefill·decode 각 1개.
#[derive(Debug, Clone)]
pub struct Unit {
    pub role: Role,
    /// 목표 레플리카 수(agg: `spec.replicas`, P/D: 역할별).
    pub replicas: i32,
    pub claim: ResourceClaimTemplate,
    pub warmup: Job,
    pub deployment: Deployment,
}

#[derive(Debug, Clone)]
pub struct Rendered {
    pub spec_hash: String,
    /// 소유자 참조를 붙이지 않는다(CR 삭제 시에도 컴파일 캐시 보존).
    pub pvc: PersistentVolumeClaim,
    /// agg: 1개, P/D: prefill·decode 순서의 2개.
    pub units: Vec<Unit>,
    /// agg: 모델 Service 1개, P/D: 없음(풀 진입은 `extras`의 Gateway).
    pub services: Vec<Service>,
    /// P/D 라우터(EPP·InferencePool·Gateway·HTTPRoute 등). `apiVersion`/`kind`/`metadata`를 가진 오브젝트.
    pub extras: Vec<serde_json::Value>,
    /// 게이트웨이 `models.yaml`의 항목.
    pub catalog: ModelSpec,
}

impl Rendered {
    pub fn unit(&self, role: Role) -> Option<&Unit> {
        self.units.iter().find(|u| u.role == role)
    }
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

/// 자동 배치(M7) 렌더 힌트: 플래너가 고른 선택 + 이동 중 여부.
#[derive(Debug, Clone)]
pub struct Placed<'a> {
    pub choice: &'a PlacementChoice,
    /// 재배치 롤아웃 중이면 새 Pod를 먼저 띄운다(`maxSurge 1`).
    pub moving: bool,
}

/// Warm-up 컨테이너 스크립트: 서버를 띄워 `/v1/models`가 응답하면(컴파일·warm-up 완료) 서버를 종료하고 성공으로 끝낸다.
/// `measure_model`이 있으면 종료 전에 짧은 요청 2회로 TTFT·토큰 간 지연을 재서 종료 메시지(`/dev/termination-log`)에 남긴다
/// (측정 실패는 Warm-up 실패가 아니다).
fn warmup_script(port: u16, measure_model: Option<&str>) -> String {
    let measure = measure_model.map_or_else(String::new, |m| {
        let req = |n: u32| {
            format!(
                "curl -s -o /dev/null -w '%{{time_total}}' -H 'content-type: application/json' \
-d '{{\"model\":\"{m}\",\"prompt\":\"Hello\",\"max_tokens\":{n},\"temperature\":0}}' \
http://127.0.0.1:{port}/v1/completions"
            )
        };
        format!(
            "t1=$({}) && t2=$({}) && awk -v a=\"$t1\" -v b=\"$t2\" \
'BEGIN{{printf \"ttft_ms=%.1f itl_ms=%.2f\", a*1000, (b-a)*1000/64}}' > /dev/termination-log || true; ",
            req(1),
            req(65)
        )
    });
    format!(
        "vllm \"$@\" & pid=$!; \
until curl -sf http://127.0.0.1:{port}/v1/models >/dev/null; do \
kill -0 $pid 2>/dev/null || {{ wait $pid; exit 1; }}; sleep 5; done; \
{measure}kill $pid; wait $pid; exit 0"
    )
}

struct Ctx<'a> {
    cr_name: &'a str,
    ns: &'a str,
    spec: &'a NopsyModelSpec,
    role: Role,
    serve: args::Serve,
    placed: Option<&'a Placed<'a>>,
}

impl Ctx<'_> {
    /// 리소스 이름 접두: agg는 CR 이름, P/D는 `<cr>-<role>`.
    fn base(&self) -> String {
        match self.role {
            Role::Agg => self.cr_name.to_string(),
            r => format!("{}-{}", self.cr_name, r.as_str()),
        }
    }

    /// claim 템플릿 이름. 자동 배치는 카드 핀이 바뀌면 이름이 바뀐다(`ResourceClaimTemplate.spec`은 불변).
    fn claim_name(&self) -> String {
        match self.placed {
            Some(p) => format!("{}-npu-{}", self.base(), pin_hash(p.choice)),
            None => format!("{}-npu", self.base()),
        }
    }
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
    let port = c.serve.port;
    let mut env_vars = env(&c.serve.env);
    if c.role != Role::Agg {
        // `$(POD_IP)`(KV 이벤트 토픽·NIXL side channel)가 치환되려면 먼저 정의되어야 한다.
        env_vars.insert(
            0,
            EnvVar {
                name: "POD_IP".into(),
                value_from: Some(EnvVarSource {
                    field_ref: Some(ObjectFieldSelector {
                        field_path: "status.podIP".into(),
                        ..ObjectFieldSelector::default()
                    }),
                    ..EnvVarSource::default()
                }),
                ..EnvVar::default()
            },
        );
    }
    let main = Container {
        name: "vllm".into(),
        image: Some(spec.image.clone()),
        command: Some(if warmup {
            let measure =
                (c.placed.is_some() && spec.task == TaskKind::Chat).then_some(spec.served_model_name.as_str());
            vec![
                "/bin/sh".into(),
                "-c".into(),
                warmup_script(port, measure),
                "vllm-warmup".into(),
            ]
        } else {
            vec!["vllm".into()]
        }),
        args: Some(c.serve.args.clone()),
        env: Some(env_vars),
        ports: Some(vec![ContainerPort {
            name: Some("http".into()),
            container_port: i32::from(port),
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
        startup_probe: (!warmup).then(|| http_probe(port, 10, STARTUP_FAILURE_THRESHOLD, READY_PATH)),
        readiness_probe: (!warmup).then(|| http_probe(port, 10, 3, READY_PATH)),
        liveness_probe: (!warmup).then(|| http_probe(port, 10, 3, LIVE_PATH)),
        ..Container::default()
    };
    // RDS(lmcache-rbln)는 agg 또는 P/D의 prefill에만 쓴다.
    let rds = c
        .spec
        .engine
        .kv_cache
        .offload
        .as_ref()
        .is_some_and(|o| o.tier == OffloadTier::Rds)
        && c.role != Role::Decode;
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
    let mut containers = vec![main];
    if c.role == Role::Decode
        && !warmup
        && let Some(d) = &spec.disaggregation
    {
        // routing sidecar가 풀 진입 포트(`PORT`)를 받아 prefill → 로컬 decode 순으로 중계한다.
        containers.push(Container {
            name: "routing-sidecar".into(),
            image: Some(d.router.routing_sidecar_image.clone()),
            args: Some(vec![
                format!("--port={PORT}"),
                format!("--vllm-port={port}"),
                "--connector=nixlv2".into(),
                "--secure-proxy=false".into(),
            ]),
            ports: Some(vec![ContainerPort {
                name: Some("pool".into()),
                container_port: i32::from(PORT),
                ..ContainerPort::default()
            }]),
            readiness_probe: Some(Probe {
                tcp_socket: Some(TCPSocketAction {
                    port: IntOrString::Int(i32::from(PORT)),
                    ..TCPSocketAction::default()
                }),
                period_seconds: Some(10),
                ..Probe::default()
            }),
            ..Container::default()
        });
    }
    PodSpec {
        containers,
        init_containers: init.map(|i| vec![i]),
        resource_claims: Some(vec![PodResourceClaim {
            name: "npu".into(),
            resource_claim_template_name: Some(c.claim_name()),
            ..PodResourceClaim::default()
        }]),
        node_selector: rds.then(|| BTreeMap::from([("rebellions.ai/rds.present".to_string(), "true".to_string())])),
        affinity: c.placed.map(|p| Affinity {
            node_affinity: Some(NodeAffinity {
                required_during_scheduling_ignored_during_execution: Some(NodeSelector {
                    node_selector_terms: vec![NodeSelectorTerm {
                        match_expressions: Some(vec![NodeSelectorRequirement {
                            key: "kubernetes.io/hostname".into(),
                            operator: "In".into(),
                            values: Some(p.choice.nodes.clone()),
                        }]),
                        ..NodeSelectorTerm::default()
                    }],
                }),
                ..NodeAffinity::default()
            }),
            ..Affinity::default()
        }),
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

fn http_probe(port: u16, period: i32, failures: i32, path: &str) -> Probe {
    Probe {
        http_get: Some(HTTPGetAction {
            path: Some(path.into()),
            port: IntOrString::Int(i32::from(port)),
            ..HTTPGetAction::default()
        }),
        period_seconds: Some(period),
        failure_threshold: Some(failures),
        ..Probe::default()
    }
}

/// DRA claim: NPU(+ P/D면 dranet RoCE NIC). 두 역할은 같은 NPU 수를 요청한다.
fn claim_template(c: &Ctx, meta: ObjectMeta) -> ResourceClaimTemplate {
    let spec = c.spec;
    let mut expr = format!(
        "device.attributes[\"{DEVICE_CLASS}\"].productName == \"{}\"",
        spec.npu.product.as_str()
    );
    if let Some(p) = c.placed {
        // 플래너가 고른 카드만 쓰게 고정한다.
        let cards: Vec<String> = p.choice.cards.iter().map(|s| format!("\"{s}\"")).collect();
        expr.push_str(&format!(
            " && device.attributes[\"{DEVICE_CLASS}\"].sid in [{}]",
            cards.join(", ")
        ));
    }
    let mut requests = vec![DeviceRequest {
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
    }];
    let mut constraints: Vec<DeviceConstraint> = Vec::new();
    if c.placed
        .is_some_and(|p| !p.choice.spans_cards && p.choice.group_size > 1)
    {
        // 카드 안 그룹은 같은 카드(같은 `sid`)에서만 할당한다.
        constraints.push(DeviceConstraint {
            requests: Some(vec!["npu".into()]),
            match_attribute: Some(format!("{DEVICE_CLASS}/sid")),
            ..DeviceConstraint::default()
        });
    }
    if spec.npu.same_pcie_root {
        constraints.push(DeviceConstraint {
            requests: Some(vec!["npu".into()]),
            match_attribute: Some(PCIE_ROOT_ATTR.into()),
            ..DeviceConstraint::default()
        });
    }
    if let Some(d) = spec.disaggregation.as_ref().filter(|_| c.role != Role::Agg) {
        requests.push(DeviceRequest {
            name: "nic".into(),
            exactly: Some(ExactDeviceRequest {
                device_class_name: NIC_DEVICE_CLASS.into(),
                allocation_mode: Some("ExactCount".into()),
                count: Some(i64::from(d.rdma.nics_per_pod)),
                selectors: Some(vec![DeviceSelector {
                    cel: Some(CELDeviceSelector {
                        expression: format!("device.attributes[\"{NIC_DRIVER}\"].rdma == true"),
                    }),
                }]),
                ..ExactDeviceRequest::default()
            }),
            ..DeviceRequest::default()
        });
        if d.rdma.same_numa {
            // KV 전송이 NUMA 경계를 넘지 않도록 NPU와 NIC를 같은 NUMA 노드에서 받는다.
            constraints.push(DeviceConstraint {
                requests: Some(vec!["npu".into(), "nic".into()]),
                match_attribute: Some(NUMA_NODE_ATTR.into()),
                ..DeviceConstraint::default()
            });
        }
        if d.rdma.nics_per_pod >= 2 {
            // 서로 다른 물리 NIC(다른 PCIe 루트)를 고른다.
            constraints.push(DeviceConstraint {
                requests: Some(vec!["nic".into()]),
                distinct_attribute: Some(PCIE_ROOT_ATTR.into()),
                ..DeviceConstraint::default()
            });
        }
    }
    ResourceClaimTemplate {
        metadata: meta,
        spec: ResourceClaimTemplateSpec {
            metadata: c.placed.map(|_| ObjectMeta {
                labels: Some(BTreeMap::from([(
                    INSTANCE_LABEL.to_string(),
                    placement::instance(c.ns, c.cr_name),
                )])),
                ..ObjectMeta::default()
            }),
            spec: ResourceClaimSpec {
                devices: Some(DeviceClaim {
                    requests: Some(requests),
                    constraints: (!constraints.is_empty()).then_some(constraints),
                    ..DeviceClaim::default()
                }),
            },
        },
    }
}

pub fn render(nm: &NopsyModel) -> Result<Rendered, Vec<String>> {
    render_with(nm, None)
}

/// 자동 배치(`placement.mode: auto`)는 플래너 선택(`placed`)이 있어야 렌더링된다. 수동 모드는 `placed`를 무시한다.
pub fn render_with(nm: &NopsyModel, placed: Option<&Placed>) -> Result<Rendered, Vec<String>> {
    let effective;
    let (spec, placed) = if nm.spec.is_auto() {
        let mut errs = placement::validate_auto(&nm.spec);
        if let Err(e) = validate(&placement::provisional_spec(&nm.spec)) {
            errs.extend(e);
        }
        if !errs.is_empty() {
            return Err(errs);
        }
        let Some(p) = placed else {
            return Err(vec!["placement.mode auto: no placement decided yet".into()]);
        };
        effective = placement::effective_spec(&nm.spec, p.choice);
        validate(&effective)?;
        (&effective, Some(p))
    } else {
        validate(&nm.spec)?;
        (&nm.spec, None)
    };
    let cr_name = nm.metadata.name.clone().unwrap_or_default();
    let ns = nm.metadata.namespace.clone();
    let hash = observed_spec_hash(spec);
    let model = spec.served_model_name.as_str();
    let owner = nm.controller_owner_ref(&()).map(|o| vec![o]);
    let meta = |name: String, l: BTreeMap<String, String>, own: bool| ObjectMeta {
        name: Some(name),
        namespace: ns.clone(),
        labels: Some(l),
        owner_references: if own { owner.clone() } else { None },
        ..ObjectMeta::default()
    };

    // ---- 컴파일 캐시 PVC (모든 역할이 공유) ----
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

    let roles: Vec<(Role, i32)> = match &spec.disaggregation {
        None => vec![(Role::Agg, spec.replicas)],
        Some(d) => vec![(Role::Prefill, d.prefill.replicas), (Role::Decode, d.decode.replicas)],
    };
    let mut units = Vec::new();
    let mut services = Vec::new();
    for (role, replicas) in roles {
        let ctx = Ctx {
            cr_name: &cr_name,
            ns: ns.as_deref().unwrap_or(""),
            spec,
            role,
            serve: args::serve_role(spec, role),
            placed,
        };
        let base = ctx.base();
        let role_labels: Vec<(&str, &str)> = {
            let mut v = vec![
                ("nopsy.ai/role", role.as_str()),
                ("app.kubernetes.io/instance", cr_name.as_str()),
            ];
            if role != Role::Agg {
                // llm-d EPP의 `prefill-filter`/`decode-filter`가 읽는 라벨.
                v.push(("llm-d.ai/role", role.as_str()));
            }
            v
        };
        let selector: BTreeMap<String, String> = labels(model, &role_labels);

        let claim = claim_template(&ctx, meta(ctx.claim_name(), labels(model, &[]), true));

        // Warm-up Job: 서빙과 같은 이미지·인자. Pod에는 `nopsy.ai/model`을 붙이지 않아
        // telemetry·Service·InferencePool이 서빙 엔드포인트로 오인하지 않게 한다.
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
                format!("{base}-warmup-{}", &hash[..8]),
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

        // 서빙 Deployment: NPU가 한정되어 있으므로 maxSurge 0. 재배치(이동) 롤아웃만 새 카드에 먼저 띄운다(make-before-break).
        let (max_surge, max_unavailable) = match placed {
            Some(p) if p.moving => (1, i32::from(replicas >= 2)),
            _ => (0, 1),
        };
        let deployment = Deployment {
            metadata: meta(base.clone(), labels(model, &role_labels), true),
            spec: Some(DeploymentSpec {
                replicas: Some(replicas),
                selector: LabelSelector {
                    match_labels: Some(selector.clone()),
                    ..LabelSelector::default()
                },
                progress_deadline_seconds: Some(STARTUP_BUDGET_SECS),
                strategy: Some(DeploymentStrategy {
                    type_: Some("RollingUpdate".into()),
                    rolling_update: Some(RollingUpdateDeployment {
                        max_surge: Some(IntOrString::Int(max_surge)),
                        max_unavailable: Some(IntOrString::Int(max_unavailable)),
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

        if role == Role::Agg {
            services.push(Service {
                metadata: meta(cr_name.clone(), labels(model, &role_labels), true),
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
            });
        }
        units.push(Unit {
            role,
            replicas,
            claim,
            warmup,
            deployment,
        });
    }

    let extras = match (&spec.disaggregation, &ns) {
        (Some(d), Some(ns)) => router::render(nm, d, ns),
        (Some(d), None) => router::render(nm, d, ""),
        _ => Vec::new(),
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
        pool_endpoint: spec
            .disaggregation
            .as_ref()
            .map(|d| router::pool_endpoint(&cr_name, ns.as_deref().unwrap_or(""), d)),
    };

    Ok(Rendered {
        spec_hash: hash,
        pvc,
        units,
        services,
        extras,
        catalog,
    })
}
