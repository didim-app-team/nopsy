//! 검증된 spec → `vllm serve` 인자·환경변수(DESIGN.md 매핑 표).

use crate::crd::{KvDtype, NopsyModelSpec, OffloadTier, TaskKind};
use crate::validate::effective_impl;

pub const PORT: u16 = 8000;
pub const CACHE_ROOT: &str = "/cache";
/// `rds` 티어의 기본 GPU(NPU) 메모리 이용률(Chiplet 0 여유 확보, 상한 0.85).
pub const RDS_DEFAULT_UTILIZATION: f32 = 0.85;
const RDS_DEFAULT_MAX_CHUNKS: u32 = 1000;
const RDS_DEFAULT_BUFFER_MB: u32 = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Serve {
    /// `vllm` 뒤에 오는 인자(`serve <model> ...`). Warm-up `Job`과 `Deployment`가 동일하게 쓴다.
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

pub fn serve(spec: &NopsyModelSpec) -> Serve {
    let eng = &spec.engine;
    let imp = effective_impl(spec);
    let mut a: Vec<String> = vec!["serve".into(), spec.source.hf_id.clone()];
    let mut flag = |k: &str, v: String| {
        a.push(k.into());
        a.push(v);
    };
    flag("--served-model-name", spec.served_model_name.clone());
    if let Some(r) = &spec.source.revision {
        flag("--revision", r.clone());
    }
    flag("--model-impl", imp.as_str().into());
    flag("--host", "0.0.0.0".into());
    flag("--port", PORT.to_string());
    flag("--max-model-len", eng.max_model_len.to_string());
    if let Some(b) = eng.block_size {
        flag("--block-size", b.to_string());
    }
    if let Some(n) = eng.max_num_batched_tokens {
        flag("--max-num-batched-tokens", n.to_string());
    }
    if let Some(n) = eng.max_num_seqs {
        flag("--max-num-seqs", n.to_string());
    }
    // ATOM(transformers)은 칩 수, Rebel100은 카드 내부 분할(Internal RSD)이라 항상 1.
    let devices = if spec.npu.product.is_atom() {
        spec.npu.devices_per_replica
    } else {
        1
    };
    flag("--rbln-num-devices-per-local-rank", devices.to_string());
    if let Some(p) = eng.parallelism {
        if p.tensor > 1 {
            flag("--tensor-parallel-size", p.tensor.to_string());
        }
        if p.pipeline > 1 {
            flag("--pipeline-parallel-size", p.pipeline.to_string());
        }
        if p.data > 1 {
            flag("--data-parallel-size", p.data.to_string());
        }
    }
    if matches!(spec.task, TaskKind::Embedding | TaskKind::Rerank) {
        flag("--runner", "pooling".into());
    }
    let kv = &eng.kv_cache;
    let mut flags_after: Vec<String> = Vec::new();
    if kv.prefix_caching {
        flags_after.push("--enable-prefix-caching".into());
        if let Some(s) = kv.sub_block_size {
            flags_after.extend(["--rbln-sub-block-size".into(), s.to_string()]);
        }
        if let Some(u) = kv.prefix_match_unit {
            flags_after.extend(["--prefix-match-unit".into(), u.to_string()]);
        }
    }
    if kv.dtype == KvDtype::Fp8 {
        flags_after.extend(["--kv-cache-dtype".into(), "fp8".into()]);
    }
    let tier = kv.offload.as_ref().map(|o| o.tier).unwrap_or_default();
    let util = kv
        .gpu_memory_utilization
        .or((tier == OffloadTier::Rds).then_some(RDS_DEFAULT_UTILIZATION));
    if let Some(g) = util {
        flags_after.extend(["--gpu-memory-utilization".into(), g.to_string()]);
    }
    if tier != OffloadTier::None {
        flags_after.extend([
            "--kv-transfer-config".into(),
            r#"{"kv_connector":"RBLNLMCacheConnectorV1","kv_role":"kv_both"}"#.into(),
        ]);
    }
    a.extend(flags_after);
    a.extend(eng.extra_args.iter().cloned());

    let mut env = vec![
        ("VLLM_CACHE_ROOT".to_string(), format!("{CACHE_ROOT}/vllm")),
        ("HF_HOME".to_string(), format!("{CACHE_ROOT}/hf")),
    ];
    if let Some(o) = &kv.offload {
        match o.tier {
            OffloadTier::Cpu => {
                env.push(("LMCACHE_LOCAL_CPU".into(), "true".into()));
                env.push((
                    "LMCACHE_MAX_LOCAL_CPU_SIZE".into(),
                    o.cpu_max_gb.unwrap_or_default().to_string(),
                ));
            }
            OffloadTier::Rds => {
                env.push(("LMCACHE_LOCAL_CPU".into(), "false".into()));
                env.push(("LMCACHE_STORAGE_PLUGINS".into(), "RDSBackend".into()));
                env.push((
                    "LMCACHE_EXTRA_CONFIG".into(),
                    format!(
                        r#"{{"rds_max_chunks":{},"rds_buffer_size":{}}}"#,
                        o.rds_max_chunks.unwrap_or(RDS_DEFAULT_MAX_CHUNKS),
                        o.rds_buffer_size_mb.unwrap_or(RDS_DEFAULT_BUFFER_MB)
                    ),
                ));
            }
            OffloadTier::None => {}
        }
    }
    Serve { args: a, env }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::tests::{ATOM_CHAT, spec};

    fn joined(s: &str) -> String {
        serve(&spec(s)).args.join(" ")
    }

    #[test]
    fn atom_chat_args() {
        assert_eq!(
            joined(ATOM_CHAT),
            "serve LGAI-EXAONE/EXAONE-3.5-32B-Instruct --served-model-name exaone-3.5-32b --revision abc123 \
             --model-impl transformers --host 0.0.0.0 --port 8000 --max-model-len 32768 --block-size 16384 \
             --max-num-batched-tokens 512 --max-num-seqs 4 --rbln-num-devices-per-local-rank 8 \
             --enable-prefix-caching --rbln-sub-block-size 512"
        );
        assert!(
            serve(&spec(ATOM_CHAT))
                .env
                .contains(&("VLLM_CACHE_ROOT".into(), "/cache/vllm".into()))
        );
    }

    #[test]
    fn cr13_vllm_parallelism_and_device_rank() {
        let y = ATOM_CHAT
            .replace("RBLN-CA25, devicesPerReplica: 8", "RBLN-CR13, devicesPerReplica: 4")
            .replace(
                "modelImpl: transformers",
                "modelImpl: vllm\n  parallelism: { tensor: 2, pipeline: 2 }",
            )
            .replace("blockSize: 16384", "blockSize: 1024")
            .replace("subBlockSize: 512", "subBlockSize: 256");
        let j = joined(&y);
        assert!(j.contains("--rbln-num-devices-per-local-rank 1"), "{j}");
        assert!(j.contains("--tensor-parallel-size 2 --pipeline-parallel-size 2"), "{j}");
        assert!(!j.contains("--data-parallel-size"), "{j}");
    }

    #[test]
    fn pooling_fp8_and_offload() {
        let embed = ATOM_CHAT.replace("task: chat", "task: embedding");
        assert!(joined(&embed).contains("--runner pooling"));

        let cr13 = ATOM_CHAT
            .replace("RBLN-CA25, devicesPerReplica: 8", "RBLN-CR13, devicesPerReplica: 1")
            .replace("modelImpl: transformers", "modelImpl: vllm")
            .replace("blockSize: 16384", "blockSize: 1024")
            .replace("subBlockSize: 512", "subBlockSize: 256, dtype: fp8");
        assert!(joined(&cr13).contains("--kv-cache-dtype fp8"));

        let rds = cr13.replace("dtype: fp8", "offload: { tier: rds }");
        let s = serve(&spec(&rds));
        let j = s.args.join(" ");
        assert!(j.contains("--gpu-memory-utilization 0.85"), "{j}");
        assert!(j.contains("RBLNLMCacheConnectorV1"), "{j}");
        assert!(s.env.contains(&("LMCACHE_STORAGE_PLUGINS".into(), "RDSBackend".into())));
        assert!(s.env.contains(&("LMCACHE_LOCAL_CPU".into(), "false".into())));

        let cpu = cr13.replace("dtype: fp8", "offload: { tier: cpu, cpuMaxGb: 10 }");
        let s = serve(&spec(&cpu));
        assert!(s.env.contains(&("LMCACHE_MAX_LOCAL_CPU_SIZE".into(), "10".into())));
    }

    #[test]
    fn extra_args_are_appended_last() {
        let y = ATOM_CHAT.replace("maxNumSeqs: 4", "maxNumSeqs: 4\n  extraArgs: [--trust-remote-code]");
        assert!(joined(&y).ends_with("--rbln-sub-block-size 512 --trust-remote-code"));
    }
}
