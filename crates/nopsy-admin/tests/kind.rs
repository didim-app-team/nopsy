//! 실제 API 서버(kind) 통합 테스트: admin 키 발급 → K8s Secret 갱신 → Pod 마운트 볼륨 동기화 → gateway `StaticKeyStore` 반영 확인.
//!
//! ```text
//! NOPSY_TEST_KUBE_CONTEXT=kind-nopsy-test cargo test -p nopsy-admin --test kind -- --include-ignored
//! ```

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Pod, Secret, ServiceAccount};
use kube::api::{DeleteParams, PostParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::{Api, Client, Config};
use nopsy_admin::{
    audit::MemoryAudit,
    auth::{TokenVerifier, hash_secret},
    build_router,
    kube_store::KubeStore,
    state::{AdminState, system_clock},
    valkey::FakeValkey,
};
use nopsy_common::{KeyStore, VirtualKey};
use nopsy_gateway::keystore::StaticKeyStore;
use serde_json::{Value, json};
use tower::ServiceExt;

#[tokio::test]
#[ignore = "needs a kind cluster (NOPSY_TEST_KUBE_CONTEXT)"]
async fn issued_key_propagates_through_secret_volume_to_gateway_keystore() {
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
    let ns = format!("nopsy-admin-it-{}", std::process::id());
    let ns_api: Api<Namespace> = Api::all(client.clone());
    ns_api
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({"metadata": {"name": ns}})).unwrap(),
        )
        .await
        .unwrap();

    let cm_api: Api<ConfigMap> = Api::namespaced(client.clone(), &ns);
    cm_api
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({
                "metadata": {"name": "nopsy-model-catalog", "namespace": ns},
                "data": {"models.yaml": "- name: exaone-3.5-32b\n  task: chat\n  max_model_len: 32768\n"}
            }))
            .unwrap(),
        )
        .await
        .unwrap();

    let sec_api: Api<Secret> = Api::namespaced(client.clone(), &ns);
    sec_api
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({
                "metadata": {"name": "nopsy-gateway-keys", "namespace": ns},
                "stringData": {"keys.yaml": "[]\n"}
            }))
            .unwrap(),
        )
        .await
        .unwrap();

    // Secret 볼륨을 마운트한 Pod가 주기적으로 /etc/nopsy/keys/keys.yaml을 종료 메시지/상태 대신 annotation/stdout에 노출하지 않고,
    // 실제 kubelet 볼륨 투영 동기화를 확인하기 위해 1초마다 keys.yaml에 vk_kind가 나타나면 성공(exit 0)하는 Pod를 띄운다.
    let sa_api: Api<ServiceAccount> = Api::namespaced(client.clone(), &ns);
    for _ in 0..30 {
        if sa_api.get_opt("default").await.unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let pod_api: Api<Pod> = Api::namespaced(client.clone(), &ns);
    pod_api
        .create(
            &PostParams::default(),
            &serde_json::from_value(json!({
                "metadata": {"name": "keys-watcher", "namespace": ns},
                "spec": {
                    "restartPolicy": "Never",
                    "containers": [{
                        "name": "watch",
                        "image": "busybox:1.36",
                        "command": ["sh", "-c", "for i in $(seq 1 120); do if grep -q vk_kind /etc/nopsy/keys/keys.yaml; then cat /etc/nopsy/keys/keys.yaml > /dev/termination-log && exit 0; fi; sleep 1; done; echo timeout > /dev/termination-log; exit 1"],
                        "volumeMounts": [{"name": "keys", "mountPath": "/etc/nopsy/keys", "readOnly": true}]
                    }],
                    "volumes": [{"name": "keys", "secret": {"secretName": "nopsy-gateway-keys"}}]
                }
            }))
            .unwrap(),
        )
        .await
        .unwrap();

    let admin_token = "kind_admin_tok";
    let state = AdminState {
        auth: Arc::new(TokenVerifier::from_digest(&hash_secret(admin_token)).unwrap()),
        valkey: Arc::new(FakeValkey::default()),
        kube: KubeStore::new(
            client.clone(),
            &ns,
            "nopsy-gateway-keys",
            "nopsy-routing",
            "nopsy-model-catalog",
            "nopsy-placement-specs",
        ),
        monitoring: nopsy_admin::monitoring::MonitoringHub::new(
            Arc::new(nopsy_admin::monitoring::FakeScraper::default()),
            5,
            1800,
            500,
        ),
        audit: Arc::new(MemoryAudit::default()),
        clock: system_clock(),
        static_dir: None,
        gateway_config_file: None,
    };
    let app = build_router(state);

    // Pod가 실제로 Running 상태에 진입한 뒤 키를 발급해 kubelet Secret 볼륨 동기화를 검증한다.
    let run_deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let p = pod_api.get("keys-watcher").await.unwrap();
        let phase = p.status.as_ref().and_then(|s| s.phase.as_deref());
        if phase == Some("Running") {
            break;
        }
        assert!(
            Instant::now() < run_deadline,
            "timeout waiting for keys-watcher Running: {phase:?}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/admin/v1/keys")
        .header("authorization", format!("Bearer {admin_token}"))
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&json!({
                "key_id": "vk_kind",
                "tenant_id": "ten_kind",
                "allowed_models": ["exaone-3.5-32b"],
                "rpm_limit": 60,
                "tpm_limit": 10000,
                "max_concurrent_streams": 4
            }))
            .unwrap(),
        ))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body_bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&body_bytes).unwrap();
    let issued_token = body["token"].as_str().unwrap().to_string();

    // Pod의 볼륨 동기화 완료(Succeeded) 대기 및 투영된 keys.yaml로 StaticKeyStore 인증 검증
    let deadline = Instant::now() + Duration::from_secs(130);
    let projected_yaml = loop {
        let p = pod_api.get("keys-watcher").await.unwrap();
        let phase = p.status.as_ref().and_then(|s| s.phase.as_deref());
        if phase == Some("Succeeded") {
            let msg = p
                .status
                .as_ref()
                .and_then(|s| s.container_statuses.as_ref())
                .and_then(|cs| cs.first())
                .and_then(|c| c.state.as_ref())
                .and_then(|st| st.terminated.as_ref())
                .and_then(|t| t.message.clone())
                .unwrap_or_default();
            break msg;
        }
        assert_ne!(
            phase,
            Some("Failed"),
            "keys-watcher pod timed out waiting for Secret sync"
        );
        assert!(Instant::now() < deadline, "timeout waiting for keys-watcher pod");
        tokio::time::sleep(Duration::from_secs(1)).await;
    };

    let keys: Vec<VirtualKey> = serde_yaml::from_str(&projected_yaml).unwrap();
    let store = StaticKeyStore::new(keys);
    assert!(store.authenticate(&issued_token).is_some());

    let _ = ns_api.delete(&ns, &DeleteParams::default()).await;
}
