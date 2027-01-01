#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Multipart, State};
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use http_body_util::BodyExt;
use nopsy_common::{AllowAllGuardrail, Endpoint, ModelSpec, VirtualKey};
use nopsy_gateway::catalog::CatalogRouter;
use nopsy_gateway::endpoints::StaticEndpointRouter;
use nopsy_gateway::keystore::{StaticKeyStore, hash_secret};
use nopsy_gateway::state::AppState;
use serde_json::{Value, json};
use tower::ServiceExt;

pub const TOKEN: &str = "nopsy_vk_test_s3cret";

/// 업스트림 vllm-rbln 모사 서버. 수신한 (경로, 본문)을 기록한다.
#[derive(Clone, Default)]
pub struct MockVllm {
    pub received: Arc<Mutex<Vec<(String, Value)>>>,
}

pub async fn spawn_mock() -> (SocketAddr, MockVllm) {
    let mock = MockVllm::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .route("/v1/embeddings", post(simple))
        .route("/v1/rerank", post(simple))
        .route("/v1/audio/transcriptions", post(audio))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, mock)
}

async fn chat(State(m): State<MockVllm>, Json(body): Json<Value>) -> Response {
    m.received
        .lock()
        .unwrap()
        .push(("/v1/chat/completions".into(), body.clone()));
    if body["stream"] == json!(true) {
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"he\"}}]}\n\n\
                   data: {\"choices\":[{\"delta\":{\"content\":\"llo\"},\"finish_reason\":\"stop\"}]}\n\n\
                   data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n\
                   data: [DONE]\n\n";
        return ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response();
    }
    Json(
        json!({"choices":[{"message":{"role":"assistant","content":"hello"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":3,"completion_tokens":2}}),
    )
    .into_response()
}

async fn simple(State(m): State<MockVllm>, req: Request<Body>) -> Response {
    let path = req.uri().path().to_string();
    let bytes = req.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    m.received.lock().unwrap().push((path.clone(), body));
    if path == "/v1/embeddings" {
        Json(json!({"data":[{"embedding":[0.1,0.2],"index":0}],"usage":{"prompt_tokens":4}})).into_response()
    } else {
        Json(json!({"results":[{"index":0,"relevance_score":0.9}]})).into_response()
    }
}

async fn audio(State(m): State<MockVllm>, mut mp: Multipart) -> Response {
    let mut fields = serde_json::Map::new();
    while let Some(f) = mp.next_field().await.unwrap() {
        let name = f.name().unwrap().to_string();
        let data = f.bytes().await.unwrap();
        let v = if name == "file" {
            json!(data.len())
        } else {
            json!(String::from_utf8_lossy(&data))
        };
        fields.insert(name, v);
    }
    m.received
        .lock()
        .unwrap()
        .push(("/v1/audio/transcriptions".into(), Value::Object(fields)));
    Json(json!({"text":"hello"})).into_response()
}

pub fn catalog() -> Vec<ModelSpec> {
    let y = r#"
- { name: exaone, task: chat, max_model_len: 32768 }
- { name: qwen-vl, task: chat, modalities: [text, image], max_model_len: 32768 }
- { name: bge-m3, task: embedding, max_model_len: 8192 }
- { name: bge-reranker, task: rerank, max_model_len: 8192 }
- { name: whisper, task: audio_transcription, modalities: [audio], max_model_len: 448 }
"#;
    serde_yaml::from_str(y).unwrap()
}

pub fn key() -> VirtualKey {
    VirtualKey {
        key_id: "vk_test".into(),
        tenant_id: "ten".into(),
        secret_sha256: hash_secret("s3cret"),
        allowed_models: vec![
            "exaone".into(),
            "qwen-vl".into(),
            "bge-m3".into(),
            "bge-reranker".into(),
            "whisper".into(),
        ],
        rpm_limit: 100,
        tpm_limit: 100_000,
        max_concurrent_streams: 8,
        daily_token_budget: None,
        guard_policy_id: None,
        semantic_cache_enabled: false,
        vault_roundtrip: true,
    }
}

pub fn state(addr: SocketAddr) -> AppState {
    state_with_key(addr, key())
}

pub fn state_with_key(addr: SocketAddr, key: VirtualKey) -> AppState {
    let specs = catalog();
    let eps: Vec<(String, Vec<Endpoint>)> = specs
        .iter()
        .map(|s| {
            (
                s.name.clone(),
                vec![Endpoint {
                    id: "ep-0".into(),
                    base_url: format!("http://{addr}"),
                    pool: "mock-pool".into(),
                }],
            )
        })
        .collect();
    AppState::new(
        Arc::new(StaticKeyStore::new(vec![key])),
        Arc::new(CatalogRouter::new(specs)),
        Arc::new(StaticEndpointRouter::new(eps)),
        Arc::new(AllowAllGuardrail),
    )
}

pub fn app(addr: SocketAddr) -> Router {
    nopsy_gateway::build_router(state(addr))
}

/// 무인증 내부 Ollama 리스너 (기본 키 `vk_test`).
pub fn internal_app(addr: SocketAddr) -> Router {
    nopsy_gateway::build_internal_ollama_router(state(addr).with_default_key("vk_test"))
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
    pub fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }
}

pub async fn send(app: &Router, req: Request<Body>) -> Resp {
    let r = app.clone().oneshot(req).await.unwrap();
    let (parts, body) = r.into_parts();
    Resp {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.unwrap().to_bytes().to_vec(),
    }
}

pub fn post_json(path: &str, token: Option<&str>, body: Value) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    b.body(Body::from(body.to_string())).unwrap()
}
