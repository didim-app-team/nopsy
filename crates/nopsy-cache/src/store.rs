//! L1(`moka`) + L2(`CacheStore`, Valkey) 2계층 저장소.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::{BufMut, Bytes, BytesMut};
use nopsy_common::CacheStore;
#[cfg(feature = "valkey")]
use redis::aio::ConnectionManager;

use super::CacheSettings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Json,
    Sse,
}

/// 저장 단위: 1바이트 종류 태그(`J`/`S`) + 응답 본문.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub body: Bytes,
}

impl Entry {
    pub fn encode(&self) -> Bytes {
        let mut b = BytesMut::with_capacity(self.body.len() + 1);
        b.put_u8(if self.kind == Kind::Json { b'J' } else { b'S' });
        b.extend_from_slice(&self.body);
        b.freeze()
    }

    pub fn decode(raw: &Bytes) -> Option<Entry> {
        let kind = match raw.first()? {
            b'J' => Kind::Json,
            b'S' => Kind::Sse,
            _ => return None,
        };
        Some(Entry {
            kind,
            body: raw.slice(1..),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    L1,
    L2,
    L3,
}

impl Tier {
    pub fn status(self) -> &'static str {
        match self {
            Tier::L1 => "HIT_L1",
            Tier::L2 => "HIT_L2",
            Tier::L3 => "HIT_L3",
        }
    }
}

pub struct TieredCache {
    l1: moka::sync::Cache<String, Bytes>,
    l2: Option<Arc<dyn CacheStore>>,
    pub settings: CacheSettings,
}

impl TieredCache {
    pub fn new(settings: CacheSettings, l2: Option<Arc<dyn CacheStore>>) -> Arc<Self> {
        let l1 = moka::sync::Cache::builder()
            .max_capacity(settings.l1_max_bytes)
            .weigher(|k: &String, v: &Bytes| u32::try_from(k.len() + v.len()).unwrap_or(u32::MAX))
            .time_to_live(Duration::from_secs(settings.l1_ttl_secs))
            .build();
        Arc::new(Self { l1, l2, settings })
    }

    pub async fn get(&self, key: &str) -> Option<(Entry, Tier)> {
        if let Some(e) = self.l1.get(key).and_then(|b| Entry::decode(&b)) {
            return Some((e, Tier::L1));
        }
        let raw = self.l2.as_ref()?.get(key).await?;
        let entry = Entry::decode(&raw)?;
        self.l1.insert(key.to_string(), raw);
        Some((entry, Tier::L2))
    }

    /// L1에는 즉시, L2에는 백그라운드로 적재한다(L2 장애가 응답을 막지 않는다).
    pub fn store(self: &Arc<Self>, key: String, entry: &Entry) {
        let raw = entry.encode();
        self.l1.insert(key.clone(), raw.clone());
        if self.l2.is_some() {
            let this = self.clone();
            tokio::spawn(async move {
                if let Some(l2) = &this.l2 {
                    l2.put(&key, raw, this.settings.l2_ttl_secs).await;
                }
            });
        }
    }
}

/// Valkey L2. 장애는 Miss/무시로 처리한다.
#[cfg(feature = "valkey")]
pub struct ValkeyCache {
    conn: ConnectionManager,
}

#[cfg(feature = "valkey")]
impl ValkeyCache {
    pub async fn connect(url: &str) -> redis::RedisResult<Self> {
        Ok(Self {
            conn: ConnectionManager::new(redis::Client::open(url)?).await?,
        })
    }
}

#[cfg(feature = "valkey")]
#[async_trait]
impl CacheStore for ValkeyCache {
    async fn get(&self, key: &str) -> Option<Bytes> {
        let mut c = self.conn.clone();
        match redis::cmd("GET").arg(key).query_async::<Option<Vec<u8>>>(&mut c).await {
            Ok(v) => v.map(Bytes::from),
            Err(e) => {
                tracing::warn!(error = %e, "cache L2 get failed");
                None
            }
        }
    }

    async fn put(&self, key: &str, value: Bytes, ttl_secs: u64) {
        let mut c = self.conn.clone();
        if let Err(e) = redis::cmd("SET")
            .arg(key)
            .arg(value.as_ref())
            .arg("EX")
            .arg(ttl_secs.max(1))
            .query_async::<()>(&mut c)
            .await
        {
            tracing::warn!(error = %e, "cache L2 put failed");
        }
    }
}

/// 테스트·개발용 인메모리 L2 (TTL 값을 기록만 한다).
#[derive(Default)]
pub struct MemoryCache {
    pub map: Mutex<HashMap<String, (Bytes, u64)>>,
}

#[async_trait]
impl CacheStore for MemoryCache {
    async fn get(&self, key: &str) -> Option<Bytes> {
        self.map.lock().unwrap().get(key).map(|(b, _)| b.clone())
    }
    async fn put(&self, key: &str, value: Bytes, ttl_secs: u64) {
        self.map.lock().unwrap().insert(key.to_string(), (value, ttl_secs));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(s: &str) -> Entry {
        Entry {
            kind: Kind::Json,
            body: Bytes::from(s.to_string()),
        }
    }

    async fn eventually(l2: &MemoryCache, key: &str) {
        for _ in 0..50 {
            if l2.map.lock().unwrap().contains_key(key) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("L2 적재 안 됨");
    }

    #[test]
    fn entry_roundtrip_and_rejects_garbage() {
        for kind in [Kind::Json, Kind::Sse] {
            let e = Entry {
                kind,
                body: Bytes::from_static(b"x"),
            };
            assert_eq!(Entry::decode(&e.encode()), Some(e));
        }
        assert_eq!(Entry::decode(&Bytes::from_static(b"?x")), None);
        assert_eq!(Entry::decode(&Bytes::new()), None);
    }

    #[tokio::test]
    async fn l1_hit_then_l2_hit_promotes_to_l1() {
        let l2 = Arc::new(MemoryCache::default());
        let a = TieredCache::new(CacheSettings::default(), Some(l2.clone()));
        assert!(a.get("k").await.is_none());
        a.store("k".into(), &entry("v"));
        assert_eq!(a.get("k").await.unwrap().1, Tier::L1);
        eventually(&l2, "k").await;
        assert_eq!(l2.map.lock().unwrap()["k"].1, CacheSettings::default().l2_ttl_secs);

        // 다른 레플리카(빈 L1): L2에서 적중 후 L1로 승격.
        let b = TieredCache::new(CacheSettings::default(), Some(l2));
        let (e, tier) = b.get("k").await.unwrap();
        assert_eq!((e, tier), (entry("v"), Tier::L2));
        assert_eq!(b.get("k").await.unwrap().1, Tier::L1);
    }

    #[tokio::test]
    async fn works_without_l2() {
        let c = TieredCache::new(CacheSettings::default(), None);
        c.store("k".into(), &entry("v"));
        assert_eq!(c.get("k").await.unwrap().1, Tier::L1);
    }
}
