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
    [
        doc(&r.claim),
        doc(&r.pvc),
        doc(&r.warmup),
        doc(&r.deployment),
        doc(&r.service),
        doc(&r.catalog),
    ]
    .join("---\n")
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
    r.warmup.spec.as_ref().unwrap().template.spec.as_ref().unwrap()
}

fn pod_of_deploy(r: &Rendered) -> &k8s_openapi::api::core::v1::PodSpec {
    r.deployment.spec.as_ref().unwrap().template.spec.as_ref().unwrap()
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
fn ownership_naming_and_labels() {
    let r = by_name("exaone-3-5-32b");
    let owner = |m: &k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta| {
        m.owner_references.as_ref().map(|o| o[0].uid.clone())
    };
    assert_eq!(owner(&r.claim.metadata).as_deref(), Some("uid-exaone-3-5-32b"));
    assert_eq!(owner(&r.deployment.metadata).as_deref(), Some("uid-exaone-3-5-32b"));
    assert_eq!(owner(&r.service.metadata).as_deref(), Some("uid-exaone-3-5-32b"));
    assert_eq!(owner(&r.warmup.metadata).as_deref(), Some("uid-exaone-3-5-32b"));
    assert!(r.pvc.metadata.owner_references.is_none(), "PVC는 CR 삭제 시에도 보존");
    assert_eq!(r.claim.metadata.name.as_deref(), Some("exaone-3-5-32b-npu"));
    assert_eq!(r.pvc.metadata.name.as_deref(), Some("exaone-3-5-32b-compile-cache"));
    assert!(
        r.warmup
            .metadata
            .name
            .as_deref()
            .unwrap()
            .starts_with("exaone-3-5-32b-warmup-")
    );

    let d_labels = r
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
    let w_labels = r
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
    let sel = r.service.spec.as_ref().unwrap().selector.clone().unwrap();
    assert!(sel.iter().all(|(k, v)| d_labels.get(k) == Some(v)));
    assert!(!sel.iter().all(|(k, v)| w_labels.get(k) == Some(v)));
    // 같은 이름의 Job이 spec 변경 시 새로 생기도록 해시가 이름에 들어간다.
    assert!(r.warmup.metadata.name.as_deref().unwrap().ends_with(&r.spec_hash[..8]));
}

#[test]
fn dra_claim_and_rollout_strategy() {
    let r = by_name("exaone-3-5-32b");
    let req = &r.claim.spec.spec.devices.as_ref().unwrap().requests.as_ref().unwrap()[0];
    let ex = req.exactly.as_ref().unwrap();
    assert_eq!(ex.device_class_name, "npu.rebellions.ai");
    assert_eq!(ex.count, Some(8));
    assert_eq!(
        ex.selectors.as_ref().unwrap()[0].cel.as_ref().unwrap().expression,
        r#"device.attributes["npu.rebellions.ai"].productName == "RBLN-CA25""#
    );
    let c = &r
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
    assert!(embed.claim.spec.spec.devices.as_ref().unwrap().constraints.is_none());
    // NPU는 한정 자원이므로 롤아웃 시 추가 Pod(surge)를 만들지 않는다.
    let st = r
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
    assert_eq!(scaled.warmup.metadata.name, base.warmup.metadata.name);
    nm.spec.engine.max_num_seqs = Some(8);
    let changed = render(&nm).unwrap();
    assert_ne!(changed.warmup.metadata.name, base.warmup.metadata.name);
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
