//! M4.2 L3 시맨틱 캐시 통합 테스트: HIT_L3, 적용 범위 BYPASS, 만료·stale 정리, 격리, 임베딩 장애.

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::State;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use common::{TOKEN, post_json, send};
use nopsy_common::{CacheStore, Embedder, Endpoint, VirtualKey};
use nopsy_gateway::cache::CacheSettings;
use nopsy_gateway::cache::semantic::{InMemoryVectorStore, SemanticCache, SemanticSettings, StaticEmbedder};
use nopsy_gateway::cache::store::{MemoryCache, TieredCache};
use nopsy_gateway::catalog::CatalogRouter;
use nopsy_gateway::endpoints::StaticEndpointRouter;
use nopsy_gateway::guardrail::Guardrail;
use nopsy_gateway::keystore::{StaticKeyStore, hash_secret};
use nopsy_gateway::state::AppState;
use serde_json::{Value, json};

const CACHE: &str = "x-nopsy-cache-status";

#[derive(Clone, Default)]
struct Hits(Arc<AtomicUsize>);

impl Hits {
    fn n(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

async fn upstream() -> (SocketAddr, Hits) {
    let hits = Hits::default();
    async fn chat(State(h): State<Hits>, Json(b): Json<Value>) -> Response {
        h.0.fetch_add(1, Ordering::SeqCst);
        if b["stream"] == json!(true) {
            let f1 = json!({"choices":[{"index":0,"delta":{"content":"답변"},"finish_reason":null}]});
            let f2 = json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
            let wire = format!("data: {f1}\n\ndata: {f2}\n\ndata: [DONE]\n\n");
            return ([(header::CONTENT_TYPE, "text/event-stream")], wire).into_response();
        }
        Json(
            json!({"choices":[{"message":{"role":"assistant","content":"답변"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":3,"completion_tokens":2}}),
        )
        .into_response()
    }
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .with_state(hits.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (addr, hits)
}

fn embedder() -> Arc<StaticEmbedder> {
    let m: HashMap<String, Vec<f32>> = [
        ("Rust란?", vec![1.0, 0.0, 0.0]),
        ("러스트가 뭐야?", vec![0.99, 0.1, 0.0]),
        ("오늘 날씨", vec![0.0, 1.0, 0.0]),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    Arc::new(StaticEmbedder::new(m))
}

struct Fixture {
    app: Router,
    hits: Hits,
    vectors: Arc<InMemoryVectorStore>,
    blobs: Arc<MemoryCache>,
    now: Arc<AtomicU64>,
}

fn key(tenant: &str, id: &str, semantic: bool) -> VirtualKey {
    VirtualKey {
        key_id: id.into(),
        tenant_id: tenant.into(),
        secret_sha256: hash_secret("s3cret"),
        semantic_cache_enabled: semantic,
        ..common::key()
    }
}

async fn fixture_with(embedder: Arc<dyn Embedder>, settings: SemanticSettings) -> Fixture {
    let (addr, hits) = upstream().await;
    let vectors = Arc::new(InMemoryVectorStore::new(1000));
    let blobs = Arc::new(MemoryCache::default());
    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock = {
        let n = now.clone();
        Arc::new(move || n.load(Ordering::SeqCst)) as nopsy_gateway::quota::Clock
    };
    let l2: Arc<dyn CacheStore> = blobs.clone();
    let semantic = Arc::new(SemanticCache::new(
        vectors.clone(),
        embedder,
        l2.clone(),
        settings,
        clock,
    ));
    let specs = common::catalog();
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
    let keys = vec![
        key("ten", "vk_test", true),
        key("other", "vk_other", true),
        key("ten2", "vk_nosem", false),
    ];
    let state = AppState::new(
        Arc::new(StaticKeyStore::new(keys)),
        Arc::new(CatalogRouter::new(specs)),
        Arc::new(StaticEndpointRouter::new(eps)),
        Arc::new(Guardrail::new()),
    )
    .with_cache(TieredCache::new(CacheSettings::default(), None))
    .with_semantic(semantic);
    Fixture {
        app: nopsy_gateway::build_router(state),
        hits,
        vectors,
        blobs,
        now,
    }
}

async fn fixture() -> Fixture {
    fixture_with(embedder(), SemanticSettings::default()).await
}

fn chat(text: &str) -> Value {
    json!({"model":"exaone","temperature":0.0,"messages":[
        {"role":"system","content":"sys"},{"role":"user","content":text}]})
}

async fn post_chat(f: &Fixture, token: &str, body: Value) -> common::Resp {
    send(&f.app, post_json("/v1/chat/completions", Some(token), body)).await
}

async fn wait_entries(f: &Fixture, n: usize) {
    for _ in 0..100 {
        if f.vectors.len() == n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("벡터 엔트리 {n}개 기대, 실제 {}", f.vectors.len());
}

#[tokio::test]
async fn equivalent_singleton_query_hits_l3() {
    let f = fixture().await;
    let a = post_chat(&f, TOKEN, chat("Rust란?")).await;
    assert_eq!(a.headers[CACHE], "MISS");
    wait_entries(&f, 1).await;
    let b = post_chat(&f, TOKEN, chat("러스트가 뭐야?")).await;
    assert_eq!(b.headers[CACHE], "HIT_L3");
    assert_eq!(b.json(), a.json());
    assert_eq!(f.hits.n(), 1);
    // 유사하지 않은 질의는 미적중.
    let c = post_chat(&f, TOKEN, chat("오늘 날씨")).await;
    assert_eq!(c.headers[CACHE], "MISS");
    assert_eq!(f.hits.n(), 2);
}

#[tokio::test]
async fn stream_and_non_stream_do_not_share_l3_entries() {
    let f = fixture().await;
    post_chat(&f, TOKEN, chat("Rust란?")).await;
    wait_entries(&f, 1).await;
    let mut s = chat("러스트가 뭐야?");
    s["stream"] = json!(true);
    assert_eq!(post_chat(&f, TOKEN, s.clone()).await.headers[CACHE], "MISS");
    wait_entries(&f, 2).await;
    s["messages"][1]["content"] = json!("Rust란?");
    // 스트림 네임스페이스에 저장된 "러스트가 뭐야?"와 유사하므로 스트림 요청끼리는 HIT_L3.
    let r = post_chat(&f, TOKEN, s).await;
    assert_eq!(r.headers[CACHE], "HIT_L3");
    assert_eq!(r.headers[header::CONTENT_TYPE], "text/event-stream");
    assert!(r.text().contains("[DONE]"));
    assert_eq!(f.hits.n(), 2);
}

#[tokio::test]
async fn l3_scope_bypasses_multi_turn_tools_and_disabled_keys() {
    let f = fixture().await;
    post_chat(&f, TOKEN, chat("Rust란?")).await;
    wait_entries(&f, 1).await;

    // 멀티턴(user 2개).
    let mut multi = chat("러스트가 뭐야?");
    multi["messages"] = json!([
        {"role":"user","content":"안녕"},{"role":"assistant","content":"네"},{"role":"user","content":"러스트가 뭐야?"}]);
    assert_eq!(post_chat(&f, TOKEN, multi).await.headers[CACHE], "MISS");
    // tool 역할 포함.
    let mut tool = chat("러스트가 뭐야?");
    tool["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"tool","content":"x","tool_call_id":"1"}));
    assert_eq!(post_chat(&f, TOKEN, tool).await.headers[CACHE], "MISS");
    // tool_choice != none.
    let mut tc = chat("러스트가 뭐야?");
    tc["tool_choice"] = json!("auto");
    assert_eq!(post_chat(&f, TOKEN, tc).await.headers[CACHE], "MISS");
    // semantic_cache_enabled=false 키.
    let nosem = "nopsy_vk_nosem_s3cret";
    assert_eq!(
        post_chat(&f, nosem, chat("러스트가 뭐야?")).await.headers[CACHE],
        "MISS"
    );
    // 새 항목은 위 요청들로 늘지 않는다(비대상 요청은 L3에 적재하지 않음).
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.vectors.len(), 1);
    // 기준선: 싱글턴 + 활성 키는 여전히 L3 적중.
    assert_eq!(
        post_chat(&f, TOKEN, chat("러스트가 뭐야?")).await.headers[CACHE],
        "HIT_L3"
    );
}

#[tokio::test]
async fn namespaces_are_isolated() {
    let f = fixture().await;
    post_chat(&f, TOKEN, chat("Rust란?")).await;
    wait_entries(&f, 1).await;
    // 다른 테넌트.
    assert_eq!(
        post_chat(&f, "nopsy_vk_other_s3cret", chat("러스트가 뭐야?"))
            .await
            .headers[CACHE],
        "MISS"
    );
    // 다른 시스템 프롬프트.
    let mut b = chat("러스트가 뭐야?");
    b["messages"][0]["content"] = json!("다른 시스템");
    assert_eq!(post_chat(&f, TOKEN, b).await.headers[CACHE], "MISS");
    // 다른 샘플링 파라미터(max_tokens).
    let mut b = chat("러스트가 뭐야?");
    b["max_tokens"] = json!(7);
    assert_eq!(post_chat(&f, TOKEN, b).await.headers[CACHE], "MISS");
    // 다른 모델 별칭은 이 카탈로그에서 chat 모델이 하나(exaone)뿐이라 qwen-vl로 확인.
    let mut b = chat("러스트가 뭐야?");
    b["model"] = json!("qwen-vl");
    assert_eq!(post_chat(&f, TOKEN, b).await.headers[CACHE], "MISS");
}

#[tokio::test]
async fn expired_vector_entries_are_not_served() {
    let f = fixture().await;
    post_chat(&f, TOKEN, chat("Rust란?")).await;
    wait_entries(&f, 1).await;
    // TTL(기본 3600s) 경과.
    f.now.fetch_add(3_600_001, Ordering::SeqCst);
    assert_eq!(
        post_chat(&f, TOKEN, chat("러스트가 뭐야?")).await.headers[CACHE],
        "MISS"
    );
}

#[tokio::test]
async fn missing_blob_is_a_safe_miss_and_stale_entry_is_evicted() {
    let f = fixture().await;
    post_chat(&f, TOKEN, chat("Rust란?")).await;
    wait_entries(&f, 1).await;
    // Valkey TTL 만료 모사: blob 키 삭제.
    f.blobs
        .map
        .lock()
        .unwrap()
        .retain(|k, _| !k.starts_with("nopsy:cache:blob:"));
    let r = post_chat(&f, TOKEN, chat("러스트가 뭐야?")).await;
    assert_eq!(r.status, axum::http::StatusCode::OK);
    assert_eq!(r.headers[CACHE], "MISS");
    assert_eq!(f.hits.n(), 2, "업스트림으로 폴백");
    for _ in 0..100 {
        if f.vectors.deleted() >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(f.vectors.deleted() >= 1, "stale 엔트리 정리");
}

struct Failing;
#[async_trait]
impl Embedder for Failing {
    async fn embed(&self, _t: &str) -> Result<Vec<f32>, String> {
        Err("boom".into())
    }
}
struct Slow;
#[async_trait]
impl Embedder for Slow {
    async fn embed(&self, _t: &str) -> Result<Vec<f32>, String> {
        tokio::time::sleep(Duration::from_secs(5)).await;
        Ok(vec![1.0])
    }
}

#[tokio::test]
async fn embedder_failure_or_timeout_falls_back_to_upstream() {
    for e in [Arc::new(Failing) as Arc<dyn Embedder>, Arc::new(Slow)] {
        let f = fixture_with(
            e,
            SemanticSettings {
                embed_timeout_ms: 50,
                ..SemanticSettings::default()
            },
        )
        .await;
        let t = std::time::Instant::now();
        let r = post_chat(&f, TOKEN, chat("Rust란?")).await;
        assert_eq!((r.status.as_u16(), r.headers[CACHE].to_str().unwrap()), (200, "MISS"));
        assert!(t.elapsed() < Duration::from_secs(2));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(f.vectors.len(), 0, "임베딩 없이는 적재하지 않는다");
    }
}
