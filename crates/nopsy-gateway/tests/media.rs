//! M3.3 멀티모달 미디어·SSRF·오디오 검증 통합 테스트.

mod common;

use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use common::*;
use nopsy_gateway::media::MediaError;
use nopsy_gateway::media::MediaPolicy;
use nopsy_gateway::media::ssrf::{HttpsFetcher, ImageFetcher, Resolve};
use serde_json::{Value, json};

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut v = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
    ];
    v.extend(w.to_be_bytes());
    v.extend(h.to_be_bytes());
    v.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    v
}

fn data_uri(bytes: &[u8]) -> String {
    format!("data:image/png;base64,{}", STANDARD.encode(bytes))
}

fn vlm(urls: &[String]) -> Value {
    let mut parts = vec![json!({"type":"text","text":"설명"})];
    parts.extend(urls.iter().map(|u| json!({"type":"image_url","image_url":{"url":u}})));
    json!({"model":"qwen-vl","messages":[{"role":"user","content":parts}]})
}

async fn call(app: &axum::Router, body: Value) -> Resp {
    send(app, post_json("/v1/chat/completions", Some(TOKEN), body)).await
}

#[tokio::test]
async fn inline_png_passes_and_is_forwarded_unchanged() {
    let (addr, mock) = spawn_mock().await;
    let app = nopsy_gateway::build_router(state(addr));
    let uri = data_uri(&png(640, 480));
    let r = call(&app, vlm(std::slice::from_ref(&uri))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let sent = mock.received.lock().unwrap()[0].1.clone();
    assert_eq!(sent["messages"][0]["content"][1]["image_url"]["url"], uri);
}

#[tokio::test]
async fn resolution_count_size_and_type_limits_return_400_before_upstream() {
    let (addr, mock) = spawn_mock().await;
    let app = nopsy_gateway::build_router(state(addr));
    let cases = [
        (vlm(&[data_uri(&png(3000, 3000))]), "image_resolution_too_large"),
        (vlm(&vec![data_uri(&png(8, 8)); 5]), "too_many_images"),
        (
            vlm(&["data:image/gif;base64,R0lGODlh".to_string()]),
            "unsupported_image_type",
        ),
        (vlm(&[data_uri(b"not an image at all")]), "unsupported_image_type"),
    ];
    for (body, code) in cases {
        let r = call(&app, body).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{code}: {}", r.text());
        assert_eq!(r.json()["error"]["code"], code);
    }
    let mut huge = png(8, 8);
    huge.extend(vec![0u8; 11 * 1024 * 1024]);
    let r = call(&app, vlm(&[data_uri(&huge)])).await;
    assert_eq!(r.json()["error"]["code"], "image_too_large");
    assert!(mock.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn model_level_mm_limits_override_defaults() {
    let (addr, _) = spawn_mock().await;
    let mut st = state(addr);
    let specs: Vec<nopsy_common::ModelSpec> = serde_yaml::from_str(
        "- { name: qwen-vl, task: chat, modalities: [text, image], max_model_len: 32768, mm_limits: { max_images: 1, max_image_bytes: 1048576, max_pixels: 10000 } }",
    )
    .unwrap();
    st.models = Arc::new(nopsy_gateway::catalog::CatalogRouter::new(specs));
    let app = nopsy_gateway::build_router(st);
    let r = call(&app, vlm(&[data_uri(&png(200, 200))])).await;
    assert_eq!(
        r.json()["error"]["code"],
        "image_resolution_too_large",
        "200x200 > 10000px"
    );
    let r = call(&app, vlm(&[data_uri(&png(50, 50)), data_uri(&png(50, 50))])).await;
    assert_eq!(r.json()["error"]["code"], "too_many_images");
    let r = call(&app, vlm(&[data_uri(&png(50, 50))])).await;
    assert_eq!(r.status, StatusCode::OK);
}

struct FakeResolver(Vec<IpAddr>);
#[async_trait]
impl Resolve for FakeResolver {
    async fn lookup(&self, _: &str, _: u16) -> io::Result<Vec<IpAddr>> {
        Ok(self.0.clone())
    }
}

#[derive(Default)]
struct FakeFetcher(Mutex<Vec<String>>);
#[async_trait]
impl ImageFetcher for FakeFetcher {
    async fn fetch(&self, url: &reqwest::Url, _: u64) -> Result<Vec<u8>, MediaError> {
        self.0.lock().unwrap().push(url.to_string());
        Ok(png(32, 32))
    }
}

#[tokio::test]
async fn ssrf_non_allowlisted_scheme_and_metadata_targets_are_forbidden() {
    let (addr, mock) = spawn_mock().await;
    let fetcher = Arc::new(FakeFetcher::default());
    let policy = MediaPolicy {
        allowed_image_hosts: vec!["img.example.com".into()],
        fetcher: fetcher.clone(),
    };
    let app = nopsy_gateway::build_router(state(addr).with_media(policy));
    for url in [
        "https://evil.example.org/a.png",
        "http://img.example.com/a.png",
        "https://169.254.169.254/latest/meta-data/",
        "https://localhost/a.png",
        "file:///etc/passwd",
    ] {
        let r = call(&app, vlm(&[url.to_string()])).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{url}: {}", r.text());
        assert_eq!(r.json()["error"]["code"], "image_host_not_allowed");
    }
    assert!(fetcher.0.lock().unwrap().is_empty());
    assert!(mock.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn dns_rebinding_to_private_or_metadata_ip_is_blocked() {
    let (addr, mock) = spawn_mock().await;
    for ips in [
        vec!["10.0.0.7"],
        vec!["169.254.169.254"],
        vec!["127.0.0.1"],
        vec!["93.184.216.34", "192.168.1.9"],
    ] {
        let resolver = FakeResolver(ips.iter().map(|s| s.parse().unwrap()).collect());
        let policy = MediaPolicy {
            allowed_image_hosts: vec!["img.example.com".into()],
            fetcher: Arc::new(HttpsFetcher::new(Arc::new(resolver))),
        };
        let app = nopsy_gateway::build_router(state(addr).with_media(policy));
        let r = call(&app, vlm(&["https://img.example.com/a.png".to_string()])).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{ips:?}");
        assert_eq!(r.json()["error"]["code"], "image_address_blocked");
    }
    assert!(
        mock.received.lock().unwrap().is_empty(),
        "업스트림은 외부 URL을 절대 받지 않는다"
    );
}

#[tokio::test]
async fn allowed_remote_image_is_downloaded_and_forwarded_as_data_uri() {
    let (addr, mock) = spawn_mock().await;
    let fetcher = Arc::new(FakeFetcher::default());
    let policy = MediaPolicy {
        allowed_image_hosts: vec!["img.example.com".into()],
        fetcher: fetcher.clone(),
    };
    let app = nopsy_gateway::build_router(state(addr).with_media(policy));
    let r = call(&app, vlm(&["https://img.example.com/cat.png".to_string()])).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(
        fetcher.0.lock().unwrap().as_slice(),
        ["https://img.example.com/cat.png"]
    );
    let sent = mock.received.lock().unwrap()[0].1.clone();
    let url = sent["messages"][0]["content"][1]["image_url"]["url"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(url.starts_with("data:image/png;base64,"), "{url}");
    assert!(!sent.to_string().contains("img.example.com"));
}

#[tokio::test]
async fn ollama_images_go_through_the_same_validation() {
    let (addr, _) = spawn_mock().await;
    let app = nopsy_gateway::build_router(state(addr));
    let big = STANDARD.encode(png(4000, 4000));
    let body = json!({"model":"qwen-vl","stream":false,"messages":[{"role":"user","content":"x","images":[big]}]});
    let r = send(&app, post_json("/api/chat", Some(TOKEN), body)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

// ---------- 오디오 ----------

fn multipart(filename: &str, data: &[u8]) -> Request<Body> {
    let b = "XBOUNDARY";
    let mut body = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper\r\n\
         --{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());
    Request::builder()
        .method("POST")
        .uri("/v1/audio/transcriptions")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={b}"))
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn audio_format_and_size_are_validated() {
    let (addr, mock) = spawn_mock().await;
    let mut st = state(addr);
    st.max_audio_upload_bytes = 4096;
    let app = nopsy_gateway::build_router(st);

    let r = send(&app, multipart("a.wav", b"RIFF0000WAVEfmt ")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    for (name, data, code) in [
        ("a.exe", &b"MZ\x90\0"[..], "unsupported_audio"),
        ("a.wav", &b"<html>nope</html>"[..], "unsupported_audio"),
        ("a.mp3", &b"RIFF0000WAVEfmt "[..], "unsupported_audio"),
    ] {
        let r = send(&app, multipart(name, data)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(r.json()["error"]["code"], code);
    }
    let mut big = b"RIFF0000WAVE".to_vec();
    big.extend(vec![0u8; 8192]);
    let r = send(&app, multipart("big.wav", &big)).await;
    assert!(
        r.status == StatusCode::BAD_REQUEST || r.status == StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        r.status
    );
    assert_eq!(
        mock.received.lock().unwrap().len(),
        1,
        "검증 실패 요청은 업스트림에 도달하지 않는다"
    );
}
