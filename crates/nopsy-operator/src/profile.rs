//! `NopsyProfile` 진단 세션(ARCHITECTURE.md §1.13, §3.12). 검증·모드 선택·렌더는 순수 함수다.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{
    Container, ContainerPort, EmptyDirVolumeSource, EnvVar, Pod, PodSpec, Volume, VolumeMount,
};
use k8s_openapi::api::resource::v1::ResourceClaimTemplate;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::CustomResource;
use kube::{Resource, ResourceExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::args::{DECODE_VLLM_PORT, PORT, Role};
use crate::crd::{NopsyModel, Phase};
use crate::inventory::Inventory;
use crate::render::{Placed, Rendered, render, render_with};

pub const PROFILE_LABEL: &str = "nopsy.ai/profile";
pub const ROLE_LABEL: &str = "nopsy.ai/role";
pub const DRAIN_ANNOTATION: &str = "nopsy.ai/profile-drain";
pub const WARMUP_ANNOTATION: &str = "nopsy.ai/profile-warmup";
pub const PROFILE_DIR: &str = "/profile";
pub const FILE_PORT: i32 = 8081;
pub const SESSION_NAME: &str = "session";

fn default_ttl() -> u32 {
    1800
}

#[derive(CustomResource, Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[kube(
    group = "nopsy.ai",
    version = "v1alpha1",
    kind = "NopsyProfile",
    namespaced,
    status = "NopsyProfileStatus",
    shortname = "np",
    printcolumn = r#"{"name":"Model","type":"string","jsonPath":".spec.model"}"#,
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct NopsyProfileSpec {
    /// 대상 `NopsyModel` 이름.
    pub model: String,
    /// `agg` | `prefill` | `decode`.
    pub role: String,
    #[serde(default = "default_ttl")]
    pub ttl_seconds: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ProfilePhase {
    #[default]
    Pending,
    Preparing,
    Ready,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProfileMode {
    Spare,
    Drain,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyProfileStatus {
    #[serde(default)]
    pub phase: ProfilePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ProfileMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vllm_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

pub fn parse_role(role: &str) -> Option<Role> {
    match role {
        "agg" => Some(Role::Agg),
        "prefill" => Some(Role::Prefill),
        "decode" => Some(Role::Decode),
        _ => None,
    }
}

pub fn role_replicas(nm: &NopsyModel, role: Role) -> i32 {
    if nm.spec.disaggregation.is_none()
        && role == Role::Agg
        && nm.spec.is_auto()
        && let Some(sel) = nm
            .status
            .as_ref()
            .and_then(|s| s.placement.as_ref())
            .and_then(|p| p.selected.as_ref())
    {
        return i32::try_from(sel.replicas).unwrap_or(0);
    }
    match (&nm.spec.disaggregation, role) {
        (None, Role::Agg) => nm.spec.replicas,
        (Some(d), Role::Prefill) => d.prefill.replicas,
        (Some(d), Role::Decode) => d.decode.replicas,
        _ => 0,
    }
}

pub fn devices_needed(nm: &NopsyModel) -> u32 {
    if nm.spec.is_auto()
        && let Some(sel) = nm
            .status
            .as_ref()
            .and_then(|s| s.placement.as_ref())
            .and_then(|p| p.selected.as_ref())
    {
        return sel.group_size;
    }
    nm.spec.npu.devices_per_replica
}

/// 세션을 만들기 전 검증. `active`는 이미 있는 다른 세션 수다.
pub fn validate_session(
    spec: &NopsyProfileSpec,
    model: Option<&NopsyModel>,
    active_others: usize,
) -> Result<Role, Vec<String>> {
    let mut errs = Vec::new();
    if active_others > 0 {
        errs.push("an active profile session already exists".into());
    }
    let Some(role) = parse_role(&spec.role) else {
        errs.push("role must be agg, prefill, or decode".into());
        return Err(errs);
    };
    let Some(nm) = model else {
        errs.push(format!("model {} not found", spec.model));
        return Err(errs);
    };
    if nm.status.as_ref().map(|s| s.phase) != Some(Phase::Ready) {
        errs.push("model must be Ready".into());
    }
    match (&nm.spec.disaggregation, role) {
        (None, Role::Agg) | (Some(_), Role::Prefill | Role::Decode) => {}
        (None, _) => errs.push("role must be agg when the model is not disaggregated".into()),
        (Some(_), Role::Agg) => errs.push("disaggregated model requires role prefill or decode".into()),
    }
    if role_replicas(nm, role) < 1 {
        errs.push("role has no serving replica to profile".into());
    }
    if spec.ttl_seconds == 0 {
        errs.push("ttlSeconds must be greater than 0".into());
    }
    if errs.is_empty() { Ok(role) } else { Err(errs) }
}

pub fn free_devices(inv: &Inventory, product: &str) -> usize {
    inv.nodes_of(product)
        .flat_map(|n| n.cards.iter())
        .map(|c| c.devices.iter().filter(|d| d.owner.is_none()).count())
        .sum()
}

pub fn choose_mode(free: usize, needed: u32) -> ProfileMode {
    if free >= needed as usize {
        ProfileMode::Spare
    } else {
        ProfileMode::Drain
    }
}

/// drain 어노테이션이 있으면 해당 역할 Deployment replica만 하나 줄인다.
pub fn apply_drain(nm: &NopsyModel, rendered: &mut Rendered) {
    let Some(role_name) = nm.metadata.annotations.as_ref().and_then(|a| a.get(DRAIN_ANNOTATION)) else {
        return;
    };
    let Some(role) = parse_role(role_name) else {
        return;
    };
    if let Some(unit) = rendered.units.iter_mut().find(|u| u.role == role) {
        unit.replicas = (unit.replicas - 1).max(0);
        if let Some(spec) = unit.deployment.spec.as_mut() {
            spec.replicas = Some(unit.replicas);
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProfileRender {
    pub claim: ResourceClaimTemplate,
    pub pod: Pod,
    pub vllm_port: u16,
}

const FILE_SERVER: &str = r#"
import json, os
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import unquote
ROOT = "/profile"
def safe(rel):
    parts = rel.split("/")
    return rel.endswith(".pb") and all(p and p not in (".", "..") for p in parts)
class H(BaseHTTPRequestHandler):
    def do_GET(self):
        path = unquote(self.path.split("?", 1)[0])
        if path == "/files":
            names = []
            for dirpath, _, filenames in os.walk(ROOT):
                for n in filenames:
                    rel = os.path.relpath(os.path.join(dirpath, n), ROOT).replace(os.sep, "/")
                    if safe(rel):
                        names.append(rel)
            body = json.dumps(sorted(names)).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.end_headers()
            self.wfile.write(body)
            return
        if path.startswith("/files/"):
            rel = path[len("/files/"):]
            if not safe(rel):
                self.send_response(400); self.end_headers(); return
            full = os.path.realpath(os.path.join(ROOT, rel))
            if not full.startswith(os.path.realpath(ROOT) + os.sep) or not os.path.isfile(full):
                self.send_response(404); self.end_headers(); return
            data = open(full, "rb").read()
            self.send_response(200)
            self.send_header("content-type", "application/octet-stream")
            self.end_headers()
            self.wfile.write(data)
            return
        self.send_response(404); self.end_headers()
    def log_message(self, *args):
        pass
HTTPServer(("0.0.0.0", 8081), H).serve_forever()
"#;

pub fn render_profile(nm: &NopsyModel, profile: &NopsyProfile, role: Role) -> Result<ProfileRender, Vec<String>> {
    let rendered = if nm.spec.is_auto() {
        let choice = nm
            .status
            .as_ref()
            .and_then(|s| s.placement.as_ref())
            .and_then(|p| p.selected.as_ref())
            .ok_or_else(|| vec!["auto placement is not selected".into()])?;
        render_with(nm, Some(&Placed { choice, moving: false }))?
    } else {
        render(nm)?
    };
    let unit = rendered
        .unit(role)
        .ok_or_else(|| vec![format!("role {} is not rendered", role.as_str())])?;
    let session = profile.name_any();
    let ns = profile.namespace();
    let owner = profile.controller_owner_ref(&()).map(|o| vec![o]);
    let mut claim = unit.claim.clone();
    claim.metadata = ObjectMeta {
        name: Some(format!("{session}-npu")),
        namespace: ns.clone(),
        labels: Some(BTreeMap::from([(PROFILE_LABEL.into(), session.clone())])),
        owner_references: owner.clone(),
        ..ObjectMeta::default()
    };

    let mut pod_spec = unit
        .deployment
        .spec
        .as_ref()
        .and_then(|s| s.template.spec.clone())
        .ok_or_else(|| vec!["serving pod template missing".into()])?;
    retarget_claim(&mut pod_spec, &format!("{session}-npu"));
    let vllm = pod_spec
        .containers
        .iter_mut()
        .find(|c| c.name == "vllm")
        .ok_or_else(|| vec!["vllm container missing".into()])?;
    let env = vllm.env.get_or_insert_with(Vec::new);
    env.push(env_var("RBLN_PROFILER", "1"));
    env.push(env_var("RBLN_PROFILER_DIR", PROFILE_DIR));
    vllm.volume_mounts.get_or_insert_with(Vec::new).push(VolumeMount {
        name: "profile".into(),
        mount_path: PROFILE_DIR.into(),
        ..VolumeMount::default()
    });
    let image = vllm.image.clone();
    pod_spec.volumes.get_or_insert_with(Vec::new).push(Volume {
        name: "profile".into(),
        empty_dir: Some(EmptyDirVolumeSource::default()),
        ..Volume::default()
    });
    pod_spec.containers.push(Container {
        name: "profile-files".into(),
        image,
        command: Some(vec!["python3".into(), "-c".into(), FILE_SERVER.into()]),
        ports: Some(vec![ContainerPort {
            name: Some("files".into()),
            container_port: FILE_PORT,
            ..ContainerPort::default()
        }]),
        volume_mounts: Some(vec![VolumeMount {
            name: "profile".into(),
            mount_path: PROFILE_DIR.into(),
            read_only: Some(true),
            ..VolumeMount::default()
        }]),
        ..Container::default()
    });
    pod_spec.restart_policy = Some("Always".into());

    let vllm_port = if role == Role::Decode { DECODE_VLLM_PORT } else { PORT };
    let pod = Pod {
        metadata: ObjectMeta {
            name: Some(format!("{session}-pod")),
            namespace: ns,
            labels: Some(BTreeMap::from([
                ("app.kubernetes.io/managed-by".into(), "nopsy-operator".into()),
                (PROFILE_LABEL.into(), session),
                (ROLE_LABEL.into(), "profile".into()),
            ])),
            owner_references: owner,
            ..ObjectMeta::default()
        },
        spec: Some(pod_spec),
        ..Pod::default()
    };
    Ok(ProfileRender { claim, pod, vllm_port })
}

fn retarget_claim(spec: &mut PodSpec, claim_name: &str) {
    if let Some(claims) = spec.resource_claims.as_mut() {
        for c in claims {
            if c.name == "npu" {
                c.resource_claim_template_name = Some(claim_name.into());
                c.resource_claim_name = None;
            }
        }
    }
}

fn env_var(name: &str, value: &str) -> EnvVar {
    EnvVar {
        name: name.into(),
        value: Some(value.into()),
        ..EnvVar::default()
    }
}
