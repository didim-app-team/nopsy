//! 렌더러 테이블/골든 테스트: 샘플 CR(`deploy/k8s/base/samples`)과 `tests/fixtures`를 입력으로 쓴다.

use std::path::{Path, PathBuf};

use nopsy_operator::crd::NopsyModel;
use nopsy_operator::render::{Rendered, render};
use serde::Serialize;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn sample_dir() -> PathBuf {
    root().join("../../deploy/k8s/base/samples")
}

fn yaml_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "yaml") && p.file_name().is_some_and(|n| n != "kustomization.yaml")
        })
        .collect();
    v.sort();
    v
}

fn cases() -> Vec<PathBuf> {
    let mut v = yaml_files(&sample_dir());
    v.extend(yaml_files(&root().join("tests/fixtures")));
    v
}

fn load(p: &Path) -> NopsyModel {
    let mut nm: NopsyModel = serde_yaml::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    // 소유자 참조를 골든에 포함하기 위해 고정 uid를 부여한다.
    nm.metadata.uid = Some(format!("uid-{}", nm.metadata.name.clone().unwrap()));
    nm
}

fn doc<T: Serialize>(v: &T) -> String {
    serde_yaml::to_string(v).unwrap()
}

fn golden_text(r: &Rendered) -> String {
    let mut docs = vec![doc(&r.pvc)];
    for u in &r.units {
        docs.extend([doc(&u.claim), doc(&u.warmup), doc(&u.deployment)]);
    }
    docs.extend(r.services.iter().map(doc));
    docs.extend(r.extras.iter().map(doc));
    docs.push(doc(&r.catalog));
    docs.join("---\n")
}

#[test]
fn golden_files_match() {
    let update = std::env::var("UPDATE_GOLDEN").is_ok();
    for p in cases() {
        let r = render(&load(&p)).unwrap_or_else(|e| panic!("{}: {e:?}", p.display()));
        let name = p.file_stem().unwrap().to_string_lossy().into_owned();
        let g = root().join(format!("tests/golden/{name}.yaml"));
        let got = golden_text(&r);
        if update {
            std::fs::write(&g, &got).unwrap();
            continue;
        }
        let want =
            std::fs::read_to_string(&g).unwrap_or_else(|_| panic!("골든 없음: {} (UPDATE_GOLDEN=1)", g.display()));
        assert_eq!(got, want, "골든 불일치: {name} (UPDATE_GOLDEN=1로 갱신 후 diff 검토)");
    }
}

#[test]
fn all_samples_validate_and_render() {
    let files = yaml_files(&sample_dir());
    assert!(files.len() >= 6, "태스크별 샘플 6종 이상");
    for p in files {
        render(&load(&p)).unwrap_or_else(|e| panic!("{}: {e:?}", p.display()));
    }
}

fn by_name(n: &str) -> Rendered {
    let p = cases().into_iter().find(|p| p.file_stem().unwrap() == n).unwrap();
    render(&load(&p)).unwrap()
}

fn pod_of_job(r: &Rendered) -> &k8s_openapi::api::core::v1::PodSpec {
    r.units[0].warmup.spec.as_ref().unwrap().template.spec.as_ref().unwrap()
}

fn pod_of_deploy(r: &Rendered) -> &k8s_openapi::api::core::v1::PodSpec {
    r.units[0]
        .deployment
        .spec
        .as_ref()
        .unwrap()
        .template
        .spec
        .as_ref()
        .unwrap()
}

#[test]
fn warmup_job_and_deployment_share_image_args_and_env() {
    for p in cases() {
        let r = render(&load(&p)).unwrap();
        let (j, d) = (&pod_of_job(&r).containers[0], &pod_of_deploy(&r).containers[0]);
        assert_eq!(j.image, d.image, "{}", p.display());
        assert_eq!(j.args, d.args, "{}: Warm-up과 서빙 인자는 같아야 한다", p.display());
        assert_eq!(j.env, d.env);
        assert_eq!(j.resources, d.resources);
        assert_eq!(pod_of_job(&r).resource_claims, pod_of_deploy(&r).resource_claims);
        // Job은 서버를 띄운 뒤 종료하는 래퍼, Deployment는 vllm 직접 실행.
        assert_eq!(d.command.as_deref(), Some(&["vllm".to_string()][..]));
        assert_eq!(j.command.as_ref().unwrap()[0], "/bin/sh");
        assert!(d.startup_probe.is_some() && j.startup_probe.is_none());
    }
}

#[test]
fn serving_probes_and_progress_deadline_follow_sdk_docs() {
    let r = by_name("exaone-3-5-32b");
    let d = &pod_of_deploy(&r).containers[0];
    let path =
        |p: &k8s_openapi::api::core::v1::Probe| p.http_get.as_ref().and_then(|h| h.path.clone()).unwrap_or_default();
    assert_eq!(path(d.startup_probe.as_ref().unwrap()), "/v1/models");
    assert_eq!(d.startup_probe.as_ref().unwrap().failure_threshold, Some(720));
    assert_eq!(path(d.readiness_probe.as_ref().unwrap()), "/v1/models");
    assert_eq!(path(d.liveness_probe.as_ref().unwrap()), "/health");
    assert_eq!(
        r.units[0].deployment.spec.as_ref().unwrap().progress_deadline_seconds,
        Some(7200)
    );
    let warm = pod_of_job(&r).containers[0].command.as_ref().unwrap().join(" ");
    assert!(warm.contains("/v1/models"), "{warm}");
}

#[test]
fn pd_nics_require_distinct_pcie_root() {
    let r = pd();
    for u in &r.units {
        let constraints = u
            .claim
            .spec
            .spec
            .devices
            .as_ref()
            .unwrap()
            .constraints
            .as_ref()
            .unwrap();
        assert!(
            constraints.iter().any(|c| {
                c.distinct_attribute.as_deref() == Some("resource.kubernetes.io/pcieRoot")
                    && c.requests.as_ref().is_some_and(|q| q.iter().any(|n| n == "nic"))
            }),
            "{constraints:?}"
        );
    }
}

#[test]
fn ownership_naming_and_labels() {
    let r = by_name("exaone-3-5-32b");
    let owner = |m: &k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta| {
        m.owner_references.as_ref().map(|o| o[0].uid.clone())
    };
    assert_eq!(owner(&r.units[0].claim.metadata).as_deref(), Some("uid-exaone-3-5-32b"));
    assert_eq!(
        owner(&r.units[0].deployment.metadata).as_deref(),
        Some("uid-exaone-3-5-32b")
    );
    assert_eq!(owner(&r.services[0].metadata).as_deref(), Some("uid-exaone-3-5-32b"));
    assert_eq!(
        owner(&r.units[0].warmup.metadata).as_deref(),
        Some("uid-exaone-3-5-32b")
    );
    assert!(r.pvc.metadata.owner_references.is_none(), "PVC는 CR 삭제 시에도 보존");
    assert_eq!(r.units[0].claim.metadata.name.as_deref(), Some("exaone-3-5-32b-npu"));
    assert_eq!(r.pvc.metadata.name.as_deref(), Some("exaone-3-5-32b-compile-cache"));
    assert!(
        r.units[0]
            .warmup
            .metadata
            .name
            .as_deref()
            .unwrap()
            .starts_with("exaone-3-5-32b-warmup-")
    );

    let d_labels = r.units[0]
        .deployment
        .spec
        .as_ref()
        .unwrap()
        .template
        .metadata
        .as_ref()
        .unwrap()
        .labels
        .clone()
        .unwrap();
    assert_eq!(d_labels["nopsy.ai/model"], "exaone-3.5-32b");
    assert_eq!(d_labels["nopsy.ai/role"], "agg");
    let w_labels = r.units[0]
        .warmup
        .spec
        .as_ref()
        .unwrap()
        .template
        .metadata
        .as_ref()
        .unwrap()
        .labels
        .clone()
        .unwrap();
    assert!(
        !w_labels.contains_key("nopsy.ai/model"),
        "Warm-up Pod는 서빙 엔드포인트로 집계되면 안 된다"
    );
    assert_eq!(w_labels["nopsy.ai/role"], "warmup");
    // Service selector는 서빙 Pod만 고른다.
    let sel = r.services[0].spec.as_ref().unwrap().selector.clone().unwrap();
    assert!(sel.iter().all(|(k, v)| d_labels.get(k) == Some(v)));
    assert!(!sel.iter().all(|(k, v)| w_labels.get(k) == Some(v)));
    // 같은 이름의 Job이 spec 변경 시 새로 생기도록 해시가 이름에 들어간다.
    assert!(
        r.units[0]
            .warmup
            .metadata
            .name
            .as_deref()
            .unwrap()
            .ends_with(&r.spec_hash[..8])
    );
}

#[test]
fn dra_claim_and_rollout_strategy() {
    let r = by_name("exaone-3-5-32b");
    let req = &r.units[0]
        .claim
        .spec
        .spec
        .devices
        .as_ref()
        .unwrap()
        .requests
        .as_ref()
        .unwrap()[0];
    let ex = req.exactly.as_ref().unwrap();
    assert_eq!(ex.device_class_name, "npu.rebellions.ai");
    assert_eq!(ex.count, Some(8));
    assert_eq!(
        ex.selectors.as_ref().unwrap()[0].cel.as_ref().unwrap().expression,
        r#"device.attributes["npu.rebellions.ai"].productName == "RBLN-CA25""#
    );
    let c = &r.units[0]
        .claim
        .spec
        .spec
        .devices
        .as_ref()
        .unwrap()
        .constraints
        .as_ref()
        .unwrap()[0];
    assert_eq!(c.match_attribute.as_deref(), Some("resource.kubernetes.io/pcieRoot"));
    // samePcieRoot 생략(false)이면 제약 없음.
    let embed = by_name("bge-m3");
    assert!(
        embed.units[0]
            .claim
            .spec
            .spec
            .devices
            .as_ref()
            .unwrap()
            .constraints
            .is_none()
    );
    // NPU는 한정 자원이므로 롤아웃 시 추가 Pod(surge)를 만들지 않는다.
    let st = r.units[0]
        .deployment
        .spec
        .as_ref()
        .unwrap()
        .strategy
        .as_ref()
        .unwrap()
        .rolling_update
        .as_ref()
        .unwrap();
    assert_eq!(
        st.max_surge,
        Some(k8s_openapi::apimachinery::pkg::util::intstr::IntOrString::Int(0))
    );
}

#[test]
fn rds_tier_injects_node_selector_init_container_and_env() {
    let r = by_name("cr13-rds");
    let pod = pod_of_deploy(&r);
    assert_eq!(pod.node_selector.as_ref().unwrap()["rebellions.ai/rds.present"], "true");
    let init = &pod.init_containers.as_ref().unwrap()[0];
    assert!(init.command.as_ref().unwrap().join(" ").contains("ls /dev/rblnfs*"));
    assert_eq!(init.image, pod.containers[0].image);
    let args = pod.containers[0].args.as_ref().unwrap().join(" ");
    assert!(args.contains("--gpu-memory-utilization 0.85"), "{args}");
    let env: std::collections::BTreeMap<_, _> = pod.containers[0]
        .env
        .as_ref()
        .unwrap()
        .iter()
        .map(|e| (e.name.clone(), e.value.clone().unwrap()))
        .collect();
    assert_eq!(env["LMCACHE_STORAGE_PLUGINS"], "RDSBackend");
    assert_eq!(env["LMCACHE_LOCAL_CPU"], "false");
    assert_eq!(
        env["LMCACHE_EXTRA_CONFIG"],
        r#"{"rds_max_chunks":2000,"rds_buffer_size":4096}"#
    );
    // Warm-up Job도 같은 노드 제약과 init 확인을 받는다.
    assert_eq!(pod_of_job(&r).node_selector, pod.node_selector);
    assert!(pod_of_job(&r).init_containers.is_some());
    // 비 RDS 모델에는 주입하지 않는다.
    let plain = by_name("exaone-3-5-32b");
    assert!(pod_of_deploy(&plain).node_selector.is_none() && pod_of_deploy(&plain).init_containers.is_none());
}

#[test]
fn catalog_entries_match_gateway_schema() {
    let vlm = by_name("qwen3-vl-8b").catalog;
    assert_eq!(vlm.name, "qwen3-vl-8b");
    assert_eq!(vlm.model_impl.as_deref(), Some("transformers"));
    assert_eq!(vlm.sub_block_size, Some(512));
    assert_eq!(vlm.mm_limits.unwrap().max_images, 4);
    assert!(vlm.supports_modality(nopsy_common::Modality::Image));
    let stt = by_name("whisper-large-v3").catalog;
    assert_eq!(stt.task, nopsy_common::Task::AudioTranscription);
    assert_eq!(stt.sub_block_size, None);
    // 게이트웨이가 읽는 `models.yaml`(목록)로 왕복 가능.
    let y = serde_yaml::to_string(&vec![vlm.clone(), stt]).unwrap();
    let back: Vec<nopsy_common::ModelSpec> = serde_yaml::from_str(&y).unwrap();
    assert_eq!(back[0], vlm);
}

#[test]
fn invalid_spec_renders_nothing() {
    let mut nm = load(&sample_dir().join("exaone-3-5-32b.yaml"));
    nm.spec.engine.block_size = Some(12288);
    let e = render(&nm).unwrap_err();
    assert!(e.iter().any(|m| m.contains("power of two")), "{e:?}");
}

#[test]
fn spec_change_changes_hash_and_warmup_name_but_replicas_do_not() {
    let base = by_name("exaone-3-5-32b");
    let mut nm = load(&sample_dir().join("exaone-3-5-32b.yaml"));
    nm.spec.replicas = 9;
    let scaled = render(&nm).unwrap();
    assert_eq!(scaled.spec_hash, base.spec_hash);
    assert_eq!(scaled.units[0].warmup.metadata.name, base.units[0].warmup.metadata.name);
    nm.spec.engine.max_num_seqs = Some(8);
    let changed = render(&nm).unwrap();
    assert_ne!(
        changed.units[0].warmup.metadata.name,
        base.units[0].warmup.metadata.name
    );
}

#[test]
fn samples_kustomization_lists_every_sample() {
    let k: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(sample_dir().join("kustomization.yaml")).unwrap()).unwrap();
    let mut listed: Vec<String> = k["resources"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    let mut files: Vec<String> = yaml_files(&sample_dir())
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    listed.sort();
    files.sort();
    assert_eq!(listed, files);
}

fn pd() -> Rendered {
    by_name("minimax-m2-7-pd")
}

fn pod(u: &nopsy_operator::render::Unit) -> &k8s_openapi::api::core::v1::PodSpec {
    u.deployment.spec.as_ref().unwrap().template.spec.as_ref().unwrap()
}

#[test]
fn pd_renders_prefill_and_decode_units_with_roles_ports_and_sidecar() {
    use nopsy_operator::args::Role;
    let r = pd();
    assert_eq!(r.units.len(), 2);
    let (p, d) = (r.unit(Role::Prefill).unwrap(), r.unit(Role::Decode).unwrap());
    assert_eq!((p.replicas, d.replicas), (4, 4));
    assert_eq!(p.deployment.metadata.name.as_deref(), Some("minimax-m2-7-prefill"));
    assert_eq!(d.deployment.metadata.name.as_deref(), Some("minimax-m2-7-decode"));
    // decode: vLLM은 8200, 8000은 routing sidecar. prefill은 vLLM이 8000.
    let dc: Vec<&str> = pod(d).containers.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(dc.len(), 2, "{dc:?}");
    assert!(pod(d).containers.iter().any(|c| c.name == "routing-sidecar"));
    assert_eq!(pod(p).containers.len(), 1);
    let args = pod(d).containers[0].args.as_ref().unwrap().join(" ");
    assert!(args.contains("--port 8200"), "{args}");
    assert!(
        pod(p).containers[0]
            .args
            .as_ref()
            .unwrap()
            .join(" ")
            .contains("--port 8000")
    );
    // 서빙 Service는 만들지 않는다(진입점은 Gateway → InferencePool).
    assert!(r.services.is_empty());
    for u in &r.units {
        let l = u.deployment.metadata.labels.as_ref().unwrap();
        assert!(l.contains_key("llm-d.ai/role"));
        assert!(
            u.claim
                .spec
                .spec
                .devices
                .as_ref()
                .unwrap()
                .requests
                .iter()
                .flatten()
                .any(|q| q.name == "nic")
        );
    }
}

#[test]
fn pd_router_resources_and_pool_endpoint() {
    let r = pd();
    let kinds: Vec<(&str, &str)> = r
        .extras
        .iter()
        .map(|v| (v["kind"].as_str().unwrap(), v["metadata"]["name"].as_str().unwrap()))
        .collect();
    for want in [
        ("InferencePool", "minimax-m2-7"),
        ("Gateway", "minimax-m2-7-gateway"),
        ("HTTPRoute", "minimax-m2-7"),
        ("Deployment", "minimax-m2-7-epp"),
        ("DestinationRule", "minimax-m2-7-epp"),
    ] {
        assert!(kinds.contains(&want), "{want:?} in {kinds:?}");
    }
    assert_eq!(
        r.catalog.pool_endpoint.as_deref(),
        Some("http://minimax-m2-7-gateway-istio.nopsy-serving.svc.cluster.local:80")
    );
    // 게이트웨이 클래스가 istio가 아니면 DestinationRule은 만들지 않고, endpointUrl이 풀 엔드포인트가 된다.
    let p = sample_dir().join("minimax-m2-7-pd.yaml");
    let y = std::fs::read_to_string(p).unwrap().replace(
        "    router:\n",
        "    router:\n      gatewayClassName: agentgateway\n      endpointUrl: http://pool.example:80\n",
    );
    let mut nm: NopsyModel = serde_yaml::from_str(&y).unwrap();
    nm.metadata.uid = Some("u".into());
    let r = render(&nm).unwrap();
    assert!(!r.extras.iter().any(|v| v["kind"] == "DestinationRule"));
    assert_eq!(r.catalog.pool_endpoint.as_deref(), Some("http://pool.example:80"));
}

#[test]
fn pd_replica_change_keeps_spec_hash_but_spec_change_does_not() {
    let y = std::fs::read_to_string(sample_dir().join("minimax-m2-7-pd.yaml")).unwrap();
    let h = |y: &str| {
        let mut nm: NopsyModel = serde_yaml::from_str(y).unwrap();
        nm.metadata.uid = Some("u".into());
        render(&nm).unwrap().spec_hash
    };
    let base = h(&y);
    assert_eq!(
        base,
        h(&y.replace("prefill: { replicas: 4", "prefill: { replicas: 6")),
        "replicas는 해시 제외"
    );
    assert_ne!(
        base,
        h(&y.replace("num_speculative_tokens\":3", "num_speculative_tokens\":2"))
    );
}

// ---------------------------------------------------------------- M7 자동 배치

mod auto {
    use nopsy_operator::crd::{NopsyModel, PlacementChoice};
    use nopsy_operator::placement::pin_hash;
    use nopsy_operator::render::{Placed, render, render_with};

    const AUTO: &str = r#"
apiVersion: nopsy.ai/v1alpha1
kind: NopsyModel
metadata: { name: exaone, namespace: serving, uid: uid-1 }
spec:
  servedModelName: exaone-32b
  source: { hfId: LGAI/EXAONE-3.5-32B-Instruct, revision: abc123 }
  task: chat
  image: repo/rbln-serve:0.12.1
  npu: { product: RBLN-CA25, devicesPerReplica: 1 }
  replicas: 4
  engine: { modelImpl: transformers, maxModelLen: 8192, blockSize: 4096, maxNumBatchedTokens: 128, maxNumSeqs: 4 }
  compileCache: { size: 100Gi }
  placement:
    mode: auto
    profile: { paramsB: 32, weightDtype: int8, kvBytesPerToken: 262144, minConcurrentSeqs: 4 }
"#;

    fn nm(y: &str) -> NopsyModel {
        serde_yaml::from_str(y).unwrap()
    }

    fn choice(g: u32, spans: bool, cards: &[&str]) -> PlacementChoice {
        PlacementChoice {
            product: "RBLN-CA25".into(),
            group_size: g,
            replicas: 2,
            spans_cards: spans,
            cards: cards.iter().map(|s| s.to_string()).collect(),
            nodes: vec!["n1".into(), "n2".into()],
            rationale: String::new(),
        }
    }

    #[test]
    fn auto_sample_parses_and_renders_once_placed() {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/k8s/base/samples/auto/exaone-32b-auto.yaml");
        let n: NopsyModel = serde_yaml::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        assert!(n.spec.is_auto());
        assert!(nopsy_operator::placement::validate_auto(&n.spec).is_empty());
        let c = choice(4, false, &["n1-card0"]);
        render_with(
            &n,
            Some(&Placed {
                choice: &c,
                moving: false,
            }),
        )
        .unwrap();
    }

    #[test]
    fn auto_without_placement_renders_nothing_and_invalid_profile_is_reported() {
        let e = render(&nm(AUTO)).unwrap_err().join(";");
        assert!(e.contains("no placement decided"), "{e}");
        let bad = AUTO.replace("paramsB: 32", "paramsB: 0");
        let c = choice(4, false, &["a"]);
        let e = render_with(
            &nm(&bad),
            Some(&Placed {
                choice: &c,
                moving: false,
            }),
        )
        .unwrap_err();
        assert!(e.iter().any(|m| m.contains("paramsB")), "{e:?}");
    }

    #[test]
    fn in_card_group_pins_cards_nodes_and_requires_same_card() {
        let c = choice(4, false, &["n1-card0", "n2-card1"]);
        let r = render_with(
            &nm(AUTO),
            Some(&Placed {
                choice: &c,
                moving: false,
            }),
        )
        .unwrap();
        let u = &r.units[0];
        // effective spec: 4칩 × 2 replica
        assert_eq!(u.deployment.spec.as_ref().unwrap().replicas, Some(2));
        let claim = u.claim.spec.spec.devices.as_ref().unwrap();
        let req = claim.requests.as_ref().unwrap()[0].exactly.as_ref().unwrap();
        assert_eq!(req.count, Some(4));
        let cel = &req.selectors.as_ref().unwrap()[0].cel.as_ref().unwrap().expression;
        assert!(cel.contains("productName == \"RBLN-CA25\""), "{cel}");
        assert!(cel.contains("sid in [\"n1-card0\", \"n2-card1\"]"), "{cel}");
        let cons = claim.constraints.as_ref().unwrap();
        assert!(
            cons.iter()
                .any(|c| c.match_attribute.as_deref() == Some("npu.rebellions.ai/sid"))
        );
        // 이름: 핀 해시 접미 + 인스턴스 라벨.
        let name = u.claim.metadata.name.clone().unwrap();
        assert_eq!(name, format!("exaone-npu-{}", pin_hash(&c)));
        let labels = u.claim.spec.metadata.as_ref().unwrap().labels.as_ref().unwrap();
        assert_eq!(labels["nopsy.ai/placement-instance"], "serving.exaone");
        // Pod: 같은 claim 템플릿 이름 + 노드 어피니티(서빙·Warm-up 모두).
        for pod in [
            u.deployment.spec.as_ref().unwrap().template.spec.as_ref().unwrap(),
            u.warmup.spec.as_ref().unwrap().template.spec.as_ref().unwrap(),
        ] {
            assert_eq!(
                pod.resource_claims.as_ref().unwrap()[0]
                    .resource_claim_template_name
                    .as_deref(),
                Some(name.as_str())
            );
            let term = &pod
                .affinity
                .as_ref()
                .unwrap()
                .node_affinity
                .as_ref()
                .unwrap()
                .required_during_scheduling_ignored_during_execution
                .as_ref()
                .unwrap()
                .node_selector_terms[0];
            let m = &term.match_expressions.as_ref().unwrap()[0];
            assert_eq!(
                (m.key.as_str(), m.values.clone().unwrap()),
                ("kubernetes.io/hostname", vec!["n1".to_string(), "n2".to_string()])
            );
        }
    }

    #[test]
    fn card_spanning_group_has_no_same_card_constraint() {
        let c = choice(8, true, &["n1-card0", "n1-card1"]);
        let r = render_with(
            &nm(AUTO),
            Some(&Placed {
                choice: &c,
                moving: false,
            }),
        )
        .unwrap();
        let claim = r.units[0].claim.spec.spec.devices.as_ref().unwrap();
        assert!(claim.constraints.is_none());
        let req = claim.requests.as_ref().unwrap()[0].exactly.as_ref().unwrap();
        assert_eq!(req.count, Some(8));
    }

    #[test]
    fn hash_follows_effective_spec_and_pin_changes_keep_hash() {
        let a = render_with(
            &nm(AUTO),
            Some(&Placed {
                choice: &choice(4, false, &["x"]),
                moving: false,
            }),
        )
        .unwrap();
        let b = render_with(
            &nm(AUTO),
            Some(&Placed {
                choice: &choice(8, true, &["x", "y"]),
                moving: false,
            }),
        )
        .unwrap();
        assert_ne!(a.spec_hash, b.spec_hash, "그룹 크기가 바뀌면 재컴파일(Warm-up)");
        // 같은 그룹 크기에서 카드만 바뀌는 재배치: 해시 동일(컴파일 캐시 재사용), claim 템플릿 이름만 변경.
        let c = render_with(
            &nm(AUTO),
            Some(&Placed {
                choice: &choice(4, false, &["z"]),
                moving: false,
            }),
        )
        .unwrap();
        assert_eq!(a.spec_hash, c.spec_hash);
        assert_ne!(a.units[0].claim.metadata.name, c.units[0].claim.metadata.name);
        assert_eq!(a.units[0].warmup.metadata.name, c.units[0].warmup.metadata.name);
    }

    #[test]
    fn moving_rollout_surges_first() {
        let c = choice(4, false, &["x"]);
        let strat = |moving: bool, replicas: u32| {
            let mut c = c.clone();
            c.replicas = replicas;
            let r = render_with(&nm(AUTO), Some(&Placed { choice: &c, moving })).unwrap();
            let ru = r.units[0]
                .deployment
                .spec
                .as_ref()
                .unwrap()
                .strategy
                .as_ref()
                .unwrap()
                .rolling_update
                .clone()
                .unwrap();
            (ru.max_surge.unwrap(), ru.max_unavailable.unwrap())
        };
        use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString::Int;
        assert_eq!(strat(false, 2), (Int(0), Int(1)));
        assert_eq!(strat(true, 1), (Int(1), Int(0)));
        assert_eq!(strat(true, 2), (Int(1), Int(1)));
    }

    #[test]
    fn warmup_measures_ttft_and_itl_for_chat_auto_only() {
        let c = choice(4, false, &["x"]);
        let r = render_with(
            &nm(AUTO),
            Some(&Placed {
                choice: &c,
                moving: false,
            }),
        )
        .unwrap();
        let script = &r.units[0]
            .warmup
            .spec
            .as_ref()
            .unwrap()
            .template
            .spec
            .as_ref()
            .unwrap()
            .containers[0]
            .command
            .as_ref()
            .unwrap()[2];
        assert!(
            script.contains("/dev/termination-log") && script.contains("max_tokens") && script.contains("exaone-32b"),
            "{script}"
        );
        // 측정은 서버를 내리기 전에 하고 실패해도 Warm-up은 성공한다.
        assert!(script.find("termination-log").unwrap() < script.find("kill $pid").unwrap());
        assert!(script.contains("|| true"));
        // 셸 문법 검사(실행하지 않음).
        let ok = std::process::Command::new("sh")
            .arg("-n")
            .arg("-c")
            .arg(script)
            .status()
            .unwrap();
        assert!(ok.success(), "{script}");
        let embed = AUTO.replace("task: chat", "task: embedding");
        let mut n = nm(&embed);
        n.spec.modalities = vec![nopsy_operator::crd::ModalityKind::Text];
        let r = render_with(
            &n,
            Some(&Placed {
                choice: &c,
                moving: false,
            }),
        )
        .unwrap();
        let s = &r.units[0]
            .warmup
            .spec
            .as_ref()
            .unwrap()
            .template
            .spec
            .as_ref()
            .unwrap()
            .containers[0]
            .command
            .as_ref()
            .unwrap()[2];
        assert!(!s.contains("termination-log"));
    }
}

fn cache_mount(
    mounts: &Option<Vec<k8s_openapi::api::core::v1::VolumeMount>>,
) -> &k8s_openapi::api::core::v1::VolumeMount {
    mounts
        .as_ref()
        .unwrap()
        .iter()
        .find(|m| m.name == "compile-cache")
        .expect("compile-cache mount")
}

#[test]
fn compile_cache_pvc_is_rwx_and_mounted_writable() {
    for p in cases() {
        let nm = load(&p);
        let r = render(&nm).unwrap();
        let spec = r.pvc.spec.as_ref().unwrap();
        assert_eq!(
            spec.access_modes.as_deref(),
            Some(&["ReadWriteMany".to_string()][..]),
            "{}",
            p.display()
        );
        assert_eq!(
            spec.storage_class_name,
            nm.spec.compile_cache.storage_class_name,
            "{}",
            p.display()
        );
        let claim = format!("{}-compile-cache", nm.metadata.name.clone().unwrap());
        assert_eq!(r.pvc.metadata.name.as_deref(), Some(claim.as_str()));
        for u in &r.units {
            for pod in [
                u.warmup.spec.as_ref().unwrap().template.spec.as_ref().unwrap(),
                u.deployment.spec.as_ref().unwrap().template.spec.as_ref().unwrap(),
            ] {
                let vol = pod
                    .volumes
                    .as_ref()
                    .unwrap()
                    .iter()
                    .find(|v| v.name == "compile-cache")
                    .unwrap();
                assert_eq!(vol.persistent_volume_claim.as_ref().unwrap().claim_name, claim);
                assert_ne!(vol.persistent_volume_claim.as_ref().unwrap().read_only, Some(true));
                let m = cache_mount(&pod.containers[0].volume_mounts);
                assert_eq!(m.mount_path, "/cache");
                assert_ne!(m.read_only, Some(true));
            }
        }
    }

    // 픽스처 `cr13-rds`는 storageClassName을 생략한다 → PVC에도 필드가 없어 기본 StorageClass를 쓴다.
    let omitted = by_name("cr13-rds");
    assert!(omitted.pvc.spec.as_ref().unwrap().storage_class_name.is_none());
}
