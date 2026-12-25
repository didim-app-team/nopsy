mod support;

use axum::http::{Method, StatusCode};
use nopsy_operator::controller::reconcile_once;
use nopsy_operator::crd::{NopsyModel, Phase};
use serde_json::json;
use support::{ADMIN_TOKEN, NS, TestEnv};

const NOW_MS: u64 = 1_798_156_800_000;

fn valid_atom_spec() -> serde_json::Value {
    json!({
        "servedModelName": "exaone-3.5-32b",
        "source": {"hfId": "LGAI-EXAONE/EXAONE-3.5-32B-Instruct", "revision": "abc123"},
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
        "compileCache": {"storageClassName": "rwx", "size": "200Gi"}
    })
}

#[tokio::test]
async fn virtual_models_put_shares_gateway_validation_and_optimistic_concurrency() {
    let env = TestEnv::new(NOW_MS);
    env.kube.seed(
        &format!("/api/v1/namespaces/{NS}/configmaps/nopsy-model-catalog"),
        json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": "nopsy-model-catalog", "namespace": NS},
            "data": {"models.yaml": "- name: exaone-3.5-32b\n  task: chat\n  max_model_len: 32768\n- name: bge-m3\n  task: embedding\n  max_model_len: 8192\n"}
        }),
    );

    // 1. 이종 task 타깃 혼입 → 400 (쓰기 없음)
    let (st, err, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/virtual-models",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({
                "virtual_models": [{
                    "name": "bad-mix",
                    "task": "chat",
                    "default_targets": [{"model": "exaone-3.5-32b"}, {"model": "bge-m3"}]
                }]
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "validation_failed");
    assert!(err["error"]["details"][0].as_str().unwrap().contains("task"));
    assert!(
        env.kube
            .get_raw(&format!("/api/v1/namespaces/{NS}/configmaps/nopsy-routing"))
            .is_none(),
        "검증 실패 시 ConfigMap을 생성·수정하면 안 됨"
    );

    // 2. 카탈로그에 없는 타깃 → 400
    let (st, err, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/virtual-models",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({
                "virtual_models": [{
                    "name": "bad-target",
                    "task": "chat",
                    "default_targets": [{"model": "missing-model"}]
                }]
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(err["error"]["details"][0].as_str().unwrap().contains("unknown"));

    // 3. 정상 가상 모델 저장 → 200 + resourceVersion
    let (st, ok, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/virtual-models",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({
                "virtual_models": [{
                    "name": "auto-chat",
                    "task": "chat",
                    "default_targets": [{"model": "exaone-3.5-32b", "tier": 0, "weight": 100}]
                }]
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let rv1 = ok["resource_version"].as_str().unwrap().to_string();

    // 4. 오래된 If-Match → 409 Conflict
    let (st, err, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/virtual-models",
            Some(ADMIN_TOKEN),
            Some("stale-rv"),
            Some(json!({"virtual_models": []})),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "conflict");

    // 5. 올바른 If-Match → 200
    let (st, ok2, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/virtual-models",
            Some(ADMIN_TOKEN),
            Some(&rv1),
            Some(json!({"virtual_models": []})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_ne!(ok2["resource_version"].as_str().unwrap(), rv1);
}

#[tokio::test]
async fn nopsymodel_crud_validates_with_operator_requires_confirm_never_touches_subresources_and_reconciles() {
    let env = TestEnv::new(NOW_MS);

    // 1. 잘못된 CR (ATOM + vllm, 비거듭제곱 blockSize) → 쓰기 전 400(사유 포함)
    let mut bad_spec = valid_atom_spec();
    bad_spec["engine"]["modelImpl"] = json!("vllm");
    bad_spec["engine"]["blockSize"] = json!(12288);
    let (st, err, _) = env
        .request(
            Method::POST,
            "/api/admin/v1/models",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"name": "exaone", "spec": bad_spec})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "validation_failed");
    assert!(err["error"]["details"].as_array().unwrap().len() >= 2);
    assert!(
        env.kube
            .get_raw(&format!("/apis/nopsy.ai/v1alpha1/namespaces/{NS}/nopsymodels/exaone"))
            .is_none()
    );

    // 2. 잘못된 auto 배치(profile 누락) 및 extraArgs 전용 플래그 중복 → 400
    let mut bad_auto = valid_atom_spec();
    bad_auto["placement"] = json!({"mode": "auto"});
    bad_auto["engine"]["extraArgs"] = json!(["--max-model-len=4096"]);
    let (st, err, _) = env
        .request(
            Method::POST,
            "/api/admin/v1/models",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"name": "exaone-auto", "spec": bad_auto})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "validation_failed");
    assert!(
        err["error"]["details"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d.as_str().unwrap_or_default().contains("extraArgs"))
    );

    // 3. 정상 CR 생성 → 201
    env.kube.clear_calls();
    let (st, created, _) = env
        .request(
            Method::POST,
            "/api/admin/v1/models",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"name": "exaone", "spec": valid_atom_spec()})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let rv1 = created["model"]["resource_version"].as_str().unwrap().to_string();

    // admin이 하위 리소스(Deployment, Job, Service, PVC, ResourceClaimTemplate, catalog)에 쓰기 호출을 하지 않았음을 단언
    for (m, p) in env.kube.calls() {
        if m != "GET" {
            assert!(
                p.contains("/nopsymodels"),
                "admin wrote to non-NopsyModel resource: {m} {p}"
            );
        }
    }

    // 4. operator 조정 루프 진입 확인(PVC·Warm-up Job 생성 및 WarmingUp 상태 전환)
    let client = env.kube.client();
    let raw_cr = env
        .kube
        .get_raw(&format!("/apis/nopsy.ai/v1alpha1/namespaces/{NS}/nopsymodels/exaone"))
        .unwrap();
    let nm: NopsyModel = serde_json::from_value(raw_cr).unwrap();
    reconcile_once(&nm, &client).await.unwrap();

    let (st, got, _) = env.get("/api/admin/v1/models/exaone").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got["model"]["status"]["phase"], "WarmingUp");
    let rv_after_reconcile = got["model"]["resource_version"].as_str().unwrap().to_string();
    assert_eq!(
        Phase::WarmingUp,
        serde_json::from_value(got["model"]["status"]["phase"].clone()).unwrap()
    );

    // 5. 오래된 rv1로 수정 시 409, replicas: 0 수정 시 confirm 없으면 400, confirm 일치 시 200
    let (st, err, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/models/exaone",
            Some(ADMIN_TOKEN),
            Some(&rv1),
            Some(json!({"spec": valid_atom_spec()})),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "conflict");

    let mut zero_spec = valid_atom_spec();
    zero_spec["replicas"] = json!(0);
    let (st, err, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/models/exaone",
            Some(ADMIN_TOKEN),
            Some(&rv_after_reconcile),
            Some(json!({"spec": zero_spec})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "validation_failed");

    let (st, updated, _) = env
        .request(
            Method::PUT,
            "/api/admin/v1/models/exaone",
            Some(ADMIN_TOKEN),
            Some(&rv_after_reconcile),
            Some(json!({"spec": zero_spec, "confirm": "exaone"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated["model"]["spec"]["replicas"], 0);
    let rv2 = updated["model"]["resource_version"].as_str().unwrap().to_string();

    // 6. DELETE 시 confirm 불일치면 400(리소스 유지), confirm 일치 시 200 삭제
    let (st, _, _) = env
        .request(
            Method::DELETE,
            "/api/admin/v1/models/exaone",
            Some(ADMIN_TOKEN),
            Some(&rv2),
            Some(json!({"confirm": "wrong"})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    env.kube.clear_calls();
    let (st, del, _) = env
        .request(
            Method::DELETE,
            "/api/admin/v1/models/exaone",
            Some(ADMIN_TOKEN),
            Some(&rv2),
            Some(json!({"confirm": "exaone"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["deleted"], "exaone");

    for (m, p) in env.kube.calls() {
        if m != "GET" {
            assert!(
                p.contains("/nopsymodels"),
                "admin wrote to non-NopsyModel resource during delete: {m} {p}"
            );
        }
    }
}
