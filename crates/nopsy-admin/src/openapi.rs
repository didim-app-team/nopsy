//! `utoipa` OpenAPI 3.1 문서(`GET /api/admin/v1/openapi.json` 및 `nopsy-admin openapi`).

use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};

// --- 외부 크레이트(nopsy-common, nopsy-operator) 도메인 타입의 정밀 OpenAPI 스키마 미러 ---

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RoutingStateSchema {
    Healthy,
    Degraded,
    CircuitOpen,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServingRoleSchema {
    Agg,
    Prefill,
    Decode,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceStatusSchema {
    Ready,
    Busy,
    Fault,
    NotFound,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct AllocatedDeviceSchema {
    pub name: String,
    pub uuid: String,
    pub status: DeviceStatusSchema,
    pub rbln_npu_health: Option<u8>,
    pub p_state: Option<String>,
    pub temperature_c: f32,
    pub power_watt: f32,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub utilization_pct: f32,
    pub last_fault_event: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct EndpointSnapshotSchema {
    pub endpoint_id: String,
    pub node_name: String,
    pub pod_name: String,
    pub model_name: String,
    pub serving_role: ServingRoleSchema,
    pub backend_endpoint: String,
    pub npu_product: String,
    pub model_impl: String,
    pub allocated_devices: Vec<AllocatedDeviceSchema>,
    pub vllm_queue_waiting: u32,
    pub vllm_kv_cache_usage_pct: f32,
    pub routing_state: RoutingStateSchema,
    pub weight_multiplier: f32,
    pub updated_at_unix_ms: u64,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskSchema {
    Chat,
    Embedding,
    Rerank,
    AudioTranscription,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModalitySchema {
    Text,
    Image,
    Audio,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct MmLimitsSchema {
    pub max_images: u32,
    pub max_image_bytes: u64,
    pub max_pixels: u64,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct CatalogModelSchema {
    pub name: String,
    pub task: TaskSchema,
    pub modalities: Vec<ModalitySchema>,
    pub model_impl: Option<String>,
    pub max_model_len: u32,
    pub sub_block_size: Option<u32>,
    pub mm_limits: Option<MmLimitsSchema>,
    pub pool_endpoint: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct VirtualTargetSchema {
    pub model: String,
    pub tier: u32,
    pub weight: u32,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct VirtualRuleWhenSchema {
    pub min_input_tokens: Option<u64>,
    pub max_input_tokens: Option<u64>,
    pub has_tools: Option<bool>,
    pub has_images: Option<bool>,
    pub tenant_ids: Option<Vec<String>>,
    pub route_hint: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct VirtualRuleSchema {
    pub name: String,
    pub when: VirtualRuleWhenSchema,
    pub targets: Vec<VirtualTargetSchema>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct VirtualModelSchema {
    pub name: String,
    pub task: TaskSchema,
    pub max_fallback_attempts: u32,
    pub rules: Vec<VirtualRuleSchema>,
    pub default_targets: Vec<VirtualTargetSchema>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProductSpecSchema {
    pub product: String,
    pub devices_per_card: u32,
    pub device_memory_gib: f64,
    #[serde(default)]
    pub allow_card_split: bool,
    pub dtypes: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsySourceSchema {
    pub hf_id: String,
    pub revision: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyNpuSchema {
    pub product: String,
    pub devices_per_replica: u32,
    #[serde(default)]
    pub same_pcie_root: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct NopsyParallelismSchema {
    pub tensor: u32,
    pub pipeline: u32,
    pub data: u32,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyOffloadSchema {
    #[serde(default)]
    pub tier: String,
    pub cpu_max_gb: Option<u32>,
    pub rds_max_chunks: Option<u32>,
    pub rds_buffer_size_mb: Option<u32>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyMmLimitsSchema {
    pub max_images: u32,
    pub max_image_bytes: u64,
    pub max_pixels: u64,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyKvCacheSchema {
    pub dtype: Option<String>,
    pub prefix_caching: Option<bool>,
    pub sub_block_size: Option<u32>,
    pub prefix_match_unit: Option<u32>,
    pub gpu_memory_utilization: Option<f32>,
    pub offload: Option<NopsyOffloadSchema>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyEngineSchema {
    pub model_impl: Option<String>,
    pub max_model_len: u32,
    pub block_size: Option<u32>,
    pub max_num_batched_tokens: Option<u32>,
    pub max_num_seqs: Option<u32>,
    pub parallelism: Option<NopsyParallelismSchema>,
    pub kv_cache: Option<NopsyKvCacheSchema>,
    pub mm_limits: Option<NopsyMmLimitsSchema>,
    #[serde(default)]
    pub extra_args: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyCompileCacheSchema {
    pub storage_class_name: Option<String>,
    pub size: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyResourcesSchema {
    pub cpu: Option<String>,
    pub memory_gb: Option<u32>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyPlacementProfileSchema {
    pub params_b: f64,
    pub weight_dtype: String,
    pub kv_bytes_per_token: u64,
    pub min_concurrent_seqs: Option<u32>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyPlacementSloSchema {
    pub ttft_p95_ms: Option<u32>,
    pub itl_p95_ms: Option<u32>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyPlacementSpecSchema {
    pub mode: Option<String>,
    pub objective: Option<String>,
    pub max_replicas: Option<u32>,
    pub profile: Option<NopsyPlacementProfileSchema>,
    pub slo: Option<NopsyPlacementSloSchema>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyModelSpecSchema {
    pub served_model_name: String,
    pub source: NopsySourceSchema,
    pub task: TaskSchema,
    #[serde(default)]
    pub modalities: Vec<ModalitySchema>,
    pub image: String,
    pub npu: NopsyNpuSchema,
    pub replicas: i32,
    pub engine: NopsyEngineSchema,
    pub compile_cache: NopsyCompileCacheSchema,
    pub resources: Option<NopsyResourcesSchema>,
    pub disaggregation: Option<serde_json::Value>,
    pub placement: Option<NopsyPlacementSpecSchema>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct ConditionSchema {
    #[serde(rename = "type")]
    pub type_: String,
    pub status: String,
    pub reason: Option<String>,
    pub message: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlacementChoiceSchema {
    pub product: String,
    pub group_size: u32,
    pub replicas: u32,
    pub spans_cards: bool,
    pub cards: Vec<String>,
    pub nodes: Vec<String>,
    pub rationale: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlacementAttemptSchema {
    pub group_size: u32,
    pub spans_cards: bool,
    pub outcome: String,
    pub warmup_ttft_ms: Option<f64>,
    pub warmup_itl_ms: Option<f64>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlacementReportSchema {
    pub verdict: String,
    pub kv_usage_pct: Option<f64>,
    pub preemptions: Option<u64>,
    pub ttft_p95_ms: Option<f64>,
    pub itl_p95_ms: Option<f64>,
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlacementStatusSchema {
    pub spec_key: String,
    pub revision: u64,
    pub selected: Option<PlacementChoiceSchema>,
    #[serde(default)]
    pub attempts: Vec<PlacementAttemptSchema>,
    #[serde(default)]
    pub failed_sizes: Vec<u32>,
    pub report: Option<PlacementReportSchema>,
    pub moving: bool,
    pub message: Option<String>,
    #[serde(default)]
    pub conditions: Vec<ConditionSchema>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NopsyModelStatusSchema {
    pub phase: String,
    pub ready_replicas: i32,
    pub observed_spec_hash: Option<String>,
    pub message: Option<String>,
    #[serde(default)]
    pub conditions: Vec<ConditionSchema>,
    pub placement: Option<PlacementStatusSchema>,
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Nopsy Admin API",
        version = "0.1.0",
        description = "Nopsy M8 management API (ClusterIP admin_listener)"
    ),
    paths(
        crate::usage::get_usage,
        crate::keys::list_keys,
        crate::keys::get_key,
        crate::keys::create_key,
        crate::keys::patch_key,
        crate::keys::rotate_key,
        crate::keys::delete_key,
        crate::models::list_endpoints,
        crate::models::list_models,
        crate::models::get_model,
        crate::models::create_model,
        crate::models::update_model,
        crate::models::delete_model,
        crate::models::get_virtual_models,
        crate::models::put_virtual_models,
        crate::ops::get_gateway_config,
        crate::ops::get_placement_specs,
        crate::ops::put_placement_specs,
        crate::ops::get_placement_defrag,
        crate::ops::put_placement_defrag,
        crate::ops::request_model_move,
        crate::monitoring::get_gateway_monitoring,
        crate::monitoring::get_npu_monitoring,
        crate::monitoring::get_placement_monitoring,
        crate::monitoring::stream_circuit_events,
        crate::profiles::list_profiles,
        crate::profiles::get_profile,
        crate::profiles::create_profile,
        crate::profiles::delete_profile,
        crate::profiles::warmup_profile,
        crate::profiles::capture_profile,
        crate::profiles::list_profile_files,
    ),
    components(schemas(
        crate::error::ErrorBody,
        crate::error::ErrorEnvelope,
        crate::usage::UsageGroupBy,
        crate::usage::UsageTotals,
        crate::usage::UsageBucket,
        crate::usage::UsageResponse,
        crate::keys::KeyView,
        crate::keys::KeysListResponse,
        crate::keys::KeyDetailResponse,
        crate::keys::CreateKeyRequest,
        crate::keys::PatchKeyRequest,
        crate::keys::KeyIssuedResponse,
        crate::keys::KeyDeletedResponse,
        RoutingStateSchema,
        ServingRoleSchema,
        DeviceStatusSchema,
        AllocatedDeviceSchema,
        EndpointSnapshotSchema,
        TaskSchema,
        ModalitySchema,
        MmLimitsSchema,
        CatalogModelSchema,
        VirtualTargetSchema,
        VirtualRuleWhenSchema,
        VirtualRuleSchema,
        VirtualModelSchema,
        ProductSpecSchema,
        NopsySourceSchema,
        NopsyNpuSchema,
        NopsyParallelismSchema,
        NopsyOffloadSchema,
        NopsyMmLimitsSchema,
        NopsyKvCacheSchema,
        NopsyEngineSchema,
        NopsyCompileCacheSchema,
        NopsyResourcesSchema,
        NopsyPlacementProfileSchema,
        NopsyPlacementSloSchema,
        NopsyPlacementSpecSchema,
        NopsyModelSpecSchema,
        ConditionSchema,
        PlacementChoiceSchema,
        PlacementAttemptSchema,
        PlacementReportSchema,
        PlacementStatusSchema,
        NopsyModelStatusSchema,
        crate::models::EndpointsResponse,
        crate::models::NopsyModelItem,
        crate::models::ModelsListResponse,
        crate::models::ModelDetailResponse,
        crate::models::ModelDeletedResponse,
        crate::models::CreateModelRequest,
        crate::models::UpdateModelRequest,
        crate::models::ConfirmRequest,
        crate::models::VirtualModelsResponse,
        crate::models::PutVirtualModelsRequest,
        crate::ops::GatewayConfigResponse,
        crate::ops::PlacementSpecsResponse,
        crate::ops::PutPlacementSpecsRequest,
        crate::ops::PlacementDefragView,
        crate::ops::PlacementDefragResponse,
        crate::ops::PutPlacementDefragRequest,
        crate::ops::MoveModelRequest,
        crate::ops::MoveModelResponse,
        crate::monitoring::GatewayGroupKey,
        crate::monitoring::GatewayGroupMetrics,
        crate::monitoring::GatewaySampleView,
        crate::monitoring::GatewayMonitoringResponse,
        crate::monitoring::NpuDeviceMetric,
        crate::monitoring::NpuEndpointMetric,
        crate::monitoring::NpuSamplePoint,
        crate::monitoring::NpuMonitoringResponse,
        crate::monitoring::PlacementModelMetric,
        crate::monitoring::PlacementNodeMetric,
        crate::monitoring::PlacementProductMetric,
        crate::monitoring::PlacementSamplePoint,
        crate::monitoring::PlacementMonitoringResponse,
        crate::monitoring::SequencedCircuitEvent,
        crate::profiles::CreateProfileRequest,
        crate::profiles::ProfileView,
        crate::profiles::ProfilesResponse,
        crate::profiles::CaptureRequest,
        crate::profiles::CaptureResponse,
        crate::profiles::ProfileFilesResponse,
    ))
)]
pub struct ApiDoc;

pub async fn get_openapi() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

pub fn openapi_json() -> String {
    serde_json::to_string_pretty(&ApiDoc::openapi()).expect("serialize OpenAPI JSON")
}
