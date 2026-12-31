//! 실제 API 서버(kind) 통합 테스트. 기본은 `#[ignore]`.
//!
//! ```text
//! kind create cluster --name nopsy-test --image kindest/node:v1.34.0
//! NOPSY_TEST_KUBE_CONTEXT=kind-nopsy-test cargo test -p nopsy-operator --test kind -- --include-ignored
//! ```
//!
//! NPU/DRA 드라이버가 없으므로 Warm-up Pod는 스케줄되지 않는다. 따라서 여기서는 렌더링된 모든 오브젝트가
//! 실제 API 서버의 스키마·Server-Side Apply·finalizer 흐름을 통과하는지와 삭제 시 PVC 보존을 확인한다.

use std::time::{Duration, Instant};

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, PersistentVolumeClaim, Service};
use k8s_openapi::api::resource::v1::{ResourceClaimTemplate, ResourceSlice};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Api, Client, Config};
use nopsy_operator::crd::NopsyModel;

async fn wait<T, F, Fut>(what: &str, mut f: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(v) = f().await {
            return v;
        }
        assert!(Instant::now() < end, "timeout waiting for {what}");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

#[tokio::test]
#[ignore = "needs a kind cluster (NOPSY_TEST_KUBE_CONTEXT)"]
async fn controller_applies_everything_to_a_real_api_server_and_preserves_pvc() {
    let Ok(ctx) = std::env::var("NOPSY_TEST_KUBE_CONTEXT") else {
        eprintln!("NOPSY_TEST_KUBE_CONTEXT not set; skipping");
        return;
    };
    let cfg = Config::from_custom_kubeconfig(
        Kubeconfig::read().unwrap(),
        &KubeConfigOptions {
            context: Some(ctx),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = Client::try_from(cfg).unwrap();
    let ns = format!("nopsy-it-{}", std::process::id());
    let pp = PatchParams::apply("nopsy-it").force();

    // CRD + 네임스페이스
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let crd: CustomResourceDefinition = serde_yaml::from_str(
        &std::fs::read_to_string(root.join("../../deploy/k8s/base/crd/nopsymodels.nopsy.ai.yaml")).unwrap(),
    )
    .unwrap();
    Api::<CustomResourceDefinition>::all(client.clone())
        .patch("nopsymodels.nopsy.ai", &pp, &Patch::Apply(&crd))
        .await
        .unwrap();
    apply_profile_crd(&client, &pp, root).await;
    let nsapi: Api<Namespace> = Api::all(client.clone());
    nsapi
        .create(
            &PostParams::default(),
            &serde_json::from_value(serde_json::json!({"metadata": {"name": ns}})).unwrap(),
        )
        .await
        .unwrap();
    let crs: Api<NopsyModel> = Api::namespaced(wait_crd(&client, &ns).await, &ns);

    let controller = tokio::spawn(nopsy_operator::controller::run(client.clone()));

    let mut nm: NopsyModel = serde_yaml::from_str(
        &std::fs::read_to_string(root.join("../../deploy/k8s/base/samples/exaone-3-5-32b.yaml")).unwrap(),
    )
    .unwrap();
    nm.metadata.namespace = Some(ns.clone());
    crs.create(&PostParams::default(), &nm).await.unwrap();

    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), &ns);
    let jobs: Api<Job> = Api::namespaced(client.clone(), &ns);
    let pvc = wait("PVC", || async {
        pvcs.get_opt("exaone-3-5-32b-compile-cache").await.unwrap()
    })
    .await;
    assert_eq!(
        pvc.spec.as_ref().and_then(|s| s.access_modes.as_deref()),
        Some(&["ReadWriteMany".to_string()][..])
    );
    assert_eq!(
        pvc.spec.as_ref().and_then(|s| s.storage_class_name.as_deref()),
        Some("rwx")
    );
    // kind 기본 StorageClass는 RWX를 만들지 못하고, 샘플이 가리키는 `rwx` 클래스도 없다.
    wait("compile-cache PVC Pending", || async {
        let p = pvcs.get("exaone-3-5-32b-compile-cache").await.unwrap();
        (p.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Pending")).then_some(())
    })
    .await;
    wait("claim template", || async {
        Api::<ResourceClaimTemplate>::namespaced(client.clone(), &ns)
            .get_opt("exaone-3-5-32b-npu")
            .await
            .unwrap()
    })
    .await;
    wait("service", || async {
        Api::<Service>::namespaced(client.clone(), &ns)
            .get_opt("exaone-3-5-32b")
            .await
            .unwrap()
    })
    .await;
    let job = wait("warm-up job", || async {
        let l = jobs.list(&ListParams::default()).await.unwrap().items;
        l.into_iter().next()
    })
    .await;
    assert!(job.metadata.name.unwrap().starts_with("exaone-3-5-32b-warmup-"));
    let cr = wait("WarmingUp status + finalizer", || async {
        let c = crs.get("exaone-3-5-32b").await.unwrap();
        let ok = c
            .status
            .as_ref()
            .is_some_and(|s| format!("{:?}", s.phase) == "WarmingUp")
            && c.metadata.finalizers.as_ref().is_some_and(|f| !f.is_empty());
        ok.then_some(c)
    })
    .await;
    assert!(
        cr.status.unwrap().observed_spec_hash.is_none(),
        "Deployment는 Warm-up 이후"
    );
    let deps: Api<Deployment> = Api::namespaced(client.clone(), &ns);
    assert!(deps.get_opt("exaone-3-5-32b").await.unwrap().is_none());
    let cms: Api<ConfigMap> = Api::namespaced(client.clone(), &ns);
    wait("catalog configmap", || async {
        cms.get_opt("nopsy-model-catalog").await.unwrap()
    })
    .await;

    // 삭제: finalizer가 해제되고 PVC는 남는다.
    crs.delete("exaone-3-5-32b", &DeleteParams::default()).await.unwrap();
    wait("CR gone", || async {
        crs.get_opt("exaone-3-5-32b").await.unwrap().is_none().then_some(())
    })
    .await;
    assert!(
        pvcs.get_opt("exaone-3-5-32b-compile-cache").await.unwrap().is_some(),
        "PVC 보존"
    );
    wait("owned job GC", || async {
        jobs.list(&ListParams::default())
            .await
            .unwrap()
            .items
            .is_empty()
            .then_some(())
    })
    .await;

    controller.abort();
    nsapi.delete(&ns, &DeleteParams::default()).await.unwrap();
}

async fn apply_profile_crd(client: &Client, pp: &PatchParams, root: &std::path::Path) {
    let crd: CustomResourceDefinition = serde_yaml::from_str(
        &std::fs::read_to_string(root.join("../../deploy/k8s/base/crd/nopsyprofiles.nopsy.ai.yaml")).unwrap(),
    )
    .unwrap();
    Api::<CustomResourceDefinition>::all(client.clone())
        .patch("nopsyprofiles.nopsy.ai", pp, &Patch::Apply(&crd))
        .await
        .unwrap();
}

async fn wait_crd(client: &Client, ns: &str) -> Client {
    let api: Api<NopsyModel> = Api::namespaced(client.clone(), ns);
    wait("CRD established", || async {
        api.list(&ListParams::default()).await.ok().map(|_| ())
    })
    .await;
    client.clone()
}

/// 자동 배치: 실제 API 서버에서 ResourceSlice 재고를 읽어 배치하고, 생성한 DRA claim(CEL `sid in [...]`·`matchAttribute`)이
/// API 서버의 CEL 컴파일 검증(admission)을 통과하는지 확인한다.
#[tokio::test]
#[ignore = "needs a kind cluster (NOPSY_TEST_KUBE_CONTEXT)"]
async fn auto_placement_reads_slices_and_real_api_server_accepts_pinned_claim() {
    let Ok(ctx) = std::env::var("NOPSY_TEST_KUBE_CONTEXT") else {
        eprintln!("NOPSY_TEST_KUBE_CONTEXT not set; skipping");
        return;
    };
    let cfg = Config::from_custom_kubeconfig(
        Kubeconfig::read().unwrap(),
        &KubeConfigOptions {
            context: Some(ctx),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = Client::try_from(cfg).unwrap();
    let pid = std::process::id();
    let ns = format!("nopsy-auto-{pid}");
    let pp = PatchParams::apply("nopsy-it").force();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let crd: CustomResourceDefinition = serde_yaml::from_str(
        &std::fs::read_to_string(root.join("../../deploy/k8s/base/crd/nopsymodels.nopsy.ai.yaml")).unwrap(),
    )
    .unwrap();
    Api::<CustomResourceDefinition>::all(client.clone())
        .patch("nopsymodels.nopsy.ai", &pp, &Patch::Apply(&crd))
        .await
        .unwrap();
    apply_profile_crd(&client, &pp, root).await;
    let nsapi: Api<Namespace> = Api::all(client.clone());
    nsapi
        .create(
            &PostParams::default(),
            &serde_json::from_value(serde_json::json!({"metadata": {"name": ns}})).unwrap(),
        )
        .await
        .unwrap();
    let crs: Api<NopsyModel> = Api::namespaced(wait_crd(&client, &ns).await, &ns);

    // 재고: 2노드 × 카드 4장 × 칩 4개(ATOM-Max)
    let slices: Api<ResourceSlice> = Api::all(client.clone());
    let mut slice_names = Vec::new();
    for node in ["it-n1", "it-n2"] {
        let name = format!("{node}-{pid}");
        let devices: Vec<serde_json::Value> = (0..16)
            .map(|i| {
                serde_json::json!({"name": format!("rbln{i}"), "attributes": {
                    "productName": {"string": "RBLN-CA25"}, "sid": {"string": format!("{node}-card{}", i / 4)}}})
            })
            .collect();
        let slice: ResourceSlice = serde_json::from_value(serde_json::json!({
            "apiVersion": "resource.k8s.io/v1", "kind": "ResourceSlice", "metadata": {"name": name},
            "spec": {"driver": "npu.rebellions.ai", "nodeName": node,
                     "pool": {"name": node, "generation": 1, "resourceSliceCount": 1}, "devices": devices}
        }))
        .unwrap();
        slices.create(&PostParams::default(), &slice).await.unwrap();
        slice_names.push(name);
    }

    let controller = tokio::spawn(nopsy_operator::controller::run(client.clone()));
    let mut nm: NopsyModel = serde_yaml::from_str(
        &std::fs::read_to_string(root.join("../../deploy/k8s/base/samples/auto/exaone-32b-auto.yaml")).unwrap(),
    )
    .unwrap();
    nm.metadata.namespace = Some(ns.clone());
    crs.create(&PostParams::default(), &nm).await.unwrap();

    let cr = wait("placement selected", || async {
        let c = crs.get("exaone-32b-auto").await.unwrap();
        c.status
            .as_ref()
            .and_then(|s| s.placement.as_ref())
            .is_some_and(|p| p.selected.is_some())
            .then_some(c)
    })
    .await;
    let sel = cr.status.unwrap().placement.unwrap().selected.unwrap();
    assert_eq!((sel.group_size, sel.spans_cards, sel.replicas), (4, false, 4));
    // 실제 API 서버가 CEL(`sid in [...]`)·matchAttribute가 든 claim 템플릿을 받아들였다.
    let t = wait("pinned claim template", || async {
        let l = Api::<ResourceClaimTemplate>::namespaced(client.clone(), &ns)
            .list(&ListParams::default())
            .await
            .unwrap()
            .items;
        l.into_iter().next()
    })
    .await;
    let devices = t.spec.spec.devices.unwrap();
    let cel = devices.requests.unwrap()[0].exactly.clone().unwrap().selectors.unwrap()[0]
        .cel
        .clone()
        .unwrap()
        .expression;
    assert!(cel.contains("sid in ["), "{cel}");
    assert_eq!(
        devices.constraints.unwrap()[0].match_attribute.as_deref(),
        Some("npu.rebellions.ai/sid")
    );

    crs.delete("exaone-32b-auto", &DeleteParams::default()).await.unwrap();
    wait("CR gone", || async {
        crs.get_opt("exaone-32b-auto").await.unwrap().is_none().then_some(())
    })
    .await;
    controller.abort();
    for n in slice_names {
        slices.delete(&n, &DeleteParams::default()).await.unwrap();
    }
    nsapi.delete(&ns, &DeleteParams::default()).await.unwrap();
}

/// kind에는 NPU가 없어 프로파일 Pod는 Ready가 되지 않는다. CR → Pod 생성 → 세션 삭제 후 Pod 부재와 PVC 보존을 확인한다.
#[tokio::test]
#[ignore = "needs a kind cluster (NOPSY_TEST_KUBE_CONTEXT)"]
async fn profile_session_creates_and_deletes_isolated_pod() {
    let Ok(ctx) = std::env::var("NOPSY_TEST_KUBE_CONTEXT") else {
        eprintln!("NOPSY_TEST_KUBE_CONTEXT not set; skipping");
        return;
    };
    let cfg = Config::from_custom_kubeconfig(
        Kubeconfig::read().unwrap(),
        &KubeConfigOptions {
            context: Some(ctx),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = Client::try_from(cfg).unwrap();
    let ns = format!("nopsy-prof-{}", std::process::id());
    let pp = PatchParams::apply("nopsy-it").force();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let crd: CustomResourceDefinition = serde_yaml::from_str(
        &std::fs::read_to_string(root.join("../../deploy/k8s/base/crd/nopsymodels.nopsy.ai.yaml")).unwrap(),
    )
    .unwrap();
    Api::<CustomResourceDefinition>::all(client.clone())
        .patch("nopsymodels.nopsy.ai", &pp, &Patch::Apply(&crd))
        .await
        .unwrap();
    apply_profile_crd(&client, &pp, root).await;
    let nsapi: Api<Namespace> = Api::all(client.clone());
    nsapi
        .create(
            &PostParams::default(),
            &serde_json::from_value(serde_json::json!({"metadata": {"name": ns}})).unwrap(),
        )
        .await
        .unwrap();
    wait_crd(&client, &ns).await;

    let mut nm: NopsyModel = serde_yaml::from_str(
        &std::fs::read_to_string(root.join("../../deploy/k8s/base/samples/exaone-3-5-32b.yaml")).unwrap(),
    )
    .unwrap();
    nm.metadata.namespace = Some(ns.clone());
    let models: Api<NopsyModel> = Api::namespaced(client.clone(), &ns);
    models.create(&PostParams::default(), &nm).await.unwrap();
    models
        .patch_status(
            "exaone-3-5-32b",
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({"status": {"phase": "Ready", "readyReplicas": 2}})),
        )
        .await
        .unwrap();

    let deps: Api<Deployment> = Api::namespaced(client.clone(), &ns);
    deps.create(
        &PostParams::default(),
        &serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": "exaone-3-5-32b", "namespace": ns},
            "spec": {
                "replicas": 1,
                "selector": {"matchLabels": {"app": "exaone-3-5-32b"}},
                "template": {
                    "metadata": {"labels": {"app": "exaone-3-5-32b"}},
                    "spec": {"containers": [{"name": "pause", "image": "registry.k8s.io/pause:3.10"}]}
                }
            }
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), &ns);
    pvcs.create(
        &PostParams::default(),
        &serde_json::from_value(serde_json::json!({
            "apiVersion": "v1",
            "kind": "PersistentVolumeClaim",
            "metadata": {"name": "exaone-3-5-32b-compile-cache", "namespace": ns},
            "spec": {"accessModes": ["ReadWriteOnce"], "resources": {"requests": {"storage": "1Gi"}}}
        }))
        .unwrap(),
    )
    .await
    .unwrap();

    let controller = tokio::spawn(nopsy_operator::profile_controller::run(client.clone()));
    let profiles: Api<nopsy_operator::profile::NopsyProfile> = Api::namespaced(client.clone(), &ns);
    wait("profile CRD", || async {
        profiles.list(&ListParams::default()).await.ok().map(|_| ())
    })
    .await;
    let mut profile = nopsy_operator::profile::NopsyProfile::new(
        "session",
        nopsy_operator::profile::NopsyProfileSpec {
            model: "exaone-3-5-32b".into(),
            role: "agg".into(),
            ttl_seconds: 1800,
        },
    );
    profile.metadata.namespace = Some(ns.clone());
    profiles.create(&PostParams::default(), &profile).await.unwrap();

    let pods: Api<k8s_openapi::api::core::v1::Pod> = Api::namespaced(client.clone(), &ns);
    wait("profile pod", || async { pods.get_opt("session-pod").await.unwrap() }).await;
    profiles.delete("session", &DeleteParams::default()).await.unwrap();
    wait("profile pod gone", || async {
        pods.get_opt("session-pod").await.unwrap().is_none().then_some(())
    })
    .await;
    assert!(pvcs.get_opt("exaone-3-5-32b-compile-cache").await.unwrap().is_some());

    controller.abort();
    nsapi.delete(&ns, &DeleteParams::default()).await.unwrap();
}
