//! `NopsyModel` 검증(ARCHITECTURE.md §3.10): 위반 사유를 모두 모아 반환한다.

use crate::crd::{
    Disaggregation, KvDtype, ModalityKind, ModelImpl, NopsyModelSpec, OffloadTier, Parallelism, Product, RoleSpec,
    TaskKind,
};

pub fn validate(spec: &NopsyModelSpec) -> Result<(), Vec<String>> {
    let mut e: Vec<String> = Vec::new();
    let eng = &spec.engine;
    let product = spec.npu.product;
    let pooling = matches!(spec.task, TaskKind::Embedding | TaskKind::Rerank);
    let imp = effective_impl(spec);

    // ---- 기본 필드 ----
    let name = &spec.served_model_name;
    let name_ok = !name.is_empty()
        && name.len() <= 63
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !name_ok {
        e.push(format!(
            "servedModelName `{name}` must match [A-Za-z0-9][A-Za-z0-9._-]{{0,62}} (it becomes a label value)"
        ));
    }
    if spec.source.hf_id.is_empty() {
        e.push("source.hfId is required".into());
    }
    if spec.image.is_empty() {
        e.push("image is required".into());
    }
    if spec.replicas < 0 {
        e.push("replicas must be >= 0".into());
    }
    if spec.npu.devices_per_replica == 0 {
        e.push("npu.devicesPerReplica must be >= 1".into());
    }
    if spec.compile_cache.size.is_empty() {
        e.push("compileCache.size is required".into());
    }
    if eng.max_model_len == 0 {
        e.push("engine.maxModelLen must be > 0".into());
    }

    // ---- 태스크·모달리티 ----
    let has = |m: ModalityKind| spec.modalities.contains(&m);
    if spec.task == TaskKind::AudioTranscription {
        if !has(ModalityKind::Audio) {
            e.push("task audio_transcription requires modalities to include audio".into());
        }
    } else if !has(ModalityKind::Text) {
        e.push("modalities must include text for this task".into());
    }
    if eng.mm_limits.is_some() && !has(ModalityKind::Image) {
        e.push("engine.mmLimits requires the image modality".into());
    }

    // ---- 제품 × modelImpl × 장치·병렬화 ----
    match (product.is_atom(), eng.model_impl) {
        (true, Some(ModelImpl::Vllm)) => e.push(format!(
            "{} supports only modelImpl transformers (vllm is not available on ATOM)",
            product.as_str()
        )),
        (false, None) if !pooling => e.push(format!(
            "modelImpl is required for {} (auto is not allowed)",
            product.as_str()
        )),
        _ => {}
    }
    if pooling && eng.model_impl == Some(ModelImpl::Vllm) {
        e.push("embedding/rerank tasks require modelImpl transformers (--runner pooling)".into());
    }
    if spec.task == TaskKind::AudioTranscription && imp == ModelImpl::Vllm {
        e.push("audio_transcription requires modelImpl transformers (Whisper is encoder-decoder)".into());
    }
    let par = eng.parallelism;
    let devices = spec.npu.devices_per_replica;
    if product.is_atom() {
        if par.is_some() {
            e.push("engine.parallelism is not allowed on ATOM (use npu.devicesPerReplica)".into());
        }
    } else if imp == ModelImpl::Transformers {
        if devices != 1 {
            e.push("RBLN-CR13 with transformers supports only npu.devicesPerReplica == 1".into());
        }
        if par.is_some() {
            e.push("engine.parallelism requires RBLN-CR13 with modelImpl vllm".into());
        }
    } else if spec.disaggregation.is_none() {
        let p = par.unwrap_or(Parallelism {
            tensor: 1,
            pipeline: 1,
            data: 1,
        });
        if p.tensor == 0 || p.pipeline == 0 || p.data == 0 {
            e.push("engine.parallelism values must be >= 1".into());
        } else {
            if p.tensor * p.pipeline * p.data != devices {
                e.push(format!(
                    "tensor x pipeline x data ({}) must equal npu.devicesPerReplica ({devices})",
                    p.tensor * p.pipeline * p.data
                ));
            }
            if p.pipeline > 1 && p.data > 1 {
                e.push("pipeline > 1 and data > 1 cannot be combined".into());
            }
            if p.pipeline > 1 && eng.max_num_seqs.is_none_or(|n| n < p.pipeline) {
                e.push(format!("engine.maxNumSeqs must be >= pipeline ({})", p.pipeline));
            }
        }
    }

    // ---- 블록 크기 ----
    let naive_default = pooling || spec.task == TaskKind::AudioTranscription;
    let block = eng.block_size.or(naive_default.then_some(eng.max_model_len));
    match eng.block_size {
        None if !naive_default => e.push("engine.blockSize is required for this task".into()),
        Some(b) => {
            if !b.is_power_of_two() {
                e.push(format!("engine.blockSize ({b}) must be a power of two"));
            }
            let range = if product.is_atom() {
                1024..=32768
            } else if imp == ModelImpl::Vllm {
                512..=16384
            } else {
                1024..=16384
            };
            if !range.contains(&b) {
                e.push(format!(
                    "engine.blockSize ({b}) is out of range {}..={} for {} ({})",
                    range.start(),
                    range.end(),
                    product.as_str(),
                    imp.as_str()
                ));
            }
            if b > eng.max_model_len {
                e.push(format!("engine.blockSize ({b}) must not exceed maxModelLen"));
            } else if imp == ModelImpl::Transformers && b < eng.max_model_len && !eng.max_model_len.is_multiple_of(b) {
                e.push(format!(
                    "engine.maxModelLen must be a multiple of blockSize ({b}) for Flash Attention"
                ));
            }
        }
        None => {}
    }

    // ---- KV 캐시 ----
    let kv = &eng.kv_cache;
    if let Some(g) = kv.gpu_memory_utilization
        && !(g > 0.0 && g <= 1.0)
    {
        e.push("kvCache.gpuMemoryUtilization must be in (0, 1]".into());
    }
    if !kv.prefix_caching && (kv.sub_block_size.is_some() || kv.prefix_match_unit.is_some()) {
        e.push("kvCache.prefixCaching must be true to set subBlockSize/prefixMatchUnit".into());
    }
    if kv.sub_block_size.is_some() && kv.prefix_match_unit.is_some() {
        e.push("kvCache.subBlockSize and prefixMatchUnit are mutually exclusive".into());
    }
    if kv.prefix_caching
        && let Some(sub) = kv.sub_block_size
    {
        if let Some(b) = block {
            let over = if imp == ModelImpl::Transformers {
                sub > b
            } else {
                sub >= b
            };
            if sub == 0 || over || !b.is_multiple_of(sub) {
                let rel = if imp == ModelImpl::Transformers {
                    "at most"
                } else {
                    "smaller than"
                };
                e.push(format!(
                    "kvCache.subBlockSize ({sub}) must be {rel} blockSize ({b}) and divide it"
                ));
            }
        }
        match (imp, eng.max_num_batched_tokens) {
            (ModelImpl::Vllm, Some(m)) if sub > m => {
                e.push(format!(
                    "kvCache.subBlockSize ({sub}) must be <= maxNumBatchedTokens ({m}) for vllm"
                ));
            }
            (ModelImpl::Transformers, None) => {
                e.push("engine.maxNumBatchedTokens is required for subBlockSize with transformers".into());
            }
            (ModelImpl::Transformers, Some(m)) if sub < m || m == 0 || !sub.is_multiple_of(m) => {
                e.push(format!(
                    "kvCache.subBlockSize ({sub}) must be a multiple of maxNumBatchedTokens ({m}) and >= it for transformers"
                ));
            }
            _ => {}
        }
    }
    if kv.prefix_caching
        && let (Some(u), Some(b)) = (kv.prefix_match_unit, block)
        && (u == 0 || (u < b && !b.is_multiple_of(u)))
    {
        e.push(format!("kvCache.prefixMatchUnit ({u}) must divide blockSize ({b})"));
    }
    let cr13_vllm = product == Product::Cr13 && imp == ModelImpl::Vllm;
    if kv.dtype == KvDtype::Fp8 && !(cr13_vllm && block.is_some_and(|b| b < eng.max_model_len)) {
        e.push("kvCache.dtype fp8 requires RBLN-CR13 + modelImpl vllm + blockSize < maxModelLen".into());
    }
    if let Some(off) = &kv.offload
        && off.tier != OffloadTier::None
    {
        if !cr13_vllm {
            e.push("kvCache.offload requires RBLN-CR13 + modelImpl vllm (lmcache-rbln)".into());
        }
        match off.tier {
            OffloadTier::Cpu => match (off.cpu_max_gb, spec.resources.memory_gb) {
                (Some(c), Some(m)) if c > 0 && m > c => {}
                (Some(c), _) if c > 0 => e.push(format!(
                    "resources.memoryGb must be set and exceed offload.cpuMaxGb ({c}) for the cpu tier"
                )),
                _ => e.push("offload.cpuMaxGb is required (> 0) for the cpu tier".into()),
            },
            OffloadTier::Rds => {
                if kv.gpu_memory_utilization.is_some_and(|g| g > 0.85) {
                    e.push("kvCache.gpuMemoryUtilization must be <= 0.85 for the rds tier".into());
                }
            }
            OffloadTier::None => {}
        }
    }

    validate_extra_args(
        "engine.extraArgs",
        &eng.extra_args,
        spec.disaggregation.is_some(),
        &mut e,
    );

    if let Some(d) = &spec.disaggregation {
        validate_disaggregation(spec, d, &mut e);
    }

    if e.is_empty() { Ok(()) } else { Err(e) }
}

/// 전용 필드가 이미 관리하여 `extraArgs`로 중복·덮어쓰기할 수 없는 플래그.
const MANAGED_ENGINE_FLAGS: &[&str] = &[
    "--model",
    "--served-model-name",
    "--revision",
    "--model-impl",
    "--host",
    "--port",
    "--max-model-len",
    "--block-size",
    "--max-num-batched-tokens",
    "--max-num-seqs",
    "--rbln-num-devices-per-local-rank",
    "--tensor-parallel-size",
    "-tp",
    "--pipeline-parallel-size",
    "-pp",
    "--data-parallel-size",
    "-dp",
    "--runner",
    "--enable-prefix-caching",
    "--no-enable-prefix-caching",
    "--rbln-sub-block-size",
    "--prefix-match-unit",
    "--kv-cache-dtype",
    "--gpu-memory-utilization",
    "--kv-transfer-config",
    "--kv-events-config",
];

fn validate_extra_args(where_: &str, args: &[String], disagg: bool, e: &mut Vec<String>) {
    for a in args {
        let trimmed = a.trim();
        if trimmed.is_empty() {
            e.push(format!("{where_} must not contain empty strings"));
            continue;
        }
        let flag = trimmed.split('=').next().unwrap_or(trimmed);
        if MANAGED_ENGINE_FLAGS.contains(&flag)
            || (disagg && matches!(flag, "--speculative-config" | "--enable-expert-parallel"))
        {
            e.push(format!(
                "{where_} must not set {flag} (use the dedicated spec field instead)"
            ));
        }
    }
}

/// 두 역할이 반드시 같아야 하는 값이라 역할별 `extraArgs`로 바꿀 수 없는 플래그.
const SHARED_FLAGS: &[&str] = &[
    "--model",
    "--served-model-name",
    "--revision",
    "--model-impl",
    "--dtype",
    "--kv-cache-dtype",
    "--block-size",
    "--speculative-config",
    "--kv-transfer-config",
    "--kv-events-config",
];

fn validate_disaggregation(spec: &NopsyModelSpec, d: &Disaggregation, e: &mut Vec<String>) {
    let eng = &spec.engine;
    if !(spec.npu.product == Product::Cr13 && effective_impl(spec) == ModelImpl::Vllm) {
        e.push("disaggregation requires RBLN-CR13 + modelImpl vllm (ATOM and transformers cannot do P/D)".into());
    }
    if spec.task != TaskKind::Chat {
        e.push("disaggregation supports only task chat".into());
    }
    if eng.parallelism.is_some() || eng.max_num_seqs.is_some() {
        e.push("engine.parallelism/maxNumSeqs must be unset with disaggregation (set them per role)".into());
    }
    if spec.replicas != 1 {
        e.push("replicas must be left at 1 with disaggregation (use prefill/decode.replicas)".into());
    }
    if eng.block_size.is_none() {
        e.push("engine.blockSize is required with disaggregation (both roles must share it)".into());
    }
    for (name, r) in [("prefill", &d.prefill), ("decode", &d.decode)] {
        validate_role(spec, name, r, e);
    }
    if d.prefill.expert_parallel {
        e.push("disaggregation.prefill.expertParallel is not supported (decode only)".into());
    }
    if d.rdma.nics_per_pod == 0 {
        e.push("disaggregation.rdma.nicsPerPod must be >= 1".into());
    }
    if let Some(c) = &d.speculative_config
        && !serde_json::from_str::<serde_json::Value>(c).is_ok_and(|v| v.is_object())
    {
        e.push("disaggregation.speculativeConfig must be a JSON object".into());
    }
    let r = &d.router;
    if r.epp_image.is_empty() || r.routing_sidecar_image.is_empty() {
        e.push("disaggregation.router.eppImage and routingSidecarImage are required".into());
    }
    if r.gateway_class_name.is_empty() {
        e.push("disaggregation.router.gatewayClassName must not be empty".into());
    } else if r.gateway_class_name != "istio" && r.endpoint_url.is_none() {
        e.push("disaggregation.router.endpointUrl is required unless gatewayClassName is istio".into());
    }
}

fn validate_role(spec: &NopsyModelSpec, name: &str, r: &RoleSpec, e: &mut Vec<String>) {
    let p = r.parallelism;
    let at = |m: &str| format!("disaggregation.{name}: {m}");
    if r.replicas < 0 {
        e.push(at("replicas must be >= 0"));
    }
    if p.tensor == 0 || p.pipeline == 0 || p.data == 0 {
        e.push(at("parallelism values must be >= 1"));
        return;
    }
    let devices = spec.npu.devices_per_replica;
    if p.tensor * p.pipeline * p.data != devices {
        e.push(at(&format!(
            "tensor x pipeline x data ({}) must equal npu.devicesPerReplica ({devices}) — both roles share one claim size",
            p.tensor * p.pipeline * p.data
        )));
    }
    if p.pipeline > 1 && p.data > 1 {
        e.push(at("pipeline > 1 and data > 1 cannot be combined"));
    }
    if r.max_num_seqs == 0 {
        e.push(at("maxNumSeqs must be >= 1"));
    } else if r.max_num_seqs < p.pipeline {
        e.push(at(&format!(
            "maxNumSeqs ({}) must be >= pipeline ({})",
            r.max_num_seqs, p.pipeline
        )));
    }
    if p.data > 1
        && r.max_num_seqs > 0
        && spec
            .engine
            .max_num_batched_tokens
            .is_none_or(|m| !m.is_multiple_of(r.max_num_seqs))
    {
        e.push(at(
            "maxNumBatchedTokens must be set and divisible by maxNumSeqs when data > 1",
        ));
    }
    if r.expert_parallel && p.data <= 1 {
        e.push(at("expertParallel requires parallelism.data > 1"));
    }
    if let Some(g) = r.gpu_memory_utilization {
        if !(g > 0.0 && g <= 1.0) {
            e.push(at("gpuMemoryUtilization must be in (0, 1]"));
        } else if name == "prefill"
            && g > 0.85
            && spec
                .engine
                .kv_cache
                .offload
                .as_ref()
                .is_some_and(|o| o.tier == OffloadTier::Rds)
        {
            e.push(at("gpuMemoryUtilization must be <= 0.85 for the rds tier"));
        }
    }
    for a in &r.extra_args {
        let trimmed = a.trim();
        if trimmed.is_empty() {
            e.push(at("extraArgs must not contain empty strings"));
            continue;
        }
        let flag = trimmed.split('=').next().unwrap_or(trimmed);
        if SHARED_FLAGS.contains(&flag) {
            e.push(at(&format!(
                "extraArgs must not set {flag} (it must be identical on both roles; set it on engine/disaggregation)"
            )));
        } else if MANAGED_ENGINE_FLAGS.contains(&flag) || flag == "--enable-expert-parallel" {
            e.push(at(&format!(
                "extraArgs must not set {flag} (use the dedicated role/engine field instead)"
            )));
        }
    }
}

/// 검증을 통과한 spec의 유효 `modelImpl`(ATOM은 생략 시 `transformers`, 풀링 태스크는 `transformers` 강제).
pub fn effective_impl(spec: &NopsyModelSpec) -> ModelImpl {
    if matches!(spec.task, TaskKind::Embedding | TaskKind::Rerank) {
        return ModelImpl::Transformers;
    }
    spec.engine.model_impl.unwrap_or(ModelImpl::Transformers)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::crd::{ModelImpl, NopsyModelSpec};

    pub fn spec(yaml: &str) -> NopsyModelSpec {
        serde_yaml::from_str(yaml).unwrap()
    }

    /// ATOM(CA25) `transformers` chat 기본 CR.
    pub const ATOM_CHAT: &str = r#"
servedModelName: exaone-3.5-32b
source: { hfId: LGAI-EXAONE/EXAONE-3.5-32B-Instruct, revision: abc123 }
task: chat
image: repo.rebellions.ai/rebellions/rbln-serve:0.12.1
npu: { product: RBLN-CA25, devicesPerReplica: 8, samePcieRoot: true }
replicas: 2
engine:
  modelImpl: transformers
  maxModelLen: 32768
  blockSize: 16384
  maxNumBatchedTokens: 512
  maxNumSeqs: 4
  kvCache: { prefixCaching: true, subBlockSize: 512 }
compileCache: { storageClassName: rwx, size: 200Gi }
"#;

    /// 지정한 `jq` 스타일 경로 대신 단순 YAML 치환으로 변형한다.
    fn with(base: &str, from: &str, to: &str) -> NopsyModelSpec {
        assert!(base.contains(from), "base에 `{from}` 없음");
        spec(&base.replace(from, to))
    }

    fn errs(s: &NopsyModelSpec) -> String {
        validate(s).expect_err("검증 실패 기대").join(" | ")
    }

    const CR13_VLLM: &str = r#"
servedModelName: minimax-m2.7
source: { hfId: MiniMaxAI/MiniMax-M2.7 }
task: chat
image: img:0.12.1
npu: { product: RBLN-CR13, devicesPerReplica: 4, samePcieRoot: true }
engine:
  modelImpl: vllm
  maxModelLen: 8192
  blockSize: 1024
  maxNumBatchedTokens: 512
  maxNumSeqs: 8
  parallelism: { tensor: 2, pipeline: 2 }
  kvCache: { prefixCaching: true, subBlockSize: 256 }
compileCache: { size: 100Gi }
"#;

    #[test]
    fn valid_atom_and_cr13_specs_pass() {
        validate(&spec(ATOM_CHAT)).unwrap();
        validate(&spec(CR13_VLLM)).unwrap();
        assert_eq!(effective_impl(&spec(ATOM_CHAT)), ModelImpl::Transformers);
    }

    #[test]
    fn atom_defaults_to_transformers_and_rejects_vllm_or_parallelism() {
        let s = with(ATOM_CHAT, "  modelImpl: transformers\n", "");
        validate(&s).unwrap();
        assert_eq!(effective_impl(&s), ModelImpl::Transformers);
        assert!(errs(&with(ATOM_CHAT, "modelImpl: transformers", "modelImpl: vllm")).contains("RBLN-CA25"));
        assert!(
            errs(&with(
                ATOM_CHAT,
                "  maxNumSeqs: 4\n",
                "  maxNumSeqs: 4\n  parallelism: { tensor: 2 }\n"
            ))
            .contains("parallelism")
        );
    }

    #[test]
    fn cr13_requires_explicit_impl_and_device_rules() {
        assert!(errs(&with(CR13_VLLM, "  modelImpl: vllm\n", "")).contains("modelImpl"));
        // vllm: tensor × pipeline × data == devicesPerReplica
        assert!(errs(&with(CR13_VLLM, "devicesPerReplica: 4", "devicesPerReplica: 8")).contains("devicesPerReplica"));
        // pipeline > 1 과 data > 1 동시 금지
        assert!(
            errs(&with(
                CR13_VLLM,
                "{ tensor: 2, pipeline: 2 }",
                "{ tensor: 1, pipeline: 2, data: 2 }"
            ))
            .contains("pipeline")
        );
        // pipeline > 1 이면 maxNumSeqs >= pipeline
        assert!(errs(&with(CR13_VLLM, "maxNumSeqs: 8", "maxNumSeqs: 1")).contains("maxNumSeqs"));
        // transformers on CR13: devicesPerReplica == 1, parallelism 불가
        let t = CR13_VLLM
            .replace("modelImpl: vllm", "modelImpl: transformers")
            .replace("  parallelism: { tensor: 2, pipeline: 2 }\n", "")
            .replace("blockSize: 1024", "blockSize: 2048");
        assert!(errs(&spec(&t)).contains("devicesPerReplica"));
        validate(&spec(
            &t.replace("devicesPerReplica: 4", "devicesPerReplica: 1")
                .replace("subBlockSize: 256", "subBlockSize: 512"),
        ))
        .unwrap();
    }

    #[test]
    fn pooling_and_audio_tasks() {
        let embed = ATOM_CHAT
            .replace("task: chat", "task: embedding")
            .replace("blockSize: 16384", "blockSize: 8192")
            .replace("maxModelLen: 32768", "maxModelLen: 8192")
            .replace("  kvCache: { prefixCaching: true, subBlockSize: 512 }\n", "");
        validate(&spec(&embed)).unwrap();
        // CR13에서 pooling은 vllm 금지(transformers 강제).
        let cr13_embed = CR13_VLLM
            .replace("task: chat", "task: embedding")
            .replace("  parallelism: { tensor: 2, pipeline: 2 }\n", "")
            .replace("devicesPerReplica: 4", "devicesPerReplica: 1")
            .replace("  kvCache: { prefixCaching: true, subBlockSize: 256 }\n", "");
        assert!(errs(&spec(&cr13_embed)).contains("transformers"));
        // 모달리티: audio_transcription은 audio, 그 외는 text 포함.
        let stt = ATOM_CHAT
            .replace("task: chat", "task: audio_transcription\nmodalities: [audio]")
            .replace("maxModelLen: 32768", "maxModelLen: 448")
            .replace("  blockSize: 16384\n", "")
            .replace("  kvCache: { prefixCaching: true, subBlockSize: 512 }\n", "");
        validate(&spec(&stt)).unwrap();
        assert!(errs(&spec(&stt.replace("modalities: [audio]", "modalities: [text]"))).contains("audio"));
        let cr13_stt = CR13_VLLM
            .replace("task: chat", "task: audio_transcription\nmodalities: [audio]")
            .replace("  parallelism: { tensor: 2, pipeline: 2 }\n", "")
            .replace("devicesPerReplica: 4", "devicesPerReplica: 1")
            .replace("maxModelLen: 8192", "maxModelLen: 448")
            .replace("  blockSize: 1024\n", "")
            .replace("  kvCache: { prefixCaching: true, subBlockSize: 256 }\n", "");
        assert!(errs(&spec(&cr13_stt)).contains("transformers"));
        validate(&spec(&cr13_stt.replace("modelImpl: vllm", "modelImpl: transformers"))).unwrap();
        assert!(errs(&with(ATOM_CHAT, "task: chat", "task: chat\nmodalities: [image]")).contains("text"));
        // mmLimits는 image 모달리티 모델만.
        let mm = "  mmLimits: { maxImages: 4, maxImageBytes: 10485760, maxPixels: 4194304 }\n";
        assert!(errs(&with(ATOM_CHAT, "  maxNumSeqs: 4\n", &format!("  maxNumSeqs: 4\n{mm}"))).contains("mmLimits"));
        validate(&spec(
            &ATOM_CHAT
                .replace("task: chat", "task: chat\nmodalities: [text, image]")
                .replace("  maxNumSeqs: 4\n", &format!("  maxNumSeqs: 4\n{mm}")),
        ))
        .unwrap();
    }

    #[test]
    fn block_size_rules() {
        // 2의 거듭제곱 아님
        assert!(errs(&with(ATOM_CHAT, "blockSize: 16384", "blockSize: 12288")).contains("power of two"));
        // ATOM 범위 1024..=32768
        assert!(errs(&with(ATOM_CHAT, "blockSize: 16384", "blockSize: 512")).contains("range"));
        // CR13 vllm 은 512 허용 / transformers 는 1024 미만 거절
        validate(&spec(
            &CR13_VLLM
                .replace("blockSize: 1024", "blockSize: 512")
                .replace("subBlockSize: 256", "subBlockSize: 128"),
        ))
        .unwrap();
        // transformers Flash Attention: maxModelLen % blockSize == 0
        assert!(errs(&with(ATOM_CHAT, "maxModelLen: 32768", "maxModelLen: 30000")).contains("maxModelLen"));
        // blockSize > maxModelLen
        assert!(errs(&with(ATOM_CHAT, "maxModelLen: 32768", "maxModelLen: 8192")).contains("blockSize"));
    }

    #[test]
    fn sub_block_rules() {
        // transformers: subBlockSize <= blockSize 이고 약수. vllm: subBlockSize < blockSize.
        validate(&with(ATOM_CHAT, "subBlockSize: 512", "subBlockSize: 16384")).unwrap();
        assert!(errs(&with(ATOM_CHAT, "subBlockSize: 512", "subBlockSize: 32768")).contains("subBlockSize"));
        assert!(errs(&with(ATOM_CHAT, "subBlockSize: 512", "subBlockSize: 1000")).contains("subBlockSize"));
        // transformers: sub >= maxNumBatchedTokens && sub % mnbt == 0
        assert!(errs(&with(ATOM_CHAT, "subBlockSize: 512", "subBlockSize: 256")).contains("maxNumBatchedTokens"));
        assert!(errs(&with(ATOM_CHAT, "subBlockSize: 512", "subBlockSize: 768")).contains("subBlockSize"));
        // vllm: sub <= maxNumBatchedTokens
        assert!(errs(&with(CR13_VLLM, "subBlockSize: 256", "subBlockSize: 1024")).contains("subBlockSize"));
        // prefixCaching 없이 subBlockSize 지정
        assert!(errs(&with(ATOM_CHAT, "prefixCaching: true", "prefixCaching: false")).contains("prefixCaching"));
        // subBlockSize 와 prefixMatchUnit 동시 지정 불가
        assert!(
            errs(&with(
                ATOM_CHAT,
                "subBlockSize: 512",
                "subBlockSize: 512, prefixMatchUnit: 512"
            ))
            .contains("prefixMatchUnit")
        );
    }

    #[test]
    fn fp8_kv_cache_rules() {
        let fp8 = |s: &str| s.replace("kvCache: {", "kvCache: { dtype: fp8,");
        validate(&spec(&fp8(CR13_VLLM))).unwrap();
        assert!(errs(&spec(&fp8(ATOM_CHAT))).contains("fp8"));
        assert!(
            errs(&spec(&fp8(&CR13_VLLM
                .replace("modelImpl: vllm", "modelImpl: transformers")
                .replace("  parallelism: { tensor: 2, pipeline: 2 }\n", "")
                .replace("devicesPerReplica: 4", "devicesPerReplica: 1")
                .replace("blockSize: 1024", "blockSize: 2048")
                .replace("subBlockSize: 256", "subBlockSize: 512"))))
            .contains("fp8")
        );
        // Naive Attention(blockSize == maxModelLen) 에서는 fp8 불가.
        assert!(
            errs(&spec(&fp8(&CR13_VLLM
                .replace("blockSize: 1024", "blockSize: 8192")
                .replace("subBlockSize: 256", "subBlockSize: 512"))))
            .contains("fp8")
        );
    }

    #[test]
    fn lmcache_offload_rules() {
        let off = |tier: &str, extra: &str| {
            CR13_VLLM.replace(
                "kvCache: {",
                &format!("kvCache: {{ offload: {{ tier: {tier}, cpuMaxGb: 10{extra} }},"),
            )
        };
        // cpu: 메모리 limits 필요(cpuMaxGb 보다 커야 함)
        let cpu = off("cpu", "");
        assert!(errs(&spec(&cpu)).contains("memoryGb"));
        validate(&spec(&format!("{cpu}resources: {{ memoryGb: 64 }}\n"))).unwrap();
        assert!(errs(&spec(&format!("{cpu}resources: {{ memoryGb: 10 }}\n"))).contains("memoryGb"));
        // rds: gpuMemoryUtilization <= 0.85
        let rds = off("rds", "");
        validate(&spec(&rds)).unwrap();
        let hi = rds.replace("offload:", "gpuMemoryUtilization: 0.9, offload:");
        assert!(errs(&spec(&hi)).contains("0.85"));
        validate(&spec(&rds.replace("offload:", "gpuMemoryUtilization: 0.8, offload:"))).unwrap();
        // ATOM·transformers 에서는 오프로딩 불가
        assert!(
            errs(&spec(&ATOM_CHAT.replace(
                "kvCache: {",
                "kvCache: { offload: { tier: cpu, cpuMaxGb: 1 },"
            )))
            .contains("offload")
        );
        // 이용률 범위
        assert!(
            errs(&with(ATOM_CHAT, "kvCache: {", "kvCache: { gpuMemoryUtilization: 1.5,"))
                .contains("gpuMemoryUtilization")
        );
    }

    #[test]
    fn misc_rules_and_all_errors_are_reported_together() {
        assert!(errs(&with(ATOM_CHAT, "exaone-3.5-32b", "bad/name")).contains("servedModelName"));
        assert!(errs(&with(ATOM_CHAT, "replicas: 2", "replicas: -1")).contains("replicas"));
        assert!(errs(&with(ATOM_CHAT, "devicesPerReplica: 8", "devicesPerReplica: 0")).contains("devicesPerReplica"));
        assert!(errs(&with(ATOM_CHAT, "size: 200Gi", "size: ''")).contains("compileCache"));
        let many = ATOM_CHAT
            .replace("blockSize: 16384", "blockSize: 12288")
            .replace("replicas: 2", "replicas: -1");
        let e = validate(&spec(&many)).unwrap_err();
        assert!(e.len() >= 2, "{e:?}");
    }

    /// Rebellions 코딩 어시스턴트 기준 설계(MiniMax-M2.7, 4P4D)에서 가져온 P/D CR.
    pub const PD_MINIMAX: &str = r#"
servedModelName: minimax-m2.7
source: { hfId: MiniMaxAI/MiniMax-M2.7, revision: abc123 }
task: chat
image: repo.rebellions.ai/rebellions/rbln-serve:0.12.1
npu: { product: RBLN-CR13, devicesPerReplica: 4 }
engine:
  modelImpl: vllm
  maxModelLen: 204800
  blockSize: 4096
  maxNumBatchedTokens: 512
  kvCache: { dtype: fp8, prefixCaching: true, subBlockSize: 512 }
compileCache: { storageClassName: rwx, size: 500Gi }
disaggregation:
  prefill: { replicas: 4, parallelism: { pipeline: 4 }, maxNumSeqs: 4 }
  decode: { replicas: 4, parallelism: { data: 4 }, maxNumSeqs: 1, expertParallel: true }
  speculativeConfig: '{"method":"eagle3","model":"asherszhang/MiniMax-M2.7-EAGLE3-draft-vocab200k","num_speculative_tokens":3}'
  rdma: { nicsPerPod: 2 }
  router:
    eppImage: ghcr.io/llm-d/llm-d-inference-scheduler:v1.0.0
    routingSidecarImage: ghcr.io/llm-d/llm-d-routing-sidecar:v1.0.0
"#;

    #[test]
    fn pd_reference_design_is_valid() {
        validate(&spec(PD_MINIMAX)).unwrap();
    }

    #[test]
    fn pd_rejections() {
        let cases: &[(&str, &str, &str)] = &[
            ("RBLN-CR13", "RBLN-CA25", "RBLN-CR13 + modelImpl vllm"),
            (
                "modelImpl: vllm",
                "modelImpl: transformers",
                "RBLN-CR13 + modelImpl vllm",
            ),
            ("task: chat", "task: embedding", "only task chat"),
            (
                "parallelism: { pipeline: 4 }, maxNumSeqs: 4",
                "parallelism: { pipeline: 4 }, maxNumSeqs: 2",
                "maxNumSeqs (2) must be >= pipeline (4)",
            ),
            (
                "parallelism: { data: 4 }, maxNumSeqs: 1",
                "parallelism: { data: 2 }, maxNumSeqs: 1",
                "must equal npu.devicesPerReplica (4)",
            ),
            (
                "parallelism: { pipeline: 4 }",
                "parallelism: { pipeline: 2, data: 2 }",
                "cannot be combined",
            ),
            (
                "decode: { replicas: 4, parallelism: { data: 4 }, maxNumSeqs: 1, expertParallel: true }",
                "decode: { replicas: 4, parallelism: { data: 4 }, maxNumSeqs: 3 }",
                "divisible by maxNumSeqs",
            ),
            (
                "parallelism: { pipeline: 4 }, maxNumSeqs: 4 }",
                "parallelism: { pipeline: 4 }, maxNumSeqs: 4, expertParallel: true }",
                "prefill.expertParallel",
            ),
            ("blockSize: 4096\n", "\n", "blockSize is required"),
            (
                "speculativeConfig: '{",
                "speculativeConfig: 'not-json{",
                "speculativeConfig must be a JSON object",
            ),
            ("nicsPerPod: 2", "nicsPerPod: 0", "nicsPerPod must be >= 1"),
            (
                "eppImage: ghcr.io/llm-d/llm-d-inference-scheduler:v1.0.0",
                "eppImage: ''",
                "eppImage and routingSidecarImage are required",
            ),
            (
                "routingSidecarImage:",
                "gatewayClassName: agentgateway\n    routingSidecarImage:",
                "endpointUrl is required",
            ),
        ];
        for (from, to, want) in cases {
            let s = with(PD_MINIMAX, from, to);
            let m = errs(&s);
            assert!(m.contains(want), "`{from}` → `{to}`: wanted `{want}` in {m}");
        }
    }

    #[test]
    fn pd_decode_expert_parallel_needs_data_parallel_and_shared_flags_are_locked() {
        let m = errs(&with(
            PD_MINIMAX,
            "parallelism: { data: 4 }, maxNumSeqs: 1, expertParallel: true",
            "parallelism: { tensor: 4 }, maxNumSeqs: 1, expertParallel: true",
        ));
        assert!(m.contains("expertParallel requires parallelism.data > 1"), "{m}");
        for flag in [
            "--kv-cache-dtype=fp8",
            "--speculative-config",
            "--served-model-name",
            "--block-size",
        ] {
            let s = with(
                PD_MINIMAX,
                "maxNumSeqs: 1, expertParallel: true }",
                &format!("maxNumSeqs: 1, expertParallel: true, extraArgs: ['{flag}', x] }}"),
            );
            assert!(errs(&s).contains("must not set"), "{flag}");
        }
    }

    #[test]
    fn pd_top_level_overrides_and_rds_prefill_utilization() {
        let m = errs(&with(
            PD_MINIMAX,
            "maxModelLen: 204800",
            "maxModelLen: 204800\n  maxNumSeqs: 4",
        ));
        assert!(m.contains("must be unset with disaggregation"), "{m}");
        let m = errs(&with(PD_MINIMAX, "compileCache:", "replicas: 3\ncompileCache:"));
        assert!(m.contains("replicas must be left at 1"), "{m}");
        let rds = PD_MINIMAX.replace(
            "kvCache: { dtype: fp8, prefixCaching: true, subBlockSize: 512 }",
            "kvCache: { dtype: fp8, prefixCaching: true, subBlockSize: 512, offload: { tier: rds } }",
        );
        validate(&spec(&rds)).unwrap();
        let m = errs(&with(
            &rds,
            "maxNumSeqs: 4 }",
            "maxNumSeqs: 4, gpuMemoryUtilization: 0.9 }",
        ));
        assert!(m.contains("<= 0.85 for the rds tier"), "{m}");
    }

    #[test]
    fn engine_and_role_extra_args_reject_managed_flags_and_empty_tokens() {
        validate(&with(
            ATOM_CHAT,
            "maxNumSeqs: 4",
            "maxNumSeqs: 4\n  extraArgs: ['--trust-remote-code', '--enable-chunked-prefill']",
        ))
        .unwrap();

        for bad in [
            "--tensor-parallel-size=2",
            "-tp",
            "--max-model-len",
            "--block-size=2048",
            "--max-num-seqs",
            "--kv-cache-dtype=fp8",
            "--gpu-memory-utilization",
            "--enable-prefix-caching",
            "--rbln-sub-block-size=256",
        ] {
            let s = with(
                ATOM_CHAT,
                "maxNumSeqs: 4",
                &format!("maxNumSeqs: 4\n  extraArgs: ['{bad}']"),
            );
            assert!(errs(&s).contains("must not set"), "{bad}");
        }

        let empty = with(ATOM_CHAT, "maxNumSeqs: 4", "maxNumSeqs: 4\n  extraArgs: ['  ']");
        assert!(errs(&empty).contains("empty"));

        // P/D 모드에서는 engine.extraArgs에서도 --speculative-config와 --enable-expert-parallel 금지,
        // 역할 extraArgs에서도 --tensor-parallel-size 등 역할 전용 플래그 금지.
        let pd_eng = with(
            PD_MINIMAX,
            "maxModelLen: 204800",
            "maxModelLen: 204800\n  extraArgs: ['--speculative-config={\"method\":\"eagle3\"}']",
        );
        assert!(errs(&pd_eng).contains("must not set"));

        let pd_role = with(
            PD_MINIMAX,
            "maxNumSeqs: 1, expertParallel: true }",
            "maxNumSeqs: 1, expertParallel: true, extraArgs: ['--tensor-parallel-size=2'] }",
        );
        assert!(errs(&pd_role).contains("must not set"));
    }
}
