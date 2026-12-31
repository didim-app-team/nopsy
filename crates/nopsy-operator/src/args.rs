//! 검증된 spec → `vllm serve` 인자·환경변수(DESIGN.md 매핑 표).

use crate::crd::{KvDtype, ModelImpl, NopsyModelSpec, OffloadTier, TaskKind};
use crate::validate::effective_impl;

pub const PORT: u16 = 8000;
/// P/D decode Pod에서 vLLM이 듣는 포트(앞단 routing sidecar가 `PORT`를 차지한다).
pub const DECODE_VLLM_PORT: u16 = 8200;
/// NIXL 핸드셰이크 side channel(ZMQ/TCP) 포트. KV 본체는 RoCE로 이동한다.
/// 공식 기본값: prefill 5559, decode 5659. DP rank `+2` 오프셋은 엔진이 맡는다.
pub const NIXL_PREFILL_SIDE_CHANNEL_PORT: u16 = 5559;
pub const NIXL_DECODE_SIDE_CHANNEL_PORT: u16 = 5659;
/// KV 이벤트(ZMQ) 발행 포트(llm-d EPP 구독용).
pub const KV_EVENTS_PORT: u16 = 5556;
pub const CACHE_ROOT: &str = "/cache";
/// `rds` 티어의 기본 GPU(NPU) 메모리 이용률(Chiplet 0 여유 확보, 상한 0.85).
pub const RDS_DEFAULT_UTILIZATION: f32 = 0.85;
const RDS_DEFAULT_MAX_CHUNKS: u32 = 1000;
const RDS_DEFAULT_BUFFER_MB: u32 = 2048;

/// 서빙 Pod의 역할. `Agg`는 단일 Deployment, P/D는 `Prefill`·`Decode` 두 Deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Agg,
    Prefill,
    Decode,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Agg => "agg",
            Role::Prefill => "prefill",
            Role::Decode => "decode",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Serve {
    /// vLLM이 듣는 포트(`--port`).
    pub port: u16,
    /// `vllm` 뒤에 오는 인자(`serve <model> ...`). Warm-up `Job`과 `Deployment`가 동일하게 쓴다.
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

pub fn serve(spec: &NopsyModelSpec) -> Serve {
    serve_role(spec, Role::Agg)
}

/// NIXL(pull) KV 커넥터 설정. `chunk_mode`는 양 역할 동일해야 한다.
fn nixl_connector(chunk_mode: bool) -> serde_json::Value {
    let mut c = serde_json::json!({
        "kv_connector": "RblnNixlConnector",
        "kv_role": "kv_both",
        "kv_buffer_device": "rbln",
    });
    if chunk_mode {
        c["kv_connector_extra_config"] = serde_json::json!({"name": "nixl", "chunk_mode": true});
    }
    c
}

pub fn serve_role(spec: &NopsyModelSpec, role: Role) -> Serve {
    let disagg = spec.disaggregation.as_ref().filter(|_| role != Role::Agg);
    let role_spec = disagg.map(|d| if role == Role::Prefill { &d.prefill } else { &d.decode });
    // 역할별 값(병렬화·`maxNumSeqs`·이용률)을 반영한 유효 spec으로 공통 인자를 만든다.
    let mut eff = spec.clone();
    if let Some(r) = role_spec {
        eff.engine.parallelism = Some(r.parallelism);
        eff.engine.max_num_seqs = Some(r.max_num_seqs);
        if r.gpu_memory_utilization.is_some() {
            eff.engine.kv_cache.gpu_memory_utilization = r.gpu_memory_utilization;
        }
    }
    let spec = &eff;
    let port = if role == Role::Decode { DECODE_VLLM_PORT } else { PORT };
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
    flag("--port", port.to_string());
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
    // `--rbln-num-devices-per-local-rank`는 transformers 전용. vllm은 DRA/CDI가 준 장치를 엔진이 고른다.
    if imp == ModelImpl::Transformers {
        let devices = if spec.npu.product.is_atom() {
            spec.npu.devices_per_replica
        } else {
            1
        };
        flag("--rbln-num-devices-per-local-rank", devices.to_string());
    }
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
    if role_spec.is_some_and(|r| r.expert_parallel) {
        flags_after.push("--enable-expert-parallel".into());
    }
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
    let tier = if role == Role::Decode {
        OffloadTier::None
    } else {
        kv.offload.as_ref().map(|o| o.tier).unwrap_or_default()
    };
    let util = kv
        .gpu_memory_utilization
        .or((tier == OffloadTier::Rds).then_some(RDS_DEFAULT_UTILIZATION));
    if let Some(g) = util {
        flags_after.extend(["--gpu-memory-utilization".into(), g.to_string()]);
    }
    let lmcache = serde_json::json!({"kv_connector": "RBLNLMCacheConnectorV1", "kv_role": "kv_both"});
    let kv_transfer = match (role, disagg) {
        // LMCache는 prefill에만 결합한다(MultiConnector). decode는 NIXL 단독.
        (Role::Prefill, Some(d)) if tier != OffloadTier::None => Some(serde_json::json!({
            "kv_connector": "MultiConnector",
            "kv_role": "kv_both",
            "kv_connector_extra_config": {"connectors": [lmcache, nixl_connector(d.chunk_mode)]},
        })),
        (Role::Prefill | Role::Decode, Some(d)) => Some(nixl_connector(d.chunk_mode)),
        _ if tier != OffloadTier::None => Some(lmcache),
        _ => None,
    };
    if let Some(c) = kv_transfer {
        flags_after.extend(["--kv-transfer-config".into(), c.to_string()]);
    }
    if let Some(d) = disagg {
        if let Some(sc) = &d.speculative_config {
            flags_after.extend(["--speculative-config".into(), sc.clone()]);
        }
        if kv.prefix_caching {
            // llm-d EPP가 구독하는 KV 이벤트. `$(POD_IP)`는 컨테이너 env(downward API)로 치환된다.
            let ev = serde_json::json!({
                "enable_kv_cache_events": true,
                "publisher": "zmq",
                "endpoint": format!("tcp://*:{KV_EVENTS_PORT}"),
                "topic": format!("kv@$(POD_IP):{PORT}@{}", spec.served_model_name),
            });
            flags_after.extend(["--kv-events-config".into(), ev.to_string()]);
        }
    }
    a.extend(flags_after);
    a.extend(eng.extra_args.iter().cloned());
    if let Some(r) = role_spec {
        a.extend(r.extra_args.iter().cloned());
    }

    let mut env = vec![
        ("VLLM_CACHE_ROOT".to_string(), format!("{CACHE_ROOT}/vllm")),
        ("HF_HOME".to_string(), format!("{CACHE_ROOT}/hf")),
    ];
    // LMCache는 prefill(과 agg)에서만 쓴다. decode는 NIXL만 사용하므로 LMCache 환경을 주지 않는다.
    let lmcache = if role == Role::Decode {
        None
    } else {
        kv.offload.as_ref()
    };
    if let Some(o) = lmcache {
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
        if o.tier != OffloadTier::None {
            // 미설정 시 RBLNLMCacheConnectorV1이 RuntimeError로 기동을 거절한다.
            env.push(("PYTHONHASHSEED".into(), "0".into()));
            if let Some(b) = eng.block_size {
                env.push(("LMCACHE_CHUNK_SIZE".into(), b.to_string()));
            }
        }
    }
    if disagg.is_some() {
        env.push(("VLLM_NIXL_SIDE_CHANNEL_HOST".into(), "$(POD_IP)".into()));
        let nixl_port = if role == Role::Decode {
            NIXL_DECODE_SIDE_CHANNEL_PORT
        } else {
            NIXL_PREFILL_SIDE_CHANNEL_PORT
        };
        env.push(("VLLM_NIXL_SIDE_CHANNEL_PORT".into(), nixl_port.to_string()));
        if role == Role::Prefill && tier != OffloadTier::None {
            env.push(("LMCACHE_ENABLE_KV_EVENTS".into(), "true".into()));
            env.push(("LMCACHE_PRE_CACHING_HASH_ALGORITHM".into(), "sha256_cbor_64bit".into()));
        }
    }
    Serve { port, args: a, env }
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
        assert!(!j.contains("--rbln-num-devices-per-local-rank"), "{j}");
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
        assert!(s.env.contains(&("PYTHONHASHSEED".into(), "0".into())));
        assert!(s.env.contains(&("LMCACHE_CHUNK_SIZE".into(), "1024".into())));

        let cpu = cr13.replace("dtype: fp8", "offload: { tier: cpu, cpuMaxGb: 10 }");
        let s = serve(&spec(&cpu));
        assert!(s.env.contains(&("LMCACHE_MAX_LOCAL_CPU_SIZE".into(), "10".into())));
        assert!(s.env.contains(&("PYTHONHASHSEED".into(), "0".into())));
        assert!(s.env.contains(&("LMCACHE_CHUNK_SIZE".into(), "1024".into())));
    }

    #[test]
    fn extra_args_are_appended_last() {
        let y = ATOM_CHAT.replace("maxNumSeqs: 4", "maxNumSeqs: 4\n  extraArgs: [--trust-remote-code]");
        assert!(joined(&y).ends_with("--rbln-sub-block-size 512 --trust-remote-code"));
    }

    // ---- P/D 역할별 ----
    use crate::validate::tests::PD_MINIMAX;

    fn val<'a>(a: &'a [String], flag: &str) -> Option<&'a str> {
        a.iter().position(|x| x == flag).map(|i| a[i + 1].as_str())
    }

    fn pd(extra: &[(&str, &str)]) -> (Serve, Serve) {
        let mut y = PD_MINIMAX.to_string();
        for (from, to) in extra {
            assert!(y.contains(from), "{from}");
            y = y.replace(from, to);
        }
        let s = spec(&y);
        (serve_role(&s, Role::Prefill), serve_role(&s, Role::Decode))
    }

    #[test]
    fn pd_roles_get_their_own_parallelism_port_and_connector() {
        let (p, d) = pd(&[]);
        assert_eq!((p.port, d.port), (8000, 8200));
        assert_eq!(val(&p.args, "--pipeline-parallel-size"), Some("4"));
        assert_eq!(val(&p.args, "--max-num-seqs"), Some("4"));
        assert!(!p.args.contains(&"--enable-expert-parallel".to_string()));
        assert!(!p.args.contains(&"--data-parallel-size".to_string()));
        assert_eq!(val(&d.args, "--data-parallel-size"), Some("4"));
        assert_eq!(val(&d.args, "--max-num-seqs"), Some("1"));
        assert!(d.args.contains(&"--enable-expert-parallel".to_string()));
        assert!(!d.args.contains(&"--pipeline-parallel-size".to_string()));
        // LMCache 없이 → 양쪽 모두 NIXL 단독(pull, 장치 간 전송).
        for s in [&p, &d] {
            let c: serde_json::Value = serde_json::from_str(val(&s.args, "--kv-transfer-config").unwrap()).unwrap();
            assert_eq!(c["kv_connector"], "RblnNixlConnector");
            assert_eq!(c["kv_buffer_device"], "rbln");
            assert!(
                s.env
                    .contains(&("VLLM_NIXL_SIDE_CHANNEL_HOST".into(), "$(POD_IP)".into()))
            );
        }
        assert!(p.env.contains(&("VLLM_NIXL_SIDE_CHANNEL_PORT".into(), "5559".into())));
        assert!(d.env.contains(&("VLLM_NIXL_SIDE_CHANNEL_PORT".into(), "5659".into())));
        assert!(!p.args.iter().any(|a| a == "--rbln-num-devices-per-local-rank"));
        assert!(!d.args.iter().any(|a| a == "--rbln-num-devices-per-local-rank"));
        // KV 이벤트 토픽은 풀이 보는 주소(`PodIP:8000`)다.
        let ev: serde_json::Value = serde_json::from_str(val(&d.args, "--kv-events-config").unwrap()).unwrap();
        assert_eq!(ev["topic"], "kv@$(POD_IP):8000@minimax-m2.7");
        assert_eq!(ev["publisher"], "zmq");
    }

    #[test]
    fn pd_shared_flags_are_identical_across_roles() {
        let (p, d) = pd(&[]);
        for f in [
            "serve",
            "--served-model-name",
            "--revision",
            "--model-impl",
            "--max-model-len",
            "--block-size",
            "--max-num-batched-tokens",
            "--kv-cache-dtype",
            "--speculative-config",
            "--rbln-sub-block-size",
        ] {
            let at = |a: &[String]| {
                a.iter()
                    .position(|x| x == f)
                    .map(|i| (a[i].clone(), a.get(i + 1).cloned()))
            };
            assert!(at(&p.args).is_some(), "{f}");
            assert_eq!(at(&p.args), at(&d.args), "{f}");
        }
        assert_eq!(val(&p.args, "serve"), Some("MiniMaxAI/MiniMax-M2.7"));
    }

    #[test]
    fn pd_lmcache_is_prefill_only_via_multi_connector() {
        let (p, d) = pd(&[("subBlockSize: 512 }", "subBlockSize: 512, offload: { tier: rds } }")]);
        let pc: serde_json::Value = serde_json::from_str(val(&p.args, "--kv-transfer-config").unwrap()).unwrap();
        assert_eq!(pc["kv_connector"], "MultiConnector");
        let conns = pc["kv_connector_extra_config"]["connectors"].as_array().unwrap();
        assert_eq!(conns[0]["kv_connector"], "RBLNLMCacheConnectorV1");
        assert_eq!(conns[1]["kv_connector"], "RblnNixlConnector");
        let dc: serde_json::Value = serde_json::from_str(val(&d.args, "--kv-transfer-config").unwrap()).unwrap();
        assert_eq!(dc["kv_connector"], "RblnNixlConnector", "decode는 NIXL 단독");
        let has = |s: &Serve, k: &str| s.env.iter().any(|(n, _)| n == k);
        assert!(has(&p, "LMCACHE_STORAGE_PLUGINS") && has(&p, "LMCACHE_ENABLE_KV_EVENTS"));
        assert!(!has(&d, "LMCACHE_STORAGE_PLUGINS") && !has(&d, "LMCACHE_ENABLE_KV_EVENTS"));
        assert!(p.env.contains(&("LMCACHE_CHUNK_SIZE".into(), "4096".into())));
        assert!(p.env.contains(&("PYTHONHASHSEED".into(), "0".into())));
        assert!(!d.env.iter().any(|(k, _)| k == "PYTHONHASHSEED"));
        assert_eq!(val(&p.args, "--gpu-memory-utilization"), Some("0.85"));
        assert_eq!(val(&d.args, "--gpu-memory-utilization"), None);
    }

    #[test]
    fn pd_chunk_mode_applies_to_nixl_entry_on_both_roles() {
        let (p, d) = pd(&[("rdma: { nicsPerPod: 2 }", "rdma: { nicsPerPod: 2 }\n  chunkMode: true")]);
        for s in [&p, &d] {
            let c: serde_json::Value = serde_json::from_str(val(&s.args, "--kv-transfer-config").unwrap()).unwrap();
            assert_eq!(c["kv_connector_extra_config"]["chunk_mode"], true);
        }
    }

    #[test]
    fn agg_serve_is_unchanged_by_the_role_refactor() {
        let s = spec(ATOM_CHAT);
        assert_eq!(serve(&s), serve_role(&s, Role::Agg));
        assert_eq!(serve(&s).port, 8000);
    }
}
