mod support;

use axum::http::{Method, StatusCode};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use nopsy_common::{KeyStore, VirtualKey};
use nopsy_gateway::keystore::StaticKeyStore;
use serde_json::json;
use support::{ADMIN_TOKEN, NS, TestEnv};

const NOW_MS: u64 = 1_798_156_800_000;

fn seed_models_and_empty_keys(env: &TestEnv) -> String {
    env.kube.seed(
        &format!("/api/v1/namespaces/{NS}/configmaps/nopsy-model-catalog"),
        json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": "nopsy-model-catalog", "namespace": NS},
            "data": {"models.yaml": "- name: exaone-3.5-32b\n  task: chat\n  max_model_len: 32768\n- name: bge-m3\n  task: embedding\n  max_model_len: 8192\n"}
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
    env.kube.seed(
        &format!("/api/v1/namespaces/{NS}/secrets/nopsy-gateway-keys"),
        json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {"name": "nopsy-gateway-keys", "namespace": NS},
            "data": {"keys.yaml": B64.encode(b"[]\n")}
        }),
    )
}

fn load_gateway_keystore(env: &TestEnv) -> StaticKeyStore {
    let sec = env
        .kube
        .get_raw(&format!("/api/v1/namespaces/{NS}/secrets/nopsy-gateway-keys"))
        .unwrap();
    let b64 = sec["data"]["keys.yaml"].as_str().unwrap();
    let yaml = String::from_utf8(B64.decode(b64).unwrap()).unwrap();
    let keys: Vec<VirtualKey> = serde_yaml::from_str(&yaml).unwrap();
    StaticKeyStore::new(keys)
}

#[tokio::test]
async fn issue_rotate_patch_delete_roundtrip_with_gateway_keystore_and_audit() {
    let env = TestEnv::new(NOW_MS);
    let rv0 = seed_models_and_empty_keys(&env);

    // 1. 키 발급: 실제 모델 + 가상 모델 허용, 토큰 1회 반환
    let (st, created, _) = env
        .request(
            Method::POST,
            "/api/admin/v1/keys",
            Some(ADMIN_TOKEN),
            Some(&rv0),
            Some(json!({
                "key_id": "vk_team1",
                "tenant_id": "ten_core",
                "allowed_models": ["exaone-3.5-32b", "auto-chat"],
                "rpm_limit": 300,
                "tpm_limit": 100_000,
                "max_concurrent_streams": 16,
                "daily_token_budget": 500_000,
                "guard_policy_id": "kr-strict",
                "semantic_cache_enabled": true
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let tok1 = created["token"].as_str().unwrap().to_string();
    assert!(tok1.starts_with("nopsy_vk_team1_"), "token={tok1}");
    let secret1 = tok1.strip_prefix("nopsy_vk_team1_").unwrap().to_string();
    let rv1 = created["resource_version"].as_str().unwrap().to_string();

    // gateway StaticKeyStore 왕복 인증 확인
    let gw = load_gateway_keystore(&env);
    let authed = gw.authenticate(&tok1).expect("gateway must authenticate issued token");
    assert_eq!(authed.key_id, "vk_team1");
    assert_eq!(authed.tenant_id, "ten_core");
    assert_eq!(authed.rpm_limit, 300);

    // 이후 조회에서는 token·secret·해시가 절대 보이지 않는다
    let (st, _, raw_get) = env.get("/api/admin/v1/keys/vk_team1").await;
    assert_eq!(st, StatusCode::OK);
    assert!(!raw_get.contains(&tok1));
    assert!(!raw_get.contains(&secret1));
    assert!(!raw_get.contains(&authed.secret_sha256));

    // 2. PATCH 한도·모델 수정 (daily_token_budget: 0 → 무제한 None)
    let (st, patched, raw_patch) = env
        .request(
            Method::PATCH,
            "/api/admin/v1/keys/vk_team1",
            Some(ADMIN_TOKEN),
            Some(&rv1),
            Some(json!({
                "rpm_limit": 600,
                "allowed_models": ["bge-m3"],
                "daily_token_budget": 0
            })),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!raw_patch.contains(&secret1));
    assert_eq!(patched["key"]["rpm_limit"], 600);
    assert_eq!(patched["key"]["allowed_models"], json!(["bge-m3"]));
    assert!(patched["key"]["daily_token_budget"].is_null());
    let rv2 = patched["resource_version"].as_str().unwrap().to_string();
    // 시크릿은 그대로 유지되어 기존 토큰이 계속 인증된다
    assert!(load_gateway_keystore(&env).authenticate(&tok1).is_some());

    // 3. 시크릿 회전(rotate): 새 토큰은 통과, 구 토큰은 즉시 무효
    let (st, rotated, _) = env
        .request(
            Method::POST,
            "/api/admin/v1/keys/vk_team1/rotate",
            Some(ADMIN_TOKEN),
            Some(&rv2),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let tok2 = rotated["token"].as_str().unwrap().to_string();
    assert_ne!(tok1, tok2);
    let secret2 = tok2.strip_prefix("nopsy_vk_team1_").unwrap().to_string();
    let rv3 = rotated["resource_version"].as_str().unwrap().to_string();

    let gw2 = load_gateway_keystore(&env);
    assert!(gw2.authenticate(&tok1).is_none());
    let authed2 = gw2.authenticate(&tok2).expect("rotated token must authenticate");

    // 4. 삭제(폐기)
    let (st, deleted, _) = env
        .request(
            Method::DELETE,
            "/api/admin/v1/keys/vk_team1",
            Some(ADMIN_TOKEN),
            Some(&rv3),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(deleted["deleted"], "vk_team1");
    assert!(load_gateway_keystore(&env).authenticate(&tok2).is_none());

    // 5. 감사 로그 검증: 4건 기록, 시크릿·토큰·해시 부재 단언
    let lines = env.audit.lines();
    assert_eq!(lines.len(), 4);
    for line in &lines {
        assert!(!line.contains(&tok1), "audit leaked tok1: {line}");
        assert!(!line.contains(&tok2), "audit leaked tok2: {line}");
        assert!(!line.contains(&secret1), "audit leaked secret1: {line}");
        assert!(!line.contains(&secret2), "audit leaked secret2: {line}");
        assert!(!line.contains(&authed.secret_sha256), "audit leaked hash1: {line}");
        assert!(!line.contains(&authed2.secret_sha256), "audit leaked hash2: {line}");
        let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(parsed["target_kind"], "VirtualKey");
        assert_eq!(parsed["target_name"], "vk_team1");
    }
}

#[tokio::test]
async fn key_mutations_enforce_optimistic_concurrency_and_validate_inputs() {
    let env = TestEnv::new(NOW_MS);
    let rv0 = seed_models_and_empty_keys(&env);

    // 정상 1개 생성
    let (st, created, _) = env
        .request(
            Method::POST,
            "/api/admin/v1/keys",
            Some(ADMIN_TOKEN),
            Some(&rv0),
            Some(json!({
                "key_id": "vk_dup",
                "tenant_id": "ten_a",
                "allowed_models": ["exaone-3.5-32b"],
                "rpm_limit": 10,
                "tpm_limit": 1000,
                "max_concurrent_streams": 2
            })),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED);
    let rv1 = created["resource_version"].as_str().unwrap().to_string();

    // 오래된 resourceVersion(rv0)으로 수정·삭제·생성 시 409 Conflict
    let (st, err, _) = env
        .request(
            Method::PATCH,
            "/api/admin/v1/keys/vk_dup",
            Some(ADMIN_TOKEN),
            Some(&rv0),
            Some(json!({"rpm_limit": 20})),
        )
        .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err["error"]["code"], "conflict");

    // 중복 key_id → 400
    let (st, err, _) = env
        .request(
            Method::POST,
            "/api/admin/v1/keys",
            Some(ADMIN_TOKEN),
            Some(&rv1),
            Some(json!({
                "key_id": "vk_dup",
                "tenant_id": "ten_a",
                "allowed_models": ["exaone-3.5-32b"],
                "rpm_limit": 10,
                "tpm_limit": 1000,
                "max_concurrent_streams": 2
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "validation_failed");

    // 미등록 모델 → 400
    let (st, err, _) = env
        .request(
            Method::POST,
            "/api/admin/v1/keys",
            Some(ADMIN_TOKEN),
            Some(&rv1),
            Some(json!({
                "key_id": "vk_bad_model",
                "tenant_id": "ten_a",
                "allowed_models": ["ghost-model"],
                "rpm_limit": 10,
                "tpm_limit": 1000,
                "max_concurrent_streams": 2
            })),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"]["code"], "validation_failed");

    // 음수 한도 → 400
    for bad_body in [
        json!({"key_id": "vk_neg1", "tenant_id": "t", "rpm_limit": -5, "tpm_limit": 100, "max_concurrent_streams": 1}),
        json!({"key_id": "vk_neg2", "tenant_id": "t", "rpm_limit": 5, "tpm_limit": 0, "max_concurrent_streams": 1}),
        json!({"key_id": "vk_neg3", "tenant_id": "t", "rpm_limit": 5, "tpm_limit": 100, "max_concurrent_streams": -1}),
        json!({"key_id": "vk_neg4", "tenant_id": "t", "rpm_limit": 5, "tpm_limit": 100, "max_concurrent_streams": 1, "daily_token_budget": -10}),
    ] {
        let (st, err, _) = env
            .request(
                Method::POST,
                "/api/admin/v1/keys",
                Some(ADMIN_TOKEN),
                Some(&rv1),
                Some(bad_body),
            )
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(err["error"]["code"], "validation_failed");
    }
}
