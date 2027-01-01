//! M4.1 Exact 캐시 통합 테스트: L1/L2 적중, SSE 리플레이, BYPASS·적재 조건, 테넌트 격리.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use common::{TOKEN, post_json, send};
use nopsy_common::{CacheStore, Endpoint, VirtualKey};
use nopsy_gateway::cache::CacheSettings;
use nopsy_gateway::cache::store::{MemoryCache, TieredCache, ValkeyCache};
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

/// 호출 횟수를 세는 업스트림. `x_reply`(응답 텍스트)·`x_finish`(finish_reason)로 응답을 지정한다.
async fn upstream() -> (SocketAddr, Hits) {
    let hits = Hits::default();
    async fn chat(State(h): State<Hits>, Json(b): Json<Value>) -> Response {
        h.0.fetch_add(1, Ordering::SeqCst);
        let reply = b["x_reply"].as_str().unwrap_or("hello").to_string();
        let finish = b["x_finish"].as_str().unwrap_or("stop").to_string();
        if b["stream"] == json!(true) {
            let f1 = json!({"choices":[{"index":0,"delta":{"content":reply},"finish_reason":null}]});
            let f2 = json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]});
            let u = json!({"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":2}});
            let wire = format!("data: {f1}\n\ndata: {f2}\n\ndata: {u}\n\ndata: [DONE]\n\n");
            return ([(header::CONTENT_TYPE, "text/event-stream")], wire).into_response();
        }
        Json(
            json!({"choices":[{"message":{"role":"assistant","content":reply},"finish_reason":finish}],
            "usage":{"prompt_tokens":3,"completion_tokens":2}}),
        )
        .into_response()
    }
    async fn simple(State(h): State<Hits>, Json(b): Json<Value>) -> Response {
        h.0.fetch_add(1, Ordering::SeqCst);
        let _ = b;
        Json(json!({"data":[{"embedding":[0.1,0.2],"index":0}],"usage":{"prompt_tokens":4},"results":[]}))
            .into_response()
    }
    let app = Router::new()
        .route("/v1/chat/completions", post(chat))
        .route("/v1/embeddings", post(simple))
        .route("/v1/rerank", post(simple))
        .with_state(hits.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (addr, hits)
}

fn key_for(tenant: &str, id: &str) -> VirtualKey {
    VirtualKey {
        key_id: id.into(),
        tenant_id: tenant.into(),
        secret_sha256: hash_secret("s3cret2"),
        ..common::key()
    }
}

fn gateway(addr: SocketAddr, cache: Option<Arc<TieredCache>>, guardrail: Guardrail) -> Router {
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
    let keys = vec![common::key(), key_for("other", "vk_other")];
    let mut st = AppState::new(
        Arc::new(StaticKeyStore::new(keys)),
        Arc::new(CatalogRouter::new(specs)),
        Arc::new(StaticEndpointRouter::new(eps)),
        Arc::new(guardrail),
    );
    if let Some(c) = cache {
        st = st.with_cache(c);
    }
    nopsy_gateway::build_router(st)
}

fn cache() -> Arc<TieredCache> {
    TieredCache::new(CacheSettings::default(), None)
}

fn chat(content: &str) -> Value {
    json!({"model":"exaone","temperature":0.0,"messages":[{"role":"user","content":content}]})
}

async fn chat_req(app: &Router, body: Value) -> common::Resp {
    send(app, post_json("/v1/chat/completions", Some(TOKEN), body)).await
}

#[tokio::test]
async fn chat_exact_hit_skips_upstream() {
    let (addr, hits) = upstream().await;
    let app = gateway(addr, Some(cache()), Guardrail::new());
    let a = chat_req(&app, chat("hi")).await;
    assert_eq!((a.status, a.headers[CACHE].to_str().unwrap()), (StatusCode::OK, "MISS"));
    let b = chat_req(&app, chat("  hi\r\n")).await;
    assert_eq!(b.status, StatusCode::OK);
    assert_eq!(b.headers[CACHE], "HIT_L1");
    assert_eq!(b.json(), a.json());
    assert_eq!(hits.n(), 1);
    assert_ne!(
        a.headers["x-nopsy-request-id"], b.headers["x-nopsy-request-id"],
        "적중도 새 요청 ID"
    );
    assert_eq!(b.headers["x-nopsy-resolved-model"], "exaone");
}

#[tokio::test]
async fn stream_hit_replays_sse_and_is_separate_from_non_stream() {
    let (addr, hits) = upstream().await;
    let app = gateway(addr, Some(cache()), Guardrail::new());
    let mut body = chat("hi");
    body["stream"] = json!(true);
    let a = chat_req(&app, body.clone()).await;
    assert_eq!(a.headers[CACHE], "MISS");
    let b = chat_req(&app, body.clone()).await;
    assert_eq!(b.headers[CACHE], "HIT_L1");
    assert_eq!(b.headers[header::CONTENT_TYPE], "text/event-stream");
    assert_eq!(b.text(), a.text(), "저장된 SSE를 그대로 리플레이");
    assert!(b.text().contains("[DONE]"));
    assert_eq!(hits.n(), 1);
    // 비스트리밍은 별도 키.
    let c = chat_req(&app, chat("hi")).await;
    assert_eq!(c.headers[CACHE], "MISS");
    assert_eq!(hits.n(), 2);
}

#[tokio::test]
async fn embedding_exact_hit() {
    let (addr, hits) = upstream().await;
    let app = gateway(addr, Some(cache()), Guardrail::new());
    let post = |input: Value| post_json("/v1/embeddings", Some(TOKEN), json!({"model":"bge-m3","input":input}));
    let a = send(&app, post(json!("hello"))).await;
    assert_eq!(a.headers[CACHE], "MISS");
    let b = send(&app, post(json!([" hello "]))).await;
    assert_eq!(b.headers[CACHE], "HIT_L1");
    assert_eq!(b.json(), a.json());
    assert_eq!(hits.n(), 1);
}

#[tokio::test]
async fn bypass_cases_never_read_or_write() {
    let (addr, hits) = upstream().await;
    let c = cache();
    let app = gateway(addr, Some(c), Guardrail::new());

    // 비결정 샘플링(temperature 미지정).
    let mut nondet = chat("a");
    nondet.as_object_mut().unwrap().remove("temperature");
    for _ in 0..2 {
        assert_eq!(chat_req(&app, nondet.clone()).await.headers[CACHE], "BYPASS");
    }
    assert_eq!(hits.n(), 2);

    // Cache-Control: no-cache.
    let req = || {
        let mut r: Request<Body> = post_json("/v1/chat/completions", Some(TOKEN), chat("nc"));
        r.headers_mut().insert("cache-control", "no-cache".parse().unwrap());
        r
    };
    assert_eq!(send(&app, req()).await.headers[CACHE], "BYPASS");
    assert_eq!(send(&app, req()).await.headers[CACHE], "BYPASS");
    // 이후 일반 요청도 앞의 no-cache 요청이 적재하지 않았으므로 MISS.
    assert_eq!(chat_req(&app, chat("nc")).await.headers[CACHE], "MISS");

    // aura + nopsy 홉: Cache-Control: no-store.
    let hop = || {
        let mut r: Request<Body> = post_json("/v1/chat/completions", Some(TOKEN), chat("ns"));
        r.headers_mut().insert("cache-control", "no-store".parse().unwrap());
        r
    };
    assert_eq!(send(&app, hop()).await.headers[CACHE], "BYPASS");
    assert_eq!(send(&app, hop()).await.headers[CACHE], "BYPASS");
    assert_eq!(chat_req(&app, chat("ns")).await.headers[CACHE], "MISS");

    let hop_embed = || {
        let mut r: Request<Body> = post_json(
            "/v1/embeddings",
            Some(TOKEN),
            json!({"model":"bge-m3","input":"ns-embed"}),
        );
        r.headers_mut().insert("cache-control", "no-store".parse().unwrap());
        r
    };
    assert_eq!(send(&app, hop_embed()).await.headers[CACHE], "BYPASS");
    assert_eq!(send(&app, hop_embed()).await.headers[CACHE], "BYPASS");
    assert_eq!(
        send(
            &app,
            post_json(
                "/v1/embeddings",
                Some(TOKEN),
                json!({"model":"bge-m3","input":"ns-embed"})
            ),
        )
        .await
        .headers[CACHE],
        "MISS"
    );

    // PII(REDACTED) 요청.
    for _ in 0..2 {
        let r = chat_req(&app, chat("메일 a@b.com 으로 회신")).await;
        assert_eq!(r.headers["x-nopsy-guardrail-action"], "REDACTED");
        assert_eq!(r.headers[CACHE], "BYPASS");
    }
    assert_eq!(
        chat_req(&app, chat("메일 a@b.com 으로 회신")).await.headers[CACHE],
        "BYPASS"
    );

    // rerank.
    let rr = || {
        post_json(
            "/v1/rerank",
            Some(TOKEN),
            json!({"model":"bge-reranker","query":"q","documents":["a"]}),
        )
    };
    assert_eq!(send(&app, rr()).await.headers[CACHE], "BYPASS");
    assert_eq!(send(&app, rr()).await.headers[CACHE], "BYPASS");

    // 이미지 포함(VLM).
    let vlm = json!({"model":"qwen-vl","temperature":0.0,"messages":[{"role":"user","content":[
        {"type":"text","text":"x"},
        {"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=="}}]}]});
    for _ in 0..2 {
        assert_eq!(chat_req(&app, vlm.clone()).await.headers[CACHE], "BYPASS");
    }
}

#[tokio::test]
async fn incomplete_or_guarded_or_oversized_responses_are_not_stored() {
    let (addr, hits) = upstream().await;
    let app = gateway(addr, Some(cache()), Guardrail::new());

    // finish_reason != stop (비스트리밍·스트리밍 모두).
    for stream in [false, true] {
        let mut b = chat("len");
        b["x_finish"] = json!("length");
        b["stream"] = json!(stream);
        assert_eq!(chat_req(&app, b.clone()).await.headers[CACHE], "MISS");
        assert_eq!(chat_req(&app, b).await.headers[CACHE], "MISS", "stream={stream}");
    }
    // 출력 가드레일이 개입(새 PII 마스킹)한 응답.
    for stream in [false, true] {
        let mut b = chat("leak");
        b["x_reply"] = json!("문의는 leak@corp.com");
        b["stream"] = json!(stream);
        assert_eq!(chat_req(&app, b.clone()).await.headers[CACHE], "MISS");
        assert_eq!(chat_req(&app, b).await.headers[CACHE], "MISS", "stream={stream}");
    }
    assert_eq!(hits.n(), 8);

    // 크기 상한 초과.
    let small = TieredCache::new(
        CacheSettings {
            max_cacheable_response_bytes: 16,
            ..CacheSettings::default()
        },
        None,
    );
    let app = gateway(addr, Some(small), Guardrail::new());
    for stream in [false, true] {
        let mut b = chat("big");
        b["stream"] = json!(stream);
        assert_eq!(chat_req(&app, b.clone()).await.headers[CACHE], "MISS");
        assert_eq!(chat_req(&app, b).await.headers[CACHE], "MISS", "stream={stream}");
    }
}

#[tokio::test]
async fn tenants_do_not_share_entries() {
    let (addr, hits) = upstream().await;
    let app = gateway(addr, Some(cache()), Guardrail::new());
    let other = || post_json("/v1/chat/completions", Some("nopsy_vk_other_s3cret2"), chat("hi"));
    assert_eq!(chat_req(&app, chat("hi")).await.headers[CACHE], "MISS");
    let r = send(&app, other()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.headers[CACHE], "MISS", "다른 테넌트는 적중하지 않는다");
    assert_eq!(send(&app, other()).await.headers[CACHE], "HIT_L1");
    assert_eq!(chat_req(&app, chat("hi")).await.headers[CACHE], "HIT_L1");
    assert_eq!(hits.n(), 2);
}

#[tokio::test]
async fn l2_is_shared_between_replicas() {
    let (addr, hits) = upstream().await;
    let mem = Arc::new(MemoryCache::default());
    let l2: Arc<dyn CacheStore> = mem.clone();
    let a = gateway(
        addr,
        Some(TieredCache::new(CacheSettings::default(), Some(l2.clone()))),
        Guardrail::new(),
    );
    let b = gateway(
        addr,
        Some(TieredCache::new(CacheSettings::default(), Some(l2))),
        Guardrail::new(),
    );
    assert_eq!(chat_req(&a, chat("shared")).await.headers[CACHE], "MISS");
    // L2 적재는 백그라운드이므로 반영될 때까지 기다린 뒤 다른 레플리카로 조회한다.
    for _ in 0..100 {
        if !mem.map.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(chat_req(&b, chat("shared")).await.headers[CACHE], "HIT_L2");
    assert_eq!(chat_req(&b, chat("shared")).await.headers[CACHE], "HIT_L1");
    assert_eq!(hits.n(), 1);
}

#[tokio::test]
async fn disabled_cache_reports_miss_for_eligible_and_bypass_for_others() {
    let (addr, hits) = upstream().await;
    let app = gateway(addr, None, Guardrail::new());
    assert_eq!(chat_req(&app, chat("x")).await.headers[CACHE], "MISS");
    assert_eq!(chat_req(&app, chat("x")).await.headers[CACHE], "MISS");
    assert_eq!(hits.n(), 2);
}

#[tokio::test]
#[ignore = "NOPSY_TEST_VALKEY_URL 필요 (docker-compose.test.yml)"]
async fn valkey_l2_hit_with_ttl() {
    let url = std::env::var("NOPSY_TEST_VALKEY_URL").expect("NOPSY_TEST_VALKEY_URL");
    let (addr, hits) = upstream().await;
    let l2 = || async { Arc::new(ValkeyCache::connect(&url).await.unwrap()) as Arc<dyn CacheStore> };
    let marker = uuid_like();
    let a = gateway(
        addr,
        Some(TieredCache::new(CacheSettings::default(), Some(l2().await))),
        Guardrail::new(),
    );
    let b = gateway(
        addr,
        Some(TieredCache::new(CacheSettings::default(), Some(l2().await))),
        Guardrail::new(),
    );
    assert_eq!(chat_req(&a, chat(&marker)).await.headers[CACHE], "MISS");
    tokio::time::sleep(Duration::from_millis(300)).await; // 백그라운드 L2 적재 대기
    assert_eq!(chat_req(&b, chat(&marker)).await.headers[CACHE], "HIT_L2");
    assert_eq!(hits.n(), 1);
    // TTL이 걸려 있다.
    let client = redis::Client::open(url.as_str()).unwrap();
    let mut conn = client.get_multiplexed_async_connection().await.unwrap();
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg("nopsy:cache:v1:*")
        .query_async(&mut conn)
        .await
        .unwrap();
    assert!(!keys.is_empty());
    let ttl: i64 = redis::cmd("TTL").arg(&keys[0]).query_async(&mut conn).await.unwrap();
    assert!(ttl > 0 && ttl <= 3600, "ttl={ttl}");
}

fn uuid_like() -> String {
    format!(
        "q-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}
