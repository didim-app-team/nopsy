//! 실제 Valkey 필요: `NOPSY_TEST_VALKEY_URL=redis://127.0.0.1:6390 cargo test -- --ignored`

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use nopsy_common::{QuotaError, QuotaLimiter, Usage, VirtualKey};
use nopsy_gateway::quota::{Clock, ValkeyQuotaLimiter};
use redis::AsyncCommands;

/// 2026-12-24T23:59:00Z
const T0: u64 = 1_798_156_740_000;

fn url() -> String {
    std::env::var("NOPSY_TEST_VALKEY_URL").expect("NOPSY_TEST_VALKEY_URL")
}

struct Fixture {
    limiter: ValkeyQuotaLimiter,
    now: Arc<AtomicU64>,
    key: VirtualKey,
}

async fn fixture(rpm: u32, tpm: u64, inflight: u32, budget: Option<u64>) -> Fixture {
    let now = Arc::new(AtomicU64::new(T0));
    let n = now.clone();
    let clock: Clock = Arc::new(move || n.load(Ordering::SeqCst));
    let limiter = ValkeyQuotaLimiter::connect_with_clock(&url(), clock).await.unwrap();
    let key = VirtualKey {
        key_id: format!("vk_{}", uuid::Uuid::now_v7().simple()),
        tenant_id: format!("ten_{}", uuid::Uuid::now_v7().simple()),
        secret_sha256: String::new(),
        allowed_models: vec![],
        rpm_limit: rpm,
        tpm_limit: tpm,
        max_concurrent_streams: inflight,
        daily_token_budget: budget,
        guard_policy_id: None,
        semantic_cache_enabled: false,
        vault_roundtrip: true,
    };
    Fixture { limiter, now, key }
}

async fn raw() -> redis::aio::MultiplexedConnection {
    redis::Client::open(url())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap()
}

fn usage(p: u64, c: u64) -> Option<Usage> {
    Some(Usage {
        prompt_tokens: p,
        completion_tokens: c,
    })
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn rpm_limit_rejects_and_does_not_partially_increment() {
    let f = fixture(2, 1_000_000, 10, None).await;
    f.limiter.acquire(&f.key, "r1", 1).await.unwrap();
    f.limiter.acquire(&f.key, "r2", 1).await.unwrap();
    assert_eq!(f.limiter.acquire(&f.key, "r3", 1).await.unwrap_err(), QuotaError::Rpm);
    // 거절된 요청은 inflight/tpm을 소모하지 않는다.
    let mut c = raw().await;
    let p = format!("nopsy:quota:{}:{}", f.key.tenant_id, f.key.key_id);
    let n: u64 = c.zcard(format!("{p}:inflight")).await.unwrap();
    assert_eq!(n, 2);
    let tpm: u64 = c.get(format!("{p}:tpm:{}", T0 / 60_000)).await.unwrap();
    assert_eq!(tpm, 2);
    // 다음 분 버킷에서는 다시 허용된다.
    f.now.store(T0 + 60_000, Ordering::SeqCst);
    f.limiter.acquire(&f.key, "r4", 1).await.unwrap();
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn tpm_prepay_and_settlement_correction() {
    let f = fixture(100, 100, 10, None).await;
    let l1 = f.limiter.acquire(&f.key, "r1", 60).await.unwrap();
    assert_eq!(f.limiter.acquire(&f.key, "r2", 60).await.unwrap_err(), QuotaError::Tpm);
    // 실사용 20 → 선차감 60에서 40 환급되어 새 요청 60이 들어간다 (20 + 60 <= 100).
    f.limiter.settle(&f.key, l1, "m", usage(10, 10), false).await;
    f.limiter.acquire(&f.key, "r3", 60).await.unwrap();
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn inflight_semaphore_and_lease_expiry_has_no_leak() {
    let f = fixture(1000, 1_000_000, 2, None).await;
    let l1 = f.limiter.acquire(&f.key, "r1", 1).await.unwrap();
    f.limiter.acquire(&f.key, "r2", 1).await.unwrap();
    assert_eq!(
        f.limiter.acquire(&f.key, "r3", 1).await.unwrap_err(),
        QuotaError::Inflight
    );
    f.limiter.settle(&f.key, l1, "m", None, false).await; // 비정상 종료 반납
    f.limiter.acquire(&f.key, "r3", 1).await.unwrap();

    // 정산 없이 리스 TTL(120s)이 지나면 자동 수거되어 누수 0건.
    f.now.store(T0 + 121_000, Ordering::SeqCst);
    f.limiter.acquire(&f.key, "r4", 1).await.unwrap();
    let mut c = raw().await;
    let n: u64 = c
        .zcard(format!("nopsy:quota:{}:{}:inflight", f.key.tenant_id, f.key.key_id))
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn concurrent_acquire_is_atomic() {
    let f = Arc::new(fixture(1000, 1_000_000, 10, None).await);
    let mut tasks = Vec::new();
    for i in 0..50 {
        let f = f.clone();
        tasks.push(tokio::spawn(async move {
            f.limiter.acquire(&f.key, &format!("r{i}"), 1).await.is_ok()
        }));
    }
    let mut ok = 0;
    for t in tasks {
        ok += usize::from(t.await.unwrap());
    }
    assert_eq!(ok, 10);
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn daily_usage_aggregation_budget_and_utc_boundary() {
    let f = fixture(1000, 1_000_000, 10, Some(100)).await;
    let usage_key = |day: &str| format!("nopsy:usage:{}:{}:{day}", f.key.tenant_id, f.key.key_id);
    let l = f.limiter.acquire(&f.key, "r1", 10).await.unwrap();
    f.limiter.settle(&f.key, l, "exaone", usage(60, 50), false).await;
    let l = f.limiter.acquire(&f.key, "r2", 10);
    // 합계 110 >= 100 → 소프트 상한 도달
    assert_eq!(l.await.unwrap_err(), QuotaError::DailyBudget);

    let mut c = raw().await;
    let h: HashMap<String, u64> = c.hgetall(usage_key("20261224")).await.unwrap();
    assert_eq!(h["exaone:requests"], 1);
    assert_eq!(h["exaone:prompt_tokens"], 60);
    assert_eq!(h["exaone:completion_tokens"], 50);
    let ttl: i64 = c.ttl(usage_key("20261224")).await.unwrap();
    assert!(ttl > 34 * 24 * 3600 && ttl <= 35 * 24 * 3600);

    // UTC 자정을 넘으면 새 해시·새 예산.
    f.now.store(T0 + 61_000, Ordering::SeqCst);
    let l = f.limiter.acquire(&f.key, "r3", 10).await.unwrap();
    f.limiter.settle(&f.key, l, "exaone", usage(5, 5), false).await;
    let next: HashMap<String, u64> = c.hgetall(usage_key("20261225")).await.unwrap();
    assert_eq!(next["exaone:prompt_tokens"], 5);
    let prev: HashMap<String, u64> = c.hgetall(usage_key("20261224")).await.unwrap();
    assert_eq!(prev["exaone:prompt_tokens"], 60, "전일 집계는 변하지 않음");
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn cache_hit_counts_requests_only_and_refunds_prepaid_tokens() {
    let f = fixture(1000, 100, 10, Some(100)).await;
    let l = f.limiter.acquire(&f.key, "r1", 80).await.unwrap();
    f.limiter.settle(&f.key, l, "exaone", usage(80, 40), true).await;
    let mut c = raw().await;
    let h: HashMap<String, u64> = c
        .hgetall(format!("nopsy:usage:{}:{}:20261224", f.key.tenant_id, f.key.key_id))
        .await
        .unwrap();
    assert_eq!(h["exaone:requests"], 1);
    assert_eq!(h["exaone:cache_hits"], 1);
    assert!(!h.contains_key("exaone:prompt_tokens"), "캐시 적중은 토큰 미집계");
    // 선차감이 환불되어 TPM 여유가 복구, 예산도 소모되지 않음.
    f.limiter.acquire(&f.key, "r2", 80).await.unwrap();
}

#[tokio::test]
#[ignore = "requires valkey"]
async fn unavailable_backend_fails_closed() {
    let clock: Clock = Arc::new(|| T0);
    // 연결은 지연 초기화되지 않으므로, 살아있는 매니저를 만든 뒤 잘못된 키 타입으로 스크립트 오류를 유도한다.
    let limiter = ValkeyQuotaLimiter::connect_with_clock(&url(), clock).await.unwrap();
    let f = fixture(10, 10, 10, None).await;
    let mut c = raw().await;
    let usage_key = format!("nopsy:usage:{}:{}:20261224", f.key.tenant_id, f.key.key_id);
    let _: () = c.set(&usage_key, "not-a-hash").await.unwrap();
    let mut key = f.key.clone();
    key.daily_token_budget = Some(5);
    assert_eq!(
        limiter.acquire(&key, "r1", 1).await.unwrap_err(),
        QuotaError::Unavailable
    );
}
