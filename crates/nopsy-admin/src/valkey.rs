//! Valkey 조회·Pub/Sub 추상화(`AdminValkey`)와 인메모리 `FakeValkey`.

use std::collections::{BTreeMap, HashMap};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use nopsy_common::{CIRCUIT_CHANNEL, CircuitEvent, HEALTH_KEY_PREFIX, NpuEndpointHealthSnapshot};
use redis::aio::ConnectionManager;
use tokio::sync::broadcast;

pub type BoxCircuitStream = Pin<Box<dyn Stream<Item = CircuitEvent> + Send>>;

#[derive(Debug, Clone)]
pub struct RawUsageEntry {
    pub tenant_id: String,
    pub key_id: String,
    pub date: String,
    pub fields: BTreeMap<String, u64>,
}

#[async_trait]
pub trait AdminValkey: Send + Sync {
    async fn scan_usage(&self) -> Result<Vec<RawUsageEntry>, String>;
    async fn key_inflight(&self, tenant_id: &str, key_id: &str, now_ms: u64) -> Result<u64, String>;
    async fn endpoint_snapshots(&self) -> Result<Vec<NpuEndpointHealthSnapshot>, String>;
    async fn subscribe_circuit(&self) -> Result<BoxCircuitStream, String>;
}

pub struct RealValkey {
    client: redis::Client,
    conn: ConnectionManager,
}

impl RealValkey {
    pub async fn connect(url: &str) -> Result<Self, String> {
        let client = redis::Client::open(url).map_err(|e| e.to_string())?;
        let conn = ConnectionManager::new(client.clone())
            .await
            .map_err(|e| e.to_string())?;
        Ok(Self { client, conn })
    }
}

fn parse_usage_key(key: &str) -> Option<(String, String, String)> {
    let rest = key.strip_prefix("nopsy:usage:")?;
    let (left, date) = rest.rsplit_once(':')?;
    let (tenant, key_id) = left.split_once(':')?;
    if tenant.is_empty() || key_id.is_empty() || date.len() != 8 {
        return None;
    }
    Some((tenant.to_string(), key_id.to_string(), date.to_string()))
}

#[async_trait]
impl AdminValkey for RealValkey {
    async fn scan_usage(&self) -> Result<Vec<RawUsageEntry>, String> {
        let mut conn = self.conn.clone();
        let mut keys: Vec<String> = Vec::new();
        let mut cursor: u64 = 0;
        loop {
            let (next, batch): (u64, Vec<String>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg("nopsy:usage:*")
                .arg("COUNT")
                .arg(200)
                .query_async(&mut conn)
                .await
                .map_err(|e| e.to_string())?;
            keys.extend(batch);
            cursor = next;
            if cursor == 0 {
                break;
            }
        }
        keys.sort();
        keys.dedup();
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            let Some((tenant_id, key_id, date)) = parse_usage_key(&k) else {
                continue;
            };
            let raw: HashMap<String, i64> = redis::cmd("HGETALL")
                .arg(&k)
                .query_async(&mut conn)
                .await
                .map_err(|e| e.to_string())?;
            let fields = raw
                .into_iter()
                .map(|(f, v)| (f, u64::try_from(v.max(0)).unwrap_or(0)))
                .collect();
            out.push(RawUsageEntry {
                tenant_id,
                key_id,
                date,
                fields,
            });
        }
        Ok(out)
    }

    async fn key_inflight(&self, tenant_id: &str, key_id: &str, now_ms: u64) -> Result<u64, String> {
        let mut conn = self.conn.clone();
        let zkey = format!("nopsy:quota:{tenant_id}:{key_id}:inflight");
        let min_excl = format!("({now_ms}");
        let count: u64 = redis::cmd("ZCOUNT")
            .arg(&zkey)
            .arg(&min_excl)
            .arg("+inf")
            .query_async(&mut conn)
            .await
            .map_err(|e| e.to_string())?;
        Ok(count)
    }

    async fn endpoint_snapshots(&self) -> Result<Vec<NpuEndpointHealthSnapshot>, String> {
        let mut conn = self.conn.clone();
        let pattern = format!("{HEALTH_KEY_PREFIX}*");
        let mut keys: Vec<String> = Vec::new();
        let mut cursor: u64 = 0;
        loop {
            let (next, batch): (u64, Vec<String>) = redis::cmd("SCAN")
                .arg(cursor)
                .arg("MATCH")
                .arg(&pattern)
                .arg("COUNT")
                .arg(200)
                .query_async(&mut conn)
                .await
                .map_err(|e| e.to_string())?;
            keys.extend(batch);
            cursor = next;
            if cursor == 0 {
                break;
            }
        }
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let values: Vec<Option<String>> = redis::cmd("MGET")
            .arg(&keys)
            .query_async(&mut conn)
            .await
            .map_err(|e| e.to_string())?;
        Ok(values
            .into_iter()
            .flatten()
            .filter_map(|v| serde_json::from_str(&v).ok())
            .collect())
    }

    async fn subscribe_circuit(&self) -> Result<BoxCircuitStream, String> {
        let mut ps = self.client.get_async_pubsub().await.map_err(|e| e.to_string())?;
        ps.subscribe(CIRCUIT_CHANNEL).await.map_err(|e| e.to_string())?;
        let stream = ps.into_on_message().filter_map(|msg| async move {
            msg.get_payload::<String>()
                .ok()
                .and_then(|p| serde_json::from_str::<CircuitEvent>(&p).ok())
        });
        Ok(Box::pin(stream))
    }
}

#[derive(Default)]
struct FakeInner {
    usage: BTreeMap<(String, String, String), BTreeMap<String, u64>>,
    /// (tenant_id, key_id) -> Vec<(request_id, expires_at_ms)>
    inflight: HashMap<(String, String), Vec<(String, u64)>>,
    snapshots: Vec<NpuEndpointHealthSnapshot>,
}

/// 외부 데몬 없이 단독 실행되는 인메모리 Valkey 대역.
#[derive(Clone)]
pub struct FakeValkey {
    inner: Arc<Mutex<FakeInner>>,
    tx: broadcast::Sender<CircuitEvent>,
}

impl Default for FakeValkey {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            inner: Arc::new(Mutex::new(FakeInner::default())),
            tx,
        }
    }
}

impl FakeValkey {
    pub fn set_usage(&self, tenant: &str, key_id: &str, date: &str, fields: &[(&str, u64)]) {
        let mut g = self.inner.lock().unwrap();
        let entry = g.usage.entry((tenant.into(), key_id.into(), date.into())).or_default();
        for (k, v) in fields {
            entry.insert((*k).into(), *v);
        }
    }

    pub fn add_inflight(&self, tenant: &str, key_id: &str, req_id: &str, expires_at_ms: u64) {
        let mut g = self.inner.lock().unwrap();
        g.inflight
            .entry((tenant.into(), key_id.into()))
            .or_default()
            .push((req_id.into(), expires_at_ms));
    }

    pub fn set_snapshots(&self, snaps: Vec<NpuEndpointHealthSnapshot>) {
        self.inner.lock().unwrap().snapshots = snaps;
    }

    pub fn publish_circuit(&self, ev: CircuitEvent) {
        let _ = self.tx.send(ev);
    }
}

#[async_trait]
impl AdminValkey for FakeValkey {
    async fn scan_usage(&self) -> Result<Vec<RawUsageEntry>, String> {
        let g = self.inner.lock().unwrap();
        Ok(g.usage
            .iter()
            .map(|((t, k, d), f)| RawUsageEntry {
                tenant_id: t.clone(),
                key_id: k.clone(),
                date: d.clone(),
                fields: f.clone(),
            })
            .collect())
    }

    async fn key_inflight(&self, tenant_id: &str, key_id: &str, now_ms: u64) -> Result<u64, String> {
        let g = self.inner.lock().unwrap();
        let n = g
            .inflight
            .get(&(tenant_id.to_string(), key_id.to_string()))
            .map(|v| v.iter().filter(|(_, exp)| *exp > now_ms).count() as u64)
            .unwrap_or(0);
        Ok(n)
    }

    async fn endpoint_snapshots(&self) -> Result<Vec<NpuEndpointHealthSnapshot>, String> {
        Ok(self.inner.lock().unwrap().snapshots.clone())
    }

    async fn subscribe_circuit(&self) -> Result<BoxCircuitStream, String> {
        let rx = self.tx.subscribe();
        let stream = futures::stream::unfold(rx, |mut rx| async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => return Some((ev, rx)),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        });
        Ok(Box::pin(stream))
    }
}
