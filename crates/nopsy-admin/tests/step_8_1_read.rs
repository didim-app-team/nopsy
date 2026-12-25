mod support;

use std::time::{Duration, Instant};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use nopsy_admin::auth::{TokenVerifier, hash_secret, watch_token_file};
use nopsy_common::{AllocatedDevice, DeviceStatus, NpuEndpointHealthSnapshot, RoutingState, ServingRole};
use serde_json::json;
use support::{ADMIN_TOKEN, NS, TestEnv};
use tower::ServiceExt;

// 2026-12-25T12:00:00Z = 1_798_199_999_000 근처 정확한 UTC 밀리초 계산:
// 2026-12-25T00:00:00Z = 1_798_156_800_000 ms
const DEC_25_NOON_MS: u64 = 1_798_156_800_000 + 12 * 3_600_000;

#[tokio::test]
async fn auth_rejects_missing_or_wrong_token_and_hot_reloads_valid_digest() {
    let env = TestEnv::new(DEC_25_NOON_MS);

    for path in [
        "/api/admin/v1/usage?from=20261225&to=20261225",
        "/api/admin/v1/keys",
        "/api/admin/v1/endpoints",
        "/api/admin/v1/models",
        "/api/admin/v1/virtual-models",
        "/api/admin/v1/openapi.json",
    ] {
        let (st, v, _) = env.request(Method::GET, path, None, None, None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "missing token on {path}");
        assert_eq!(v["error"]["code"], "unauthorized");

        let (st, v, _) = env.request(Method::GET, path, Some("wrong-token"), None, None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "wrong token on {path}");
        assert_eq!(v["error"]["code"], "unauthorized");
    }

    // 핫 리로드: 잘못된 해시는 거절(기존 유지), 새 해시로 바꾸면 새 토큰만 통과.
    let dir = tempfile::tempdir().unwrap();
    let tf = dir.path().join("token_sha256");
    std::fs::write(&tf, format!("  {}\n", hash_secret("tok-v1"))).unwrap();
    let verifier = std::sync::Arc::new(TokenVerifier::from_file(&tf).unwrap());
    assert!(verifier.verify("tok-v1"));
    assert!(!verifier.verify("tok-v2"));
    let _w = watch_token_file(&tf, verifier.clone()).unwrap();
    std::thread::sleep(Duration::from_millis(150));

    std::fs::write(&tf, "not-a-sha256").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(verifier.verify("tok-v1"), "잘못된 다이제스트는 기존 값을 유지해야 함");

    std::fs::write(&tf, hash_secret("tok-v2")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !verifier.verify("tok-v2") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(verifier.verify("tok-v2"));
    assert!(!verifier.verify("tok-v1"));
}

#[tokio::test]
async fn spa_serves_index_fallback_and_blocks_traversal_without_auth() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<html>console</html>").unwrap();
    let env = TestEnv::with_static(DEC_25_NOON_MS, Some(dir.path().to_path_buf()));

    let r = env
        .app
        .clone()
        .oneshot(Request::get("/keys").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    let r = env
        .app
        .clone()
        .oneshot(Request::get("/../../etc/passwd").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn keys_never_expose_secret_hash_and_include_today_budget_and_inflight() {
    let env = TestEnv::new(DEC_25_NOON_MS);
    let secret_raw = "supersecretvalue";
    let secret_hash = hash_secret(secret_raw);
    let keys_yaml = format!(
        "- key_id: vk_alpha\n  tenant_id: ten_a\n  secret_sha256: {secret_hash}\n  allowed_models: [exaone-3.5-32b]\n  rpm_limit: 600\n  tpm_limit: 200000\n  max_concurrent_streams: 32\n  daily_token_budget: 1000\n  guard_policy_id: kr-strict\n  semantic_cache_enabled: true\n\
         - key_id: vk_unlimited\n  tenant_id: ten_b\n  secret_sha256: {secret_hash}\n  allowed_models: []\n  rpm_limit: 60\n  tpm_limit: 10000\n  max_concurrent_streams: 4\n"
    );
    env.kube.seed(
        &format!("/api/v1/namespaces/{NS}/secrets/nopsy-gateway-keys"),
        json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {"name": "nopsy-gateway-keys", "namespace": NS},
            "data": {"keys.yaml": B64.encode(keys_yaml.as_bytes())}
        }),
    );

    // 당일(20261225) 사용량과 전일(20261224) 사용량 — 당일만 today_tokens에 합산.
    env.valkey.set_usage(
        "ten_a",
        "vk_alpha",
        "20261225",
        &[
            ("exaone-3.5-32b:requests", 5),
            ("exaone-3.5-32b:prompt_tokens", 200),
            ("exaone-3.5-32b:completion_tokens", 50),
            ("exaone-3.5-32b:cache_hits", 2),
            ("qwen2.5:7b:prompt_tokens", 100),
            ("qwen2.5:7b:completion_tokens", 50),
        ],
    );
    env.valkey.set_usage(
        "ten_a",
        "vk_alpha",
        "20261224",
        &[("exaone-3.5-32b:prompt_tokens", 9999)],
    );
    // 활성 리스 2개 + 만료 리스 1개
    env.valkey
        .add_inflight("ten_a", "vk_alpha", "req-expired", DEC_25_NOON_MS);
    env.valkey
        .add_inflight("ten_a", "vk_alpha", "req-live-1", DEC_25_NOON_MS + 10_000);
    env.valkey
        .add_inflight("ten_a", "vk_alpha", "req-live-2", DEC_25_NOON_MS + 60_000);

    let (st, v, raw) = env.get("/api/admin/v1/keys").await;
    assert_eq!(st, StatusCode::OK);
    assert!(!raw.contains(&secret_hash), "해시 유출 금지: {raw}");
    assert!(!raw.contains(secret_raw), "원문 유출 금지: {raw}");
    assert!(!raw.contains("secret_sha256"), "필드명 자체 부재 단언: {raw}");
    assert_eq!(v["resource_version"], "1");

    let keys = v["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2);
    let alpha = keys.iter().find(|k| k["key_id"] == "vk_alpha").unwrap();
    assert_eq!(alpha["today_tokens"], 400);
    assert_eq!(alpha["today_requests"], 5);
    assert_eq!(alpha["today_cache_hits"], 2);
    assert_eq!(alpha["budget_used_ratio"], 0.4);
    assert_eq!(alpha["inflight"], 2);

    let unlim = keys.iter().find(|k| k["key_id"] == "vk_unlimited").unwrap();
    assert!(unlim["budget_used_ratio"].is_null());

    // 단건 조회 & 미존재 404
    let (st, detail, raw_detail) = env.get("/api/admin/v1/keys/vk_alpha").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["key"]["key_id"], "vk_alpha");
    assert!(!raw_detail.contains("secret_sha256"));

    let (st, err, _) = env.get("/api/admin/v1/keys/vk_missing").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(err["error"]["code"], "not_found");
}

#[tokio::test]
async fn usage_validates_date_range_and_aggregates_by_day_key_and_model() {
    let env = TestEnv::new(DEC_25_NOON_MS);
    env.valkey.set_usage(
        "ten_a",
        "vk_1",
        "20261224",
        &[
            ("exaone-3.5-32b:requests", 10),
            ("exaone-3.5-32b:prompt_tokens", 100),
            ("exaone-3.5-32b:completion_tokens", 40),
            ("exaone-3.5-32b:cache_hits", 3),
            ("qwen2.5:7b:requests", 2),
            ("qwen2.5:7b:prompt_tokens", 30),
            ("qwen2.5:7b:completion_tokens", 10),
        ],
    );
    env.valkey.set_usage(
        "ten_a",
        "vk_2",
        "20261225",
        &[
            ("exaone-3.5-32b:requests", 4),
            ("exaone-3.5-32b:prompt_tokens", 50),
            ("exaone-3.5-32b:completion_tokens", 20),
            ("exaone-3.5-32b:cache_hits", 1),
        ],
    );
    env.valkey.set_usage(
        "ten_b",
        "vk_9",
        "20261225",
        &[
            ("bge-m3:requests", 7),
            ("bge-m3:prompt_tokens", 700),
            ("bge-m3:completion_tokens", 0),
        ],
    );

    // 잘못된 날짜·역전 범위·35일 초과(>35d = 36일: 20261120..=20261225) 거절
    for bad in [
        "/api/admin/v1/usage?from=20260230&to=20260301",
        "/api/admin/v1/usage?from=bad&to=20261225",
        "/api/admin/v1/usage?from=20261225&to=20261224",
        "/api/admin/v1/usage?from=20261120&to=20261225",
    ] {
        let (st, _, _) = env.get(bad).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {bad}");
    }

    // 정확히 35일 범위(20261121..=20261225: 10 + 25 = 35일)는 허용
    let (st, ok35, _) = env.get("/api/admin/v1/usage?from=20261121&to=20261225").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ok35["totals"]["requests"], 23);
    assert_eq!(ok35["totals"]["total_tokens"], 950);

    // 모델별 집계(콜론 포함 모델명 qwen2.5:7b 보존 확인) + 테넌트 필터
    let (st, by_model, _) = env
        .get("/api/admin/v1/usage?from=20261224&to=20261225&tenant_id=ten_a&group_by=model")
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(by_model["totals"]["total_tokens"], 250);
    let buckets = by_model["buckets"].as_array().unwrap();
    assert_eq!(buckets.len(), 2);
    assert_eq!(buckets[0]["group"], "exaone-3.5-32b");
    assert_eq!(buckets[0]["total_tokens"], 210);
    assert_eq!(buckets[0]["cache_hits"], 4);
    assert_eq!(buckets[1]["group"], "qwen2.5:7b");
    assert_eq!(buckets[1]["total_tokens"], 40);

    // 키별 집계 + 모델 필터
    let (st, by_key, _) = env
        .get("/api/admin/v1/usage?from=20261224&to=20261225&model=exaone-3.5-32b&group_by=key")
        .await;
    assert_eq!(st, StatusCode::OK);
    let kb = by_key["buckets"].as_array().unwrap();
    assert_eq!(kb.len(), 2);
    assert_eq!(kb[0]["group"], "vk_1");
    assert_eq!(kb[0]["total_tokens"], 140);
    assert_eq!(kb[1]["group"], "vk_2");
    assert_eq!(kb[1]["total_tokens"], 70);
}

#[tokio::test]
async fn endpoints_models_virtual_models_and_openapi_work_against_mock_kube() {
    let env = TestEnv::new(DEC_25_NOON_MS);

    // 엔드포인트: 정상 1개 + 20초 지연(DEGRADED) 1개
    let mk_snap = |id: &str, updated_at: u64| NpuEndpointHealthSnapshot {
        endpoint_id: id.into(),
        node_name: "npu-node-1".into(),
        pod_name: format!("pod-{id}"),
        model_name: "exaone-3.5-32b".into(),
        serving_role: ServingRole::Agg,
        backend_endpoint: "http://10.0.0.1:8000".into(),
        npu_product: "RBLN-CA25".into(),
        model_impl: "transformers".into(),
        allocated_devices: vec![AllocatedDevice {
            name: "rbln0".into(),
            uuid: "uuid-0".into(),
            status: DeviceStatus::Busy,
            rbln_npu_health: Some(0),
            p_state: Some("P2".into()),
            temperature_c: 58.0,
            power_watt: 120.0,
            memory_used_bytes: 10,
            memory_total_bytes: 20,
            utilization_pct: 75.0,
            last_fault_event: None,
        }],
        vllm_queue_waiting: 1,
        vllm_kv_cache_usage_pct: 40.0,
        routing_state: RoutingState::Healthy,
        weight_multiplier: 1.0,
        updated_at_unix_ms: updated_at,
    };
    env.valkey.set_snapshots(vec![
        mk_snap("ep-fresh", DEC_25_NOON_MS - 3_000),
        mk_snap("ep-stale", DEC_25_NOON_MS - 20_000),
    ]);

    let (st, ep_res, _) = env.get("/api/admin/v1/endpoints").await;
    assert_eq!(st, StatusCode::OK);
    let eps = ep_res["endpoints"].as_array().unwrap();
    assert_eq!(eps.len(), 2);
    assert_eq!(eps[0]["endpoint_id"], "ep-fresh");
    assert_eq!(eps[0]["routing_state"], "HEALTHY");
    assert_eq!(eps[1]["endpoint_id"], "ep-stale");
    assert_eq!(eps[1]["routing_state"], "DEGRADED");

    // NopsyModel CR + 카탈로그 + 가상 모델 시드
    env.kube.seed(
        &format!("/apis/nopsy.ai/v1alpha1/namespaces/{NS}/nopsymodels/exaone"),
        json!({
            "apiVersion": "nopsy.ai/v1alpha1",
            "kind": "NopsyModel",
            "metadata": {"name": "exaone", "namespace": NS},
            "spec": {
                "servedModelName": "exaone-3.5-32b",
                "source": {"hfId": "LGAI-EXAONE/EXAONE-3.5-32B-Instruct"},
                "task": "chat",
                "modalities": ["text"],
                "image": "repo.rebellions.ai/rebellions/rbln-serve:0.12.1",
                "npu": {"product": "RBLN-CA25", "devicesPerReplica": 8, "samePcieRoot": true},
                "replicas": 2,
                "engine": {
                    "modelImpl": "transformers",
                    "maxModelLen": 32768,
                    "blockSize": 16384,
                    "maxNumBatchedTokens": 512,
                    "maxNumSeqs": 4,
                    "kvCache": {"prefixCaching": true, "subBlockSize": 512}
                },
                "compileCache": {"size": "200Gi"}
            },
            "status": {
                "phase": "Ready",
                "readyReplicas": 2,
                "conditions": [{"type": "Ready", "status": "True"}]
            }
        }),
    );
    env.kube.seed(
        &format!("/api/v1/namespaces/{NS}/configmaps/nopsy-model-catalog"),
        json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": "nopsy-model-catalog", "namespace": NS},
            "data": {"models.yaml": "- name: exaone-3.5-32b\n  task: chat\n  max_model_len: 32768\n"}
        }),
    );
    env.kube.seed(
        &format!("/api/v1/namespaces/{NS}/configmaps/nopsy-routing"),
        json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": "nopsy-routing", "namespace": NS},
            "data": {"virtual_models.yaml": "virtual_models:\n  - name: auto-chat\n    task: chat\n    default_targets:\n      - model: exaone-3.5-32b\n"}
        }),
    );

    let (st, models_res, _) = env.get("/api/admin/v1/models").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(models_res["models"][0]["name"], "exaone");
    assert_eq!(models_res["models"][0]["status"]["phase"], "Ready");
    assert_eq!(models_res["models"][0]["in_catalog"], true);
    assert_eq!(models_res["catalog"][0]["name"], "exaone-3.5-32b");

    let (st, vm_res, _) = env.get("/api/admin/v1/virtual-models").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(vm_res["virtual_models"][0]["name"], "auto-chat");
    assert!(vm_res["resource_version"].is_string());

    let (st, oa, _) = env
        .request(Method::GET, "/api/admin/v1/openapi.json", Some(ADMIN_TOKEN), None, None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(oa["paths"]["/api/admin/v1/usage"].is_object());
    assert!(oa["paths"]["/api/admin/v1/keys"].is_object());
    assert!(oa["paths"]["/api/admin/v1/models"].is_object());
}
