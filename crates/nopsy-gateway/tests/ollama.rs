mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::*;
use serde_json::{Value, json};

const PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

fn get(path: &str, token: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().uri(path);
    if let Some(t) = token {
        b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    b.body(Body::empty()).unwrap()
}

fn ndjson(r: &Resp) -> Vec<Value> {
    r.text().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[tokio::test]
async fn chat_non_stream_converts_both_ways() {
    let (addr, mock) = spawn_mock().await;
    let app = app(addr);
    let body = json!({"model":"exaone","stream":false,"messages":[{"role":"user","content":"hi"}],
                      "options":{"num_predict":16}});
    let r = send(&app, post_json("/api/chat", Some(TOKEN), body)).await;
    assert_eq!(r.status, StatusCode::OK);
    let j = r.json();
    assert_eq!(j["message"]["content"], "hello");
    assert_eq!(j["done"], true);
    assert_eq!(j["eval_count"], 2);
    let sent = mock.received.lock().unwrap()[0].1.clone();
    assert_eq!(sent["max_tokens"], 16);
    assert_eq!(sent["stream"], false);
}

#[tokio::test]
async fn chat_defaults_to_ndjson_stream() {
    let (addr, mock) = spawn_mock().await;
    let app = app(addr);
    let r = send(
        &app,
        post_json(
            "/api/chat",
            Some(TOKEN),
            json!({"model":"exaone","messages":[{"role":"user","content":"hi"}]}),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers[header::CONTENT_TYPE], "application/x-ndjson");
    let frames = ndjson(&r);
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0]["message"]["content"], "he");
    assert_eq!(frames[2]["done"], true);
    assert_eq!(frames[2]["prompt_eval_count"], 3);
    let sent = mock.received.lock().unwrap()[0].1.clone();
    assert_eq!(sent["stream_options"]["include_usage"], true);
}

#[tokio::test]
async fn images_are_sent_as_data_uri_image_url() {
    let (addr, mock) = spawn_mock().await;
    let app = app(addr);
    let body =
        json!({"model":"qwen-vl","stream":false,"messages":[{"role":"user","content":"what","images":[PNG_B64]}]});
    let r = send(&app, post_json("/api/chat", Some(TOKEN), body)).await;
    assert_eq!(r.status, StatusCode::OK);
    let sent = mock.received.lock().unwrap()[0].1.clone();
    let url = sent["messages"][0]["content"][1]["image_url"]["url"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(url.starts_with("data:image/png;base64,"));

    // 이미지 비지원 모델은 업스트림 호출 전에 거절 (Ollama 오류 형식)
    let body = json!({"model":"exaone","stream":false,"messages":[{"role":"user","content":"x","images":[PNG_B64]}]});
    let r = send(&app, post_json("/api/chat", Some(TOKEN), body)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.json()["error"].is_string());
    assert_eq!(mock.received.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn generate_and_embed() {
    let (addr, _m) = spawn_mock().await;
    let app = app(addr);
    let r = send(
        &app,
        post_json(
            "/api/generate",
            Some(TOKEN),
            json!({"model":"exaone","prompt":"p","stream":false}),
        ),
    )
    .await;
    assert_eq!(r.json()["response"], "hello");
    let r = send(
        &app,
        post_json("/api/embed", Some(TOKEN), json!({"model":"bge-m3","input":["a"]})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["embeddings"][0], json!([0.1, 0.2]));
}

#[tokio::test]
async fn tags_hide_rerank_and_audio() {
    let (addr, _m) = spawn_mock().await;
    let app = app(addr);
    let r = send(&app, get("/api/tags", Some(TOKEN))).await;
    let names: Vec<String> = r.json()["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap().to_string())
        .collect();
    assert!(names.contains(&"exaone".into()) && names.contains(&"bge-m3".into()));
    assert!(!names.contains(&"bge-reranker".into()) && !names.contains(&"whisper".into()));
}

#[tokio::test]
async fn public_listener_requires_auth_internal_maps_default_key() {
    let (addr, _m) = spawn_mock().await;
    let public = app(addr);
    let r = send(&public, get("/api/tags", None)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.json()["error"].is_string());

    let internal = internal_app(addr);
    let r = send(&internal, get("/api/tags", None)).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = send(
        &internal,
        post_json(
            "/api/generate",
            None,
            json!({"model":"exaone","prompt":"p","stream":false}),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    // 내부 리스너는 Ollama 경로만 제공한다.
    let r = send(&internal, get("/v1/models", None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}
