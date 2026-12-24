mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::*;
use serde_json::json;

fn chat_body(model: &str) -> serde_json::Value {
    json!({"model": model, "messages": [{"role": "user", "content": "hi"}]})
}

#[tokio::test]
async fn chat_non_stream_proxies_and_sets_headers() {
    let (addr, mock) = spawn_mock().await;
    let app = app(addr);
    let mut body = chat_body("exaone");
    body["temperature"] = json!(0.0);
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), body)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["choices"][0]["message"]["content"], "hello");
    assert!(r.headers.contains_key("x-nopsy-request-id"));
    assert_eq!(r.headers["x-nopsy-resolved-model"], "exaone");
    assert_eq!(r.headers["x-nopsy-backend-pool"], "mock-pool");
    assert_eq!(r.headers["x-nopsy-guardrail-action"], "ALLOW");
    assert_eq!(r.headers["x-nopsy-cache-status"], "MISS");
    assert_eq!(mock.received.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn chat_stream_injects_include_usage_and_relays_sse() {
    let (addr, mock) = spawn_mock().await;
    let app = app(addr);
    let mut body = chat_body("exaone");
    body["stream"] = json!(true);
    body["stream_options"] = json!({"continuous_usage_stats": true});
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), body)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers[header::CONTENT_TYPE], "text/event-stream");
    let text = r.text();
    assert!(text.contains("\"he\"") && text.contains("[DONE]"));
    let sent = mock.received.lock().unwrap()[0].1.clone();
    assert_eq!(sent["stream_options"]["include_usage"], json!(true));
    assert_eq!(
        sent["stream_options"]["continuous_usage_stats"],
        json!(true),
        "기존 필드 보존"
    );
}

#[tokio::test]
async fn embeddings_and_rerank_proxy() {
    let (addr, mock) = spawn_mock().await;
    let app = app(addr);
    let r = send(
        &app,
        post_json("/v1/embeddings", Some(TOKEN), json!({"model":"bge-m3","input":"x"})),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["data"][0]["index"], 0);
    let r = send(
        &app,
        post_json(
            "/v1/rerank",
            Some(TOKEN),
            json!({"model":"bge-reranker","query":"q","documents":["a"],"top_n":1}),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["results"][0]["relevance_score"], 0.9);
    let paths: Vec<_> = mock.received.lock().unwrap().iter().map(|(p, _)| p.clone()).collect();
    assert_eq!(paths, ["/v1/embeddings", "/v1/rerank"]);
}

#[tokio::test]
async fn audio_transcription_forwards_multipart() {
    let (addr, mock) = spawn_mock().await;
    let app = app(addr);
    let boundary = "XBOUNDARY";
    let body = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper\r\n\
         --{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF0000WAVE\r\n\
         --{b}--\r\n",
        b = boundary
    );
    let req = Request::builder()
        .method("POST")
        .uri("/v1/audio/transcriptions")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let r = send(&app, req).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["text"], "hello");
    let got = mock.received.lock().unwrap()[0].1.clone();
    assert_eq!(got["model"], "whisper");
    assert_eq!(got["file"], 12);
}

#[tokio::test]
async fn models_lists_task_and_modalities() {
    let (addr, _m) = spawn_mock().await;
    let app = app(addr);
    let req = Request::builder()
        .uri("/v1/models")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let r = send(&app, req).await;
    assert_eq!(r.status, StatusCode::OK);
    let data = r.json()["data"].clone();
    let vl = data.as_array().unwrap().iter().find(|m| m["id"] == "qwen-vl").unwrap();
    assert_eq!(vl["x_nopsy_task"], "chat");
    assert_eq!(vl["x_nopsy_modalities"], json!(["text", "image"]));
}

#[tokio::test]
async fn wrong_task_endpoint_is_400() {
    let (addr, mock) = spawn_mock().await;
    let app = app(addr);
    for (path, model) in [
        ("/v1/embeddings", "exaone"),
        ("/v1/chat/completions", "bge-m3"),
        ("/v1/rerank", "bge-m3"),
        ("/v1/chat/completions", "whisper"),
    ] {
        let body = json!({"model": model, "input": "x", "query": "q", "documents": ["d"], "messages": []});
        let r = send(&app, post_json(path, Some(TOKEN), body)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{path} {model}");
        assert_eq!(r.json()["error"]["code"], "unsupported_task_or_modality");
    }
    assert!(mock.received.lock().unwrap().is_empty(), "업스트림 미호출");
}

#[tokio::test]
async fn image_requires_image_modality() {
    let (addr, _m) = spawn_mock().await;
    let app = app(addr);
    let body = |model: &str| {
        json!({"model": model, "messages": [{"role":"user","content":[
            {"type":"text","text":"x"},
            {"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="}}]}]})
    };
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), body("exaone"))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(r.json()["error"]["code"], "unsupported_task_or_modality");
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), body("qwen-vl"))).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn auth_and_model_access_errors() {
    let (addr, _m) = spawn_mock().await;
    let app = app(addr);
    let r = send(&app, post_json("/v1/chat/completions", None, chat_body("exaone"))).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(
        &app,
        post_json("/v1/chat/completions", Some("nopsy_vk_test_wrong"), chat_body("exaone")),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(&app, post_json("/v1/chat/completions", Some(TOKEN), chat_body("nope"))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}
