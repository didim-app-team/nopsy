//! M9 프로파일 세션 검증·렌더.

use nopsy_operator::crd::{NopsyModel, Phase};
use nopsy_operator::profile::{
    NopsyProfile, NopsyProfileSpec, ProfileMode, apply_drain, choose_mode, render_profile, validate_session,
};
use nopsy_operator::render::render;

fn model() -> NopsyModel {
    let mut nm: NopsyModel = serde_yaml::from_str(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/k8s/base/samples/exaone-3-5-32b.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    nm.metadata.uid = Some("uid-model".into());
    nm.status = Some(nopsy_operator::crd::NopsyModelStatus {
        phase: Phase::Ready,
        ..Default::default()
    });
    nm
}

fn session(role: &str) -> NopsyProfile {
    let mut p = NopsyProfile::new(
        "session",
        NopsyProfileSpec {
            model: "exaone-3-5-32b".into(),
            role: role.into(),
            ttl_seconds: 1800,
        },
    );
    p.metadata.namespace = Some("nopsy-serving".into());
    p.metadata.uid = Some("uid-profile".into());
    p
}

#[test]
fn rejects_missing_model_bad_role_and_duplicate_session() {
    let spec = NopsyProfileSpec {
        model: "missing".into(),
        role: "agg".into(),
        ttl_seconds: 1800,
    };
    let err = validate_session(&spec, None, 0).unwrap_err();
    assert!(err.iter().any(|e| e.contains("not found")));

    let mut nm = model();
    let bad = NopsyProfileSpec {
        model: "exaone-3-5-32b".into(),
        role: "worker".into(),
        ttl_seconds: 1800,
    };
    assert!(validate_session(&bad, Some(&nm), 0).is_err());

    let ok = NopsyProfileSpec {
        model: "exaone-3-5-32b".into(),
        role: "agg".into(),
        ttl_seconds: 1800,
    };
    let dup = validate_session(&ok, Some(&nm), 1).unwrap_err();
    assert!(dup.iter().any(|e| e.contains("already exists")));

    nm.status.as_mut().unwrap().phase = Phase::WarmingUp;
    assert!(validate_session(&ok, Some(&nm), 0).is_err());
    nm.status.as_mut().unwrap().phase = Phase::Ready;
    assert_eq!(validate_session(&ok, Some(&nm), 0).unwrap().as_str(), "agg");
}

#[test]
fn spare_when_free_devices_cover_replica_otherwise_drain() {
    assert_eq!(choose_mode(8, 8), ProfileMode::Spare);
    assert_eq!(choose_mode(7, 8), ProfileMode::Drain);
}

#[test]
fn profile_pod_is_isolated_and_shares_trace_dir_with_sidecar() {
    let nm = model();
    let p = session("agg");
    let rendered = render_profile(&nm, &p, nopsy_operator::args::Role::Agg).unwrap();
    let labels = rendered.pod.metadata.labels.clone().unwrap();
    assert!(!labels.contains_key("nopsy.ai/model"));
    assert_eq!(labels.get("nopsy.ai/role").map(String::as_str), Some("profile"));
    let spec = rendered.pod.spec.as_ref().unwrap();
    let vllm = spec.containers.iter().find(|c| c.name == "vllm").unwrap();
    let env = vllm.env.clone().unwrap_or_default();
    assert!(
        env.iter()
            .any(|e| e.name == "RBLN_PROFILER" && e.value.as_deref() == Some("1"))
    );
    assert!(env.iter().any(|e| e.name == "RBLN_PROFILER_DIR"));
    assert!(
        !spec.containers.iter().any(|c| c.name == "vllm-warmup"),
        "warmup container must stay off the profile pod"
    );
    let side = spec.containers.iter().find(|c| c.name == "profile-files").unwrap();
    let mount = &side.volume_mounts.as_ref().unwrap()[0];
    assert_eq!(mount.mount_path, "/profile");
    assert_eq!(mount.read_only, Some(true));
    let cmd = side.command.clone().unwrap_or_default().join(" ");
    assert!(cmd.contains("os.walk"), "sidecar must list rank directories");
    let cache = spec
        .volumes
        .as_ref()
        .unwrap()
        .iter()
        .find(|v| v.name == "compile-cache")
        .unwrap();
    assert_eq!(
        cache.persistent_volume_claim.as_ref().unwrap().claim_name,
        "exaone-3-5-32b-compile-cache"
    );
    let cache_mount = vllm
        .volume_mounts
        .as_ref()
        .unwrap()
        .iter()
        .find(|m| m.name == "compile-cache")
        .unwrap();
    assert_eq!(cache_mount.mount_path, "/cache");
    assert_ne!(cache_mount.read_only, Some(true));
    let serving = render(&nm).unwrap();
    let warm_env = serving.units[0]
        .warmup
        .spec
        .as_ref()
        .unwrap()
        .template
        .spec
        .as_ref()
        .unwrap()
        .containers[0]
        .env
        .clone()
        .unwrap_or_default();
    assert!(!warm_env.iter().any(|e| e.name == "RBLN_PROFILER"));
}

#[test]
fn drain_annotation_lowers_only_that_role_replicas() {
    let mut nm = model();
    nm.metadata.annotations = Some([("nopsy.ai/profile-drain".into(), "agg".into())].into());
    let mut rendered = render(&nm).unwrap();
    let before = rendered.units[0].replicas;
    apply_drain(&nm, &mut rendered);
    assert_eq!(rendered.units[0].replicas, before - 1);
    assert_eq!(
        rendered.units[0].deployment.spec.as_ref().unwrap().replicas,
        Some(before - 1)
    );
}
