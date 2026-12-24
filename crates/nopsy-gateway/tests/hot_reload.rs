mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::*;
use nopsy_common::{AllowAllGuardrail, VirtualKey};
use nopsy_gateway::catalog::CatalogRouter;
use nopsy_gateway::endpoints::StaticEndpointRouter;
use nopsy_gateway::keystore::{StaticKeyStore, hash_secret};
use nopsy_gateway::reload::watch_file;
use nopsy_gateway::state::AppState;
use serde_json::json;

fn key_with(secret: &str) -> VirtualKey {
    VirtualKey {
        secret_sha256: hash_secret(secret),
        ..key()
    }
}

#[tokio::test]
async fn keys_file_change_is_applied_without_restart() {
    let (addr, _m) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys.yaml");
    std::fs::write(&path, serde_yaml::to_string(&vec![key_with("s3cret")]).unwrap()).unwrap();

    let keys = Arc::new(StaticKeyStore::new(vec![]));
    keys.reload_from(&path).unwrap();
    let (k, p) = (keys.clone(), path.clone());
    let _w = watch_file(&path, move || {
        let _ = k.reload_from(&p);
    })
    .unwrap();

    let eps = vec![(
        "exaone".to_string(),
        vec![nopsy_common::Endpoint {
            id: "e".into(),
            base_url: format!("http://{addr}"),
            pool: "p".into(),
        }],
    )];
    let state = AppState::new(
        keys,
        Arc::new(CatalogRouter::new(catalog())),
        Arc::new(StaticEndpointRouter::new(eps)),
        Arc::new(AllowAllGuardrail),
    );
    let app = nopsy_gateway::build_router(state);
    let body = json!({"model":"exaone","messages":[{"role":"user","content":"hi"}]});

    let r = send(
        &app,
        post_json("/v1/chat/completions", Some("nopsy_vk_test_s3cret"), body.clone()),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);

    // 시크릿 회전: 기존 토큰은 무효, 새 토큰은 즉시 유효. 그 사이 서비스는 계속 응답한다.
    tokio::time::sleep(Duration::from_millis(200)).await;
    std::fs::write(&path, serde_yaml::to_string(&vec![key_with("rotated")]).unwrap()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let r = send(
            &app,
            post_json("/v1/chat/completions", Some("nopsy_vk_test_rotated"), body.clone()),
        )
        .await;
        if r.status == StatusCode::OK {
            break;
        }
        assert!(Instant::now() < deadline, "reload not applied");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let r = send(
        &app,
        post_json("/v1/chat/completions", Some("nopsy_vk_test_s3cret"), body),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}
