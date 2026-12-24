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
use k8s_openapi::api::resource::v1::ResourceClaimTemplate;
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
    wait("PVC", || async {
        pvcs.get_opt("exaone-3-5-32b-compile-cache").await.unwrap()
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

async fn wait_crd(client: &Client, ns: &str) -> Client {
    let api: Api<NopsyModel> = Api::namespaced(client.clone(), ns);
    wait("CRD established", || async {
        api.list(&ListParams::default()).await.ok().map(|_| ())
    })
    .await;
    client.clone()
}
