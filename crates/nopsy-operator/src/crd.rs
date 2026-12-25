//! `NopsyModel` CRD (ARCHITECTURE.md §3.10).

use kube::CustomResource;
use nopsy_common::{MmLimits, Modality, Task};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum Product {
    #[serde(rename = "RBLN-CA22")]
    Ca22,
    #[serde(rename = "RBLN-CA25")]
    Ca25,
    #[serde(rename = "RBLN-CR13")]
    Cr13,
}

impl Product {
    pub fn as_str(self) -> &'static str {
        match self {
            Product::Ca22 => "RBLN-CA22",
            Product::Ca25 => "RBLN-CA25",
            Product::Cr13 => "RBLN-CR13",
        }
    }

    pub fn is_atom(self) -> bool {
        matches!(self, Product::Ca22 | Product::Ca25)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ModelImpl {
    Transformers,
    Vllm,
}

impl ModelImpl {
    pub fn as_str(self) -> &'static str {
        match self {
            ModelImpl::Transformers => "transformers",
            ModelImpl::Vllm => "vllm",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub hf_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

fn default_false() -> bool {
    false
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Npu {
    pub product: Product,
    pub devices_per_replica: u32,
    #[serde(default = "default_false")]
    pub same_pcie_root: bool,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Parallelism {
    #[serde(default = "one")]
    pub tensor: u32,
    #[serde(default = "one")]
    pub pipeline: u32,
    #[serde(default = "one")]
    pub data: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum KvDtype {
    #[default]
    Auto,
    Fp8,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OffloadTier {
    #[default]
    None,
    Cpu,
    Rds,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Offload {
    #[serde(default)]
    pub tier: OffloadTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_max_gb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rds_max_chunks: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rds_buffer_size_mb: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KvCache {
    #[serde(default)]
    pub dtype: KvDtype,
    #[serde(default)]
    pub prefix_caching: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_block_size: Option<u32>,
    /// state-space 하이브리드 모델 전용(`subBlockSize`와 동시 지정 불가).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix_match_unit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_memory_utilization: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offload: Option<Offload>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Engine {
    /// 생략 시 ATOM은 `transformers`, `RBLN-CR13`은 거절(`auto` 금지).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_impl: Option<ModelImpl>,
    pub max_model_len: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_size: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_num_batched_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_num_seqs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallelism: Option<Parallelism>,
    #[serde(default)]
    pub kv_cache: KvCache,
    /// 카탈로그에 실릴 VLM 미디어 한도(이미지 모달리티 모델만).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mm_limits: Option<MmLimitsSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MmLimitsSpec {
    pub max_images: u32,
    pub max_image_bytes: u64,
    pub max_pixels: u64,
}

impl From<MmLimitsSpec> for MmLimits {
    fn from(s: MmLimitsSpec) -> Self {
        MmLimits {
            max_images: s.max_images,
            max_image_bytes: s.max_image_bytes,
            max_pixels: s.max_pixels,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompileCache {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    pub size: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Resources {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<String>,
    /// Pod 메모리 `limits`(GiB). `offload.tier: cpu`이면 `cpuMaxGb`보다 커야 한다.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_gb: Option<u32>,
}

/// `Task`는 `nopsy-common`의 `snake_case` 열거형을 그대로 쓰므로 스키마용 래퍼를 둔다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Chat,
    Embedding,
    Rerank,
    AudioTranscription,
}

impl From<TaskKind> for Task {
    fn from(t: TaskKind) -> Self {
        match t {
            TaskKind::Chat => Task::Chat,
            TaskKind::Embedding => Task::Embedding,
            TaskKind::Rerank => Task::Rerank,
            TaskKind::AudioTranscription => Task::AudioTranscription,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModalityKind {
    Text,
    Image,
    Audio,
}

impl From<ModalityKind> for Modality {
    fn from(m: ModalityKind) -> Self {
        match m {
            ModalityKind::Text => Modality::Text,
            ModalityKind::Image => Modality::Image,
            ModalityKind::Audio => Modality::Audio,
        }
    }
}

fn default_modalities() -> Vec<ModalityKind> {
    vec![ModalityKind::Text]
}

fn default_replicas() -> i32 {
    1
}

fn default_true() -> bool {
    true
}

fn default_gateway_class() -> String {
    "istio".into()
}

fn default_non_cached_tokens() -> u32 {
    1
}

/// P/D 분리의 한 역할(prefill 또는 decode). 두 역할은 같은 모델·이미지·`blockSize`·KV dtype을 공유한다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RoleSpec {
    #[serde(default = "default_replicas")]
    pub replicas: i32,
    pub parallelism: Parallelism,
    pub max_num_seqs: u32,
    /// decode 전용(`parallelism.data > 1` 필요).
    #[serde(default)]
    pub expert_parallel: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_memory_utilization: Option<f32>,
    /// 역할별 추가 인자. 두 역할이 일치해야 하는 플래그(`--model*`·`--kv-cache-dtype`·`--speculative-config` 등)는 금지.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Rdma {
    /// Pod당 dranet RoCE NIC 수(기준 설계: 활성 1 + 대기 1 = 2).
    #[serde(default = "one")]
    pub nics_per_pod: u32,
    /// NPU와 NIC를 같은 NUMA 노드에서 할당(`resource.kubernetes.io/numaNode`).
    #[serde(default = "default_true")]
    pub same_numa: bool,
}

impl Default for Rdma {
    fn default() -> Self {
        Self {
            nics_per_pod: 1,
            same_numa: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Router {
    /// llm-d Endpoint Picker(EPP) 이미지.
    pub epp_image: String,
    /// llm-d routing sidecar 이미지(decode Pod).
    pub routing_sidecar_image: String,
    #[serde(default = "default_gateway_class")]
    pub gateway_class_name: String,
    /// `gateway`가 호출할 풀 진입점 URL. `istio`가 아니면 필수(기본: `http://<cr>-gateway-istio.<ns>.svc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_url: Option<String>,
    /// `prefix-based-pd-decider.nonCachedTokens`: 캐시되지 않은 토큰이 이 값 미만이면 prefill을 생략.
    #[serde(default = "default_non_cached_tokens")]
    pub non_cached_tokens: u32,
}

/// P/D 분리 서빙(`RBLN-CR13` + `vllm`, M6). 지정하면 `replicas`·`engine.parallelism`·`engine.maxNumSeqs`는 쓰지 않는다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Disaggregation {
    pub prefill: RoleSpec,
    pub decode: RoleSpec,
    /// `--speculative-config` JSON. 두 역할에 같은 값이 들어간다(EAGLE-3는 prefill에도 필요).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speculative_config: Option<String>,
    #[serde(default)]
    pub rdma: Rdma,
    /// `RblnNixlConnector` `chunk_mode`(양 역할 동일).
    #[serde(default)]
    pub chunk_mode: bool,
    pub router: Router,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PlacementMode {
    /// 사람이 `npu.devicesPerReplica`·병렬화·`replicas`를 직접 지정(기본).
    #[default]
    Manual,
    /// operator가 재고와 모델 프로파일로 배치를 고른다(M7).
    Auto,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Objective {
    /// 작은 그룹 × 많은 replica.
    #[default]
    Throughput,
    /// 카드 안에서 끝나는 큰 그룹 우선.
    Latency,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WeightDtype {
    #[default]
    Fp16,
    Bf16,
    Int8,
    Fp8,
}

fn default_one_u32() -> u32 {
    1
}

/// 배치 플래너 입력: HF id만으로는 크기를 알 수 없으므로 사용자가 선언한다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelProfile {
    /// 파라미터 수(십억 단위).
    pub params_b: f64,
    #[serde(default)]
    pub weight_dtype: WeightDtype,
    /// 토큰당 KV 캐시 바이트(레이어 × 2 × KV 헤드 × 헤드 차원 × dtype 바이트).
    pub kv_bytes_per_token: u64,
    /// 동시에 `maxModelLen`까지 차 있다고 가정할 최소 시퀀스 수.
    #[serde(default = "default_one_u32")]
    pub min_concurrent_seqs: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Slo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_p95_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itl_p95_ms: Option<u32>,
}

/// 자동 배치 설정(M7). `mode: auto`이면 `npu.devicesPerReplica`·`engine.parallelism`·`replicas`는 플래너가 정한다.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    #[serde(default)]
    pub mode: PlacementMode,
    #[serde(default)]
    pub objective: Objective,
    /// replica 상한(생략 시 `spec.replicas`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_replicas: Option<u32>,
    /// `mode: auto`이면 필수.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ModelProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slo: Option<Slo>,
}

#[derive(CustomResource, Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[kube(
    group = "nopsy.ai",
    version = "v1alpha1",
    kind = "NopsyModel",
    namespaced,
    status = "NopsyModelStatus",
    shortname = "nm",
    printcolumn = r#"{"name":"Model","type":"string","jsonPath":".spec.servedModelName"}"#,
    printcolumn = r#"{"name":"Phase","type":"string","jsonPath":".status.phase"}"#,
    printcolumn = r#"{"name":"Ready","type":"integer","jsonPath":".status.readyReplicas"}"#
)]
#[serde(rename_all = "camelCase")]
pub struct NopsyModelSpec {
    pub served_model_name: String,
    pub source: Source,
    pub task: TaskKind,
    #[serde(default = "default_modalities")]
    pub modalities: Vec<ModalityKind>,
    pub image: String,
    pub npu: Npu,
    #[serde(default = "default_replicas")]
    pub replicas: i32,
    pub engine: Engine,
    pub compile_cache: CompileCache,
    #[serde(default)]
    pub resources: Resources,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disaggregation: Option<Disaggregation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<Placement>,
}

impl NopsyModelSpec {
    pub fn is_auto(&self) -> bool {
        self.placement.as_ref().is_some_and(|p| p.mode == PlacementMode::Auto)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Phase {
    #[default]
    Pending,
    Invalid,
    WarmingUp,
    Ready,
    Degraded,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyModelStatus {
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub ready_replicas: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_spec_hash: Option<String>,
    /// 사람이 읽는 사유(검증 오류·Warm-up 실패 등).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<PlacementStatus>,
}

/// 플래너가 고른 배치(한 번 정하면 재고가 변해도 spec 지문이 같은 동안 유지한다).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlacementChoice {
    pub product: String,
    pub group_size: u32,
    pub replicas: u32,
    pub spans_cards: bool,
    /// 허용 카드(`sid`) 목록 — DRA claim 셀렉터로 고정된다.
    pub cards: Vec<String>,
    pub nodes: Vec<String>,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlacementAttempt {
    pub group_size: u32,
    pub spans_cards: bool,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warmup_ttft_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warmup_itl_ms: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlacementReport {
    /// `Pass` | `Warn` | `Unknown`
    pub verdict: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kv_usage_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preemptions: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_p95_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub itl_p95_ms: Option<f64>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlacementStatus {
    /// 플래너 입력(제품·프로파일·엔진 등)의 지문. 바뀌면 재계획한다.
    pub spec_key: String,
    /// 재배치(이동) 리비전. 어노테이션 요청은 더 큰 리비전만 채택한다.
    #[serde(default)]
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<PlacementChoice>,
    #[serde(default)]
    pub attempts: Vec<PlacementAttempt>,
    /// Warm-up이 실패한 그룹 크기(다음 후보 선택에서 제외).
    #[serde(default)]
    pub failed_sizes: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<PlacementReport>,
    /// 재배치 롤아웃이 끝나기 전까지 `true`.
    #[serde(default)]
    pub moving: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Condition {
    #[serde(rename = "type")]
    pub type_: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}
