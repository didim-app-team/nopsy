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

#[tokio::test]
async fn catalog_and_virtual_models_are_hot_reloaded_and_invalid_edits_are_ignored() {
    let (addr, _m) = spawn_mock().await;
    let dir = tempfile::tempdir().unwrap();
    let (models, virtuals) = (dir.path().join("models.yaml"), dir.path().join("virtual_models.yaml"));
    std::fs::write(&models, "- { name: exaone, task: chat, max_model_len: 8192 }\n").unwrap();
    std::fs::write(&virtuals, "virtual_models: []\n").unwrap();

    let catalog = Arc::new(CatalogRouter::new(vec![]));
    catalog.reload_from(&models, Some(&virtuals)).unwrap();
    let reload = {
        let (c, m, v) = (catalog.clone(), models.clone(), virtuals.clone());
        move || {
            let _ = c.reload_from(&m, Some(&v));
        }
    };
    let _w1 = watch_file(&models, reload.clone()).unwrap();
    let _w2 = watch_file(&virtuals, reload).unwrap();

    let eps = vec![(
        "exaone".to_string(),
        vec![nopsy_common::Endpoint {
            id: "e".into(),
            base_url: format!("http://{addr}"),
            pool: "p".into(),
        }],
    )];
    let mut k = key();
    k.allowed_models = vec!["auto".into(), "exaone".into()];
    let state = AppState::new(
        Arc::new(StaticKeyStore::new(vec![k])),
        catalog,
        Arc::new(StaticEndpointRouter::new(eps)),
        Arc::new(AllowAllGuardrail),
    );
    let app = nopsy_gateway::build_router(state);
    let status = |model: &'static str| {
        let app = app.clone();
        async move {
            let body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
            send(&app, post_json("/v1/chat/completions", Some(TOKEN), body))
                .await
                .status
        }
    };
    let wait_for = |model: &'static str, want: StatusCode| {
        let status = &status;
        async move {
            let deadline = Instant::now() + Duration::from_secs(5);
            while status(model).await != want {
                assert!(Instant::now() < deadline, "{model} never became {want}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };

    assert_eq!(status("auto").await, StatusCode::NOT_FOUND);
    tokio::time::sleep(Duration::from_millis(200)).await;
    std::fs::write(
        &virtuals,
        "virtual_models:\n  - { name: auto, task: chat, default_targets: [{ model: exaone }] }\n",
    )
    .unwrap();
    wait_for("auto", StatusCode::OK).await;

    // 존재하지 않는 타깃을 가리키는 잘못된 편집은 거부되고 기존 테이블이 유지된다.
    std::fs::write(
        &virtuals,
        "virtual_models:\n  - { name: auto, task: chat, default_targets: [{ model: ghost }] }\n",
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(status("auto").await, StatusCode::OK);
}
