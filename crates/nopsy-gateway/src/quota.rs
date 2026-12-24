//! Valkey 원자적 Lua 쿼터·리스·일 사용량 (ARCHITECTURE.md §3.2).

use std::sync::Arc;

use crate::metrics::Obs;
use async_trait::async_trait;
use nopsy_common::{Lease, QuotaError, QuotaLimiter, Usage, VirtualKey};
use redis::Script;
use redis::aio::ConnectionManager;
use time::OffsetDateTime;

pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    })
}

const LEASE_TTL_MS: u64 = 120_000;
const USAGE_TTL_SECS: u64 = 35 * 24 * 3600;

/// 검사를 모두 끝낸 뒤에만 증가시키므로 거절 시 부분 증가가 없다.
/// KEYS: rpm, tpm, inflight, usage
/// ARGV: now_ms, rpm_limit, tpm_limit, est_tokens, max_inflight, lease_expire_ms, request_id, daily_budget
const ACQUIRE_LUA: &str = r#"
local budget = tonumber(ARGV[8])
if budget > 0 then
  local sum = 0
  local flat = redis.call('HGETALL', KEYS[4])
  for i = 1, #flat, 2 do
    local f = flat[i]
    if string.sub(f, -14) == ':prompt_tokens' or string.sub(f, -18) == ':completion_tokens' then
      sum = sum + tonumber(flat[i + 1])
    end
  end
  if sum >= budget then return 'daily_budget' end
end
redis.call('ZREMRANGEBYSCORE', KEYS[3], '-inf', ARGV[1])
if redis.call('ZCARD', KEYS[3]) >= tonumber(ARGV[5]) then return 'inflight' end
if tonumber(redis.call('GET', KEYS[1]) or '0') >= tonumber(ARGV[2]) then return 'rpm' end
if tonumber(redis.call('GET', KEYS[2]) or '0') + tonumber(ARGV[4]) > tonumber(ARGV[3]) then return 'tpm' end
redis.call('INCR', KEYS[1])
redis.call('EXPIRE', KEYS[1], 120)
redis.call('INCRBY', KEYS[2], ARGV[4])
redis.call('EXPIRE', KEYS[2], 120)
redis.call('ZADD', KEYS[3], ARGV[6], ARGV[7])
redis.call('PEXPIRE', KEYS[3], 240000)
return 'ok'
"#;

/// KEYS: tpm, inflight, usage
/// ARGV: request_id, prepaid, prompt, completion, model, cache_hit, has_usage, usage_ttl_secs
const SETTLE_LUA: &str = r#"
redis.call('ZREM', KEYS[2], ARGV[1])
local model = ARGV[5]
if ARGV[6] == '1' then
  local v = tonumber(redis.call('GET', KEYS[1]) or '0') - tonumber(ARGV[2])
  if v < 0 then v = 0 end
  redis.call('SET', KEYS[1], v, 'EX', 120)
  redis.call('HINCRBY', KEYS[3], model .. ':requests', 1)
  redis.call('HINCRBY', KEYS[3], model .. ':cache_hits', 1)
elseif ARGV[7] == '1' then
  local delta = tonumber(ARGV[3]) + tonumber(ARGV[4]) - tonumber(ARGV[2])
  if delta ~= 0 then
    local v = redis.call('INCRBY', KEYS[1], delta)
    if v < 0 then redis.call('SET', KEYS[1], 0, 'EX', 120) else redis.call('EXPIRE', KEYS[1], 120) end
  end
  redis.call('HINCRBY', KEYS[3], model .. ':requests', 1)
  redis.call('HINCRBY', KEYS[3], model .. ':prompt_tokens', ARGV[3])
  redis.call('HINCRBY', KEYS[3], model .. ':completion_tokens', ARGV[4])
else
  return 0
end
redis.call('EXPIRE', KEYS[3], ARGV[8])
return 1
"#;

pub struct ValkeyQuotaLimiter {
    conn: ConnectionManager,
    acquire: Script,
    settle: Script,
    clock: Clock,
}

impl ValkeyQuotaLimiter {
    pub async fn connect(url: &str) -> redis::RedisResult<Self> {
        Self::connect_with_clock(url, system_clock()).await
    }

    pub async fn connect_with_clock(url: &str, clock: Clock) -> redis::RedisResult<Self> {
        let conn = ConnectionManager::new(redis::Client::open(url)?).await?;
        Ok(Self {
            conn,
            acquire: Script::new(ACQUIRE_LUA),
            settle: Script::new(SETTLE_LUA),
            clock,
        })
    }
}

pub fn utc_yyyymmdd(unix_ms: u64) -> String {
    let t = OffsetDateTime::from_unix_timestamp((unix_ms / 1000) as i64).unwrap_or(OffsetDateTime::UNIX_EPOCH);
    format!("{:04}{:02}{:02}", t.year(), t.month() as u8, t.day())
}

fn prefix(key: &VirtualKey) -> String {
    format!("nopsy:quota:{}:{}", key.tenant_id, key.key_id)
}

#[async_trait]
impl QuotaLimiter for ValkeyQuotaLimiter {
    async fn acquire(
        &self,
        key: &VirtualKey,
        request_id: &str,
        estimated_input_tokens: u64,
    ) -> Result<Lease, QuotaError> {
        let now = (self.clock)();
        let minute = now / 60_000;
        let p = prefix(key);
        let usage_key = format!("nopsy:usage:{}:{}:{}", key.tenant_id, key.key_id, utc_yyyymmdd(now));
        let mut conn = self.conn.clone();
        let reply: String = self
            .acquire
            .key(format!("{p}:rpm:{minute}"))
            .key(format!("{p}:tpm:{minute}"))
            .key(format!("{p}:inflight"))
            .key(usage_key)
            .arg(now)
            .arg(key.rpm_limit)
            .arg(key.tpm_limit)
            .arg(estimated_input_tokens)
            .arg(key.max_concurrent_streams)
            .arg(now + LEASE_TTL_MS)
            .arg(request_id)
            .arg(key.daily_token_budget.unwrap_or(0))
            .invoke_async(&mut conn)
            .await
            .map_err(|_| QuotaError::Unavailable)?;
        match reply.as_str() {
            "ok" => Ok(Lease {
                request_id: request_id.to_string(),
                prepaid_tokens: estimated_input_tokens,
                epoch_minute: minute,
            }),
            "rpm" => Err(QuotaError::Rpm),
            "tpm" => Err(QuotaError::Tpm),
            "inflight" => Err(QuotaError::Inflight),
            "daily_budget" => Err(QuotaError::DailyBudget),
            _ => Err(QuotaError::Unavailable),
        }
    }

    async fn settle(
        &self,
        key: &VirtualKey,
        lease: Lease,
        resolved_model: &str,
        usage: Option<Usage>,
        cache_hit: bool,
    ) {
        let now = (self.clock)();
        let p = prefix(key);
        let usage_key = format!("nopsy:usage:{}:{}:{}", key.tenant_id, key.key_id, utc_yyyymmdd(now));
        let u = usage.unwrap_or_default();
        let mut conn = self.conn.clone();
        let res: redis::RedisResult<i64> = self
            .settle
            .key(format!("{p}:tpm:{}", lease.epoch_minute))
            .key(format!("{p}:inflight"))
            .key(usage_key)
            .arg(&lease.request_id)
            .arg(lease.prepaid_tokens)
            .arg(u.prompt_tokens)
            .arg(u.completion_tokens)
            .arg(resolved_model)
            .arg(u8::from(cache_hit))
            .arg(u8::from(usage.is_some()))
            .arg(USAGE_TTL_SECS)
            .invoke_async(&mut conn)
            .await;
        if let Err(e) = res {
            // 정산 실패는 응답을 되돌릴 수 없다. 리스는 TTL로 회수된다.
            tracing::warn!(error = %e, request_id = %lease.request_id, "quota settle failed");
        }
    }
}

/// 승인된 요청의 정산을 보장하는 RAII 가드. 정상 종료는 `finish().await`, 그 외 경로(오류·클라이언트 끊김)는
/// `Drop`에서 `usage = None`으로 리스만 반납한다.
pub struct Settlement {
    limiter: Arc<dyn QuotaLimiter>,
    key: Arc<VirtualKey>,
    lease: Option<Lease>,
    model: String,
    pub usage: Option<Usage>,
    pub cache_hit: bool,
    /// 요청 관측 핸들. 종료 시(정상·비정상) 정확히 한 번 기록된다.
    pub obs: Option<Obs>,
    /// 라우터의 로컬 in-flight 가드(드롭 시 해제).
    pub guard: Option<nopsy_common::InflightGuard>,
}

impl Settlement {
    pub fn new(limiter: Arc<dyn QuotaLimiter>, key: Arc<VirtualKey>, lease: Lease, model: String) -> Self {
        Self {
            limiter,
            key,
            lease: Some(lease),
            model,
            usage: None,
            cache_hit: false,
            obs: None,
            guard: None,
        }
    }

    /// 폴백으로 모델이 바뀌면 정산·관측 대상 모델도 바꾼다.
    pub fn set_model(&mut self, model: &str) {
        self.model = model.to_string();
        if let Some(o) = self.obs.as_mut() {
            o.model = model.to_string();
        }
    }

    /// 업스트림 응답 상태·캐시 상태를 관측 핸들에 반영한다.
    pub fn observe(&mut self, status: u16, cache_status: &'static str) {
        if let Some(o) = self.obs.as_mut() {
            o.status = status;
            o.cache_status = cache_status;
        }
    }

    pub async fn finish(mut self) {
        if let Some(lease) = self.lease.take() {
            self.limiter
                .settle(&self.key, lease, &self.model, self.usage, self.cache_hit)
                .await;
        }
        if let Some(o) = self.obs.take() {
            o.complete(self.usage, self.cache_hit);
        }
    }
}

impl Drop for Settlement {
    fn drop(&mut self) {
        if let Some(o) = self.obs.take() {
            o.complete(self.usage, self.cache_hit);
        }
        if let Some(lease) = self.lease.take() {
            let (limiter, key, model, usage, hit) = (
                self.limiter.clone(),
                self.key.clone(),
                std::mem::take(&mut self.model),
                self.usage,
                self.cache_hit,
            );
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move { limiter.settle(&key, lease, &model, usage, hit).await });
            }
        }
    }
}

/// 항상 승인하는 `QuotaLimiter` (Valkey 미설정 개발 모드·테스트용).
pub struct NoopQuota;

#[async_trait]
impl QuotaLimiter for NoopQuota {
    async fn acquire(&self, _k: &VirtualKey, request_id: &str, est: u64) -> Result<Lease, QuotaError> {
        Ok(Lease {
            request_id: request_id.to_string(),
            prepaid_tokens: est,
            epoch_minute: 0,
        })
    }
    async fn settle(&self, _k: &VirtualKey, _l: Lease, _m: &str, _u: Option<Usage>, _c: bool) {}
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct Recorder {
        calls: Mutex<Vec<(String, Option<Usage>, bool)>>,
    }

    #[async_trait]
    impl QuotaLimiter for Recorder {
        async fn acquire(&self, _k: &VirtualKey, r: &str, e: u64) -> Result<Lease, QuotaError> {
            Ok(Lease {
                request_id: r.into(),
                prepaid_tokens: e,
                epoch_minute: 0,
            })
        }
        async fn settle(&self, _k: &VirtualKey, l: Lease, _m: &str, u: Option<Usage>, c: bool) {
            self.calls.lock().unwrap().push((l.request_id, u, c));
        }
    }

    fn key() -> Arc<VirtualKey> {
        Arc::new(
            serde_yaml::from_str(
                "key_id: k\ntenant_id: t\nsecret_sha256: x\nrpm_limit: 1\ntpm_limit: 1\nmax_concurrent_streams: 1\n",
            )
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn dropped_settlement_returns_lease_without_usage_exactly_once() {
        let rec = Arc::new(Recorder::default());
        let lease = rec.acquire(&key(), "r1", 5).await.unwrap();
        drop(Settlement::new(rec.clone(), key(), lease, "m".into()));
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(*rec.calls.lock().unwrap(), vec![("r1".to_string(), None, false)]);
    }

    #[tokio::test]
    async fn finished_settlement_settles_once_with_usage() {
        let rec = Arc::new(Recorder::default());
        let lease = rec.acquire(&key(), "r2", 5).await.unwrap();
        let mut st = Settlement::new(rec.clone(), key(), lease, "m".into());
        st.usage = Some(Usage {
            prompt_tokens: 1,
            completion_tokens: 2,
        });
        st.finish().await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let calls = rec.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1,
            Some(Usage {
                prompt_tokens: 1,
                completion_tokens: 2
            })
        );
    }

    #[test]
    fn utc_day_boundaries() {
        assert_eq!(utc_yyyymmdd(0), "19700101");
        // 2026-12-24T23:59:59.999Z → 24일, +1ms → 25일
        let end = 1_798_156_799_999;
        assert_eq!(utc_yyyymmdd(end), "20261224");
        assert_eq!(utc_yyyymmdd(end + 1), "20261225");
    }
}
