mod support;

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use serde_json::{Value, json};
use support::{ADMIN_TOKEN, NS, TestEnv};

#[derive(Clone, Default)]
struct Mock {
    calls: Arc<Mutex<Vec<String>>>,
    stopped: Arc<Mutex<bool>>,
}

async fn record(State(m): State<Mock>, uri: axum::http::Uri) -> StatusCode {
    m.calls.lock().unwrap().push(uri.path().to_string());
    if uri.path() == "/stop_profile" {
        *m.stopped.lock().unwrap() = true;
    }
    StatusCode::OK
}

async fn infer(State(m): State<Mock>, uri: axum::http::Uri, Json(_body): Json<Value>) -> Json<Value> {
    m.calls.lock().unwrap().push(uri.path().to_string());
    Json(json!({"ok": true}))
}

async fn files(State(m): State<Mock>) -> Json<Vec<String>> {
    if *m.stopped.lock().unwrap() {
        Json(vec!["rank_0/session_0/rbln_0.pb".into()])
    } else {
        Json(vec![])
    }
}

async fn download() -> (StatusCode, Bytes) {
    (StatusCode::OK, Bytes::from_static(b"pb-bytes"))
}

async fn start_mock() -> (Mock, u16) {
    let mock = Mock::default();
    let app = Router::new()
        .route("/start_profile", post(record))
        .route("/stop_profile", post(record))
        .route("/v1/chat/completions", post(infer))
        .route("/files", get(files))
        .route("/files/{*file}", get(download))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (mock, port)
}

fn seed_ready(env: &TestEnv, port: u16, replicas: i32) {
    let mut model: Value =
        serde_yaml::from_str(&std::fs::read_to_string("../../deploy/k8s/base/samples/exaone-3-5-32b.yaml").unwrap())
            .unwrap();
    model["spec"]["replicas"] = json!(replicas);
    model["status"] = json!({"phase": "Ready", "readyReplicas": replicas});
    env.kube.seed(
        &format!("/apis/nopsy.ai/v1alpha1/namespaces/{NS}/nopsymodels/exaone-3-5-32b"),
        model,
    );
    env.kube.seed(
        &format!("/apis/nopsy.ai/v1alpha1/namespaces/{NS}/nopsyprofiles/session"),
        json!({
            "apiVersion": "nopsy.ai/v1alpha1",
            "kind": "NopsyProfile",
            "metadata": {"name": "session", "namespace": NS},
            "spec": {"model": "exaone-3-5-32b", "role": "agg", "ttlSeconds": 1800},
            "status": {"phase": "Ready", "mode": "spare", "pod": "session-pod", "vllmPort": port, "filePort": port}
        }),
    );
    env.kube.seed(
        &format!("/api/v1/namespaces/{NS}/pods/session-pod"),
        json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {"name": "session-pod", "namespace": NS},
            "status": {"podIP": "127.0.0.1"}
        }),
    );
}

#[tokio::test]
async fn profile_routes_require_token() {
    let env = TestEnv::new(1);
    let (st, _, _) = env
        .request(axum::http::Method::GET, "/api/admin/v1/profiles", None, None, None)
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn warmup_then_one_capture_then_stream_download() {
    let env = TestEnv::new(1);
    let (mock, port) = start_mock().await;
    seed_ready(&env, port, 2);

    let (st, _, _) = env
        .request(
            axum::http::Method::GET,
            "/api/admin/v1/profiles/session/files",
            Some(ADMIN_TOKEN),
            None,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (st, body, _) = env
        .request(
            axum::http::Method::POST,
            "/api/admin/v1/profiles/session/capture",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"request": {"model": "exaone-3.5-32b", "messages": [{"role": "user", "content": "Seoul is a"}]}})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

    let (st, _, _) = env
        .request(
            axum::http::Method::POST,
            "/api/admin/v1/profiles/session/warmup",
            Some(ADMIN_TOKEN),
            None,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    let (st, body, _) = env
        .request(
            axum::http::Method::POST,
            "/api/admin/v1/profiles/session/capture",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"request": {"model": "exaone-3.5-32b", "messages": [{"role": "user", "content": "Seoul is a"}]}})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["response"]["ok"], true);

    let calls = mock.calls.lock().unwrap().clone();
    let warmups = calls.iter().filter(|c| *c == "/v1/chat/completions").count();
    assert_eq!(warmups, 5, "{calls:?}");
    let start = calls.iter().position(|c| c == "/start_profile").unwrap();
    let stop = calls.iter().position(|c| c == "/stop_profile").unwrap();
    assert!(start < stop);
    assert_eq!(&calls[start + 1..stop], ["/v1/chat/completions"]);

    let (st, files, _) = env
        .request(
            axum::http::Method::GET,
            "/api/admin/v1/profiles/session/files",
            Some(ADMIN_TOKEN),
            None,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(files["files"][0], "rank_0/session_0/rbln_0.pb");

    let (st, _, raw) = env
        .request(
            axum::http::Method::GET,
            "/api/admin/v1/profiles/session/files/rank_0/session_0/rbln_0.pb",
            Some(ADMIN_TOKEN),
            None,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(raw, "pb-bytes");

    let audit = env.audit.lines().join("\n");
    assert!(!audit.contains("Seoul"));
}

#[tokio::test]
async fn last_replica_requires_model_name_confirm() {
    let env = TestEnv::new(1);
    let (_mock, port) = start_mock().await;
    let mut model: Value =
        serde_yaml::from_str(&std::fs::read_to_string("../../deploy/k8s/base/samples/exaone-3-5-32b.yaml").unwrap())
            .unwrap();
    model["spec"]["replicas"] = json!(1);
    model["status"] = json!({"phase": "Ready", "readyReplicas": 1});
    env.kube.seed(
        &format!("/apis/nopsy.ai/v1alpha1/namespaces/{NS}/nopsymodels/exaone-3-5-32b"),
        model,
    );
    let _ = port;
    let (st, body, _) = env
        .request(
            axum::http::Method::POST,
            "/api/admin/v1/profiles",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"model": "exaone-3-5-32b", "role": "agg"})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn ready_model_session_is_stored() {
    let env = TestEnv::new(1);
    let mut model: Value =
        serde_yaml::from_str(&std::fs::read_to_string("../../deploy/k8s/base/samples/exaone-3-5-32b.yaml").unwrap())
            .unwrap();
    model["status"] = json!({"phase": "Ready", "readyReplicas": 2});
    env.kube.seed(
        &format!("/apis/nopsy.ai/v1alpha1/namespaces/{NS}/nopsymodels/exaone-3-5-32b"),
        model,
    );
    let (st, body, _) = env
        .request(
            axum::http::Method::POST,
            "/api/admin/v1/profiles",
            Some(ADMIN_TOKEN),
            None,
            Some(json!({"model": "exaone-3-5-32b", "role": "agg"})),
        )
        .await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "session");
    assert_eq!(body["phase"], "Pending");
    assert!(
        env.kube
            .get_raw(&format!(
                "/apis/nopsy.ai/v1alpha1/namespaces/{NS}/nopsyprofiles/session"
            ))
            .is_some()
    );
}
