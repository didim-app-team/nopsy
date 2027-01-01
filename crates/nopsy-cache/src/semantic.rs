//! M4.2 L3 시맨틱 캐시: 임베딩 → `VectorStore` 근접 검색 → 본문 blob(L2) 조회 (ARCHITECTURE.md §3.3).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use nopsy_common::{CacheStore, Embedder, VectorEntry, VectorStore};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::Clock;
use super::policy::SemanticQuery;
use super::store::Entry;

fn d_threshold() -> f32 {
    0.94
}
fn d_ttl() -> u64 {
    3600
}
fn d_max_entries() -> usize {
    10_000
}
fn d_embed_timeout() -> u64 {
    100
}

#[derive(Debug, Clone, Deserialize)]
pub struct SemanticSettings {
    #[serde(default = "d_threshold")]
    pub similarity_threshold: f32,
    /// 벡터 엔트리·본문 blob 수명(초).
    #[serde(default = "d_ttl")]
    pub l3_ttl_secs: u64,
    #[serde(default = "d_max_entries")]
    pub max_entries: usize,
    /// 질의 임베딩 예산(ms). 초과·오류는 L3 Miss.
    #[serde(default = "d_embed_timeout")]
    pub embed_timeout_ms: u64,
}

impl Default for SemanticSettings {
    fn default() -> Self {
        Self {
            similarity_threshold: d_threshold(),
            l3_ttl_secs: d_ttl(),
            max_entries: d_max_entries(),
            embed_timeout_ms: d_embed_timeout(),
        }
    }
}

/// `cache.semantic` 설정: 공통 설정 + ONNX 임베딩 모델 위치(`ml-onnx` feature 필요).
#[derive(Debug, Clone, Deserialize)]
pub struct SemanticConfig {
    #[serde(flatten)]
    pub settings: SemanticSettings,
    pub onnxruntime_lib: String,
    pub model_path: String,
    pub tokenizer_path: String,
    #[serde(default = "d_max_tokens")]
    pub max_tokens: usize,
    /// E5 계열은 질의에 `query: ` 접두사가 필요하다.
    #[serde(default)]
    pub query_prefix: String,
    #[serde(default = "d_sessions")]
    pub sessions: usize,
}

fn d_max_tokens() -> usize {
    256
}
fn d_sessions() -> usize {
    2
}

struct Stored {
    namespace_hash: String,
    expires_at_unix_ms: u64,
    response_ref: String,
    /// L2 정규화된 벡터.
    unit: Vec<f32>,
}

fn normalize(v: &[f32]) -> Option<Vec<f32>> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    (norm > 0.0 && norm.is_finite()).then(|| v.iter().map(|x| x / norm).collect())
}

/// 프로세스 내 평면(brute-force) 코사인 검색. 상한 초과 시 가장 오래된 엔트리부터 교체한다.
pub struct InMemoryVectorStore {
    entries: Mutex<VecDeque<Stored>>,
    max_entries: usize,
    deleted: AtomicUsize,
}

impl InMemoryVectorStore {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: Mutex::new(VecDeque::new()),
            max_entries: max_entries.max(1),
            deleted: AtomicUsize::new(0),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `delete`로 제거된 엔트리 수(만료 본문 정리 관측용).
    pub fn deleted(&self) -> usize {
        self.deleted.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl VectorStore for InMemoryVectorStore {
    async fn upsert(&self, e: VectorEntry) {
        let Some(unit) = normalize(&e.embedding) else {
            return;
        };
        let mut q = self.entries.lock().unwrap();
        q.retain(|s| !(s.namespace_hash == e.namespace_hash && s.response_ref == e.response_ref));
        q.push_back(Stored {
            namespace_hash: e.namespace_hash,
            expires_at_unix_ms: e.expires_at_unix_ms,
            response_ref: e.response_ref,
            unit,
        });
        while q.len() > self.max_entries {
            q.pop_front();
        }
    }

    async fn search(&self, ns: &str, query: &[f32], min_similarity: f32, now_ms: u64) -> Option<String> {
        let unit = normalize(query)?;
        let q = self.entries.lock().unwrap();
        q.iter()
            .filter(|s| s.namespace_hash == ns && s.expires_at_unix_ms > now_ms && s.unit.len() == unit.len())
            .map(|s| (s.unit.iter().zip(&unit).map(|(a, b)| a * b).sum::<f32>(), s))
            .filter(|(sim, _)| *sim >= min_similarity)
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, s)| s.response_ref.clone())
    }

    async fn delete(&self, response_ref: &str) {
        let mut q = self.entries.lock().unwrap();
        let before = q.len();
        q.retain(|s| s.response_ref != response_ref);
        self.deleted.fetch_add(before - q.len(), Ordering::SeqCst);
    }
}

/// 설정으로 L3를 구성한다. 임베딩은 `ml-onnx` feature가 필요하고 본문 blob은 `blobs`(Valkey L2)에 둔다.
pub fn from_config(
    cfg: &SemanticConfig,
    blobs: Arc<dyn CacheStore>,
    clock: Clock,
) -> Result<Arc<SemanticCache>, String> {
    #[cfg(feature = "ml-onnx")]
    {
        let embedder = Arc::new(super::onnx_embed::OrtEmbedder::load(cfg)?);
        let store = Arc::new(InMemoryVectorStore::new(cfg.settings.max_entries));
        Ok(Arc::new(SemanticCache::new(
            store,
            embedder,
            blobs,
            cfg.settings.clone(),
            clock,
        )))
    }
    #[cfg(not(feature = "ml-onnx"))]
    {
        let _ = (cfg, blobs, clock);
        Err("cache.semantic requires building nopsy-cache with `--features ml-onnx`".to_string())
    }
}

/// 미리 정한 텍스트 → 벡터 표(테스트·개발용). 표에 없는 텍스트는 오류.
pub struct StaticEmbedder(HashMap<String, Vec<f32>>);

impl StaticEmbedder {
    pub fn new(map: HashMap<String, Vec<f32>>) -> Self {
        Self(map)
    }
}

#[async_trait]
impl Embedder for StaticEmbedder {
    async fn embed(&self, text: &str) -> Result<Vec<f32>, String> {
        self.0.get(text).cloned().ok_or_else(|| "unknown text".to_string())
    }
}

pub enum Lookup {
    Hit(Entry),
    /// 미적중. 임베딩이 있으면 응답 적재 때 재사용한다.
    Miss(Option<Vec<f32>>),
}

pub struct SemanticCache {
    store: Arc<dyn VectorStore>,
    embedder: Arc<dyn Embedder>,
    blobs: Arc<dyn CacheStore>,
    pub settings: SemanticSettings,
    clock: Clock,
}

fn blob_ref(raw: &Bytes) -> String {
    let h: String = Sha256::digest(raw).iter().map(|b| format!("{b:02x}")).collect();
    format!("nopsy:cache:blob:{h}")
}

impl SemanticCache {
    pub fn new(
        store: Arc<dyn VectorStore>,
        embedder: Arc<dyn Embedder>,
        blobs: Arc<dyn CacheStore>,
        settings: SemanticSettings,
        clock: Clock,
    ) -> Self {
        Self {
            store,
            embedder,
            blobs,
            settings,
            clock,
        }
    }

    pub async fn lookup(&self, q: &SemanticQuery) -> Lookup {
        let budget = Duration::from_millis(self.settings.embed_timeout_ms);
        let embedding = match tokio::time::timeout(budget, self.embedder.embed(&q.text)).await {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "semantic cache embedding failed");
                return Lookup::Miss(None);
            }
            Err(_) => {
                tracing::warn!("semantic cache embedding timed out");
                return Lookup::Miss(None);
            }
        };
        let now = (self.clock)();
        if let Some(r) = self
            .store
            .search(&q.ns, &embedding, self.settings.similarity_threshold, now)
            .await
        {
            if let Some(entry) = self.blobs.get(&r).await.and_then(|b| Entry::decode(&b)) {
                return Lookup::Hit(entry);
            }
            // 본문 TTL이 먼저 만료된 stale 엔트리: Miss로 처리하고 백그라운드에서 정리한다.
            let store = self.store.clone();
            tokio::spawn(async move { store.delete(&r).await });
        }
        Lookup::Miss(Some(embedding))
    }

    /// 본문 blob과 벡터 엔트리를 백그라운드로 적재한다.
    pub fn spawn_store(self: &Arc<Self>, ns: String, model_alias: String, embedding: Vec<f32>, entry: &Entry) {
        let raw = entry.encode();
        let this = self.clone();
        tokio::spawn(async move {
            let now = (this.clock)();
            let response_ref = blob_ref(&raw);
            this.blobs.put(&response_ref, raw, this.settings.l3_ttl_secs).await;
            this.store
                .upsert(VectorEntry {
                    namespace_hash: ns,
                    model_alias,
                    created_at_unix_ms: now,
                    expires_at_unix_ms: now + this.settings.l3_ttl_secs * 1000,
                    response_ref,
                    embedding,
                })
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(ns: &str, r: &str, v: Vec<f32>, exp: u64) -> VectorEntry {
        VectorEntry {
            namespace_hash: ns.into(),
            model_alias: "m".into(),
            created_at_unix_ms: 0,
            expires_at_unix_ms: exp,
            response_ref: r.into(),
            embedding: v,
        }
    }

    #[tokio::test]
    async fn search_filters_namespace_expiry_and_threshold_and_picks_best() {
        let s = InMemoryVectorStore::new(10);
        s.upsert(entry("a", "r1", vec![1.0, 0.0], 100)).await;
        s.upsert(entry("a", "r2", vec![0.9, 0.436], 100)).await; // cos ≈ 0.9 vs [1,0]
        s.upsert(entry("b", "rb", vec![1.0, 0.0], 100)).await;
        s.upsert(entry("a", "old", vec![1.0, 0.0], 50)).await;
        // now=60: `old`(만료 50)는 제외되고 가장 유사한 r1이 선택된다.
        assert_eq!(s.search("a", &[1.0, 0.0], 0.94, 60).await.as_deref(), Some("r1"));
        assert_eq!(s.search("a", &[0.9, 0.436], 0.99, 60).await.as_deref(), Some("r2"));
        assert_eq!(s.search("a", &[0.0, 1.0], 0.94, 10).await, None, "임계값 미달");
        assert_eq!(s.search("zzz", &[1.0, 0.0], 0.5, 10).await, None, "네임스페이스 격리");
        // 만료(`expires_at > now`): now=100이면 전부 제외.
        assert_eq!(s.search("a", &[1.0, 0.0], 0.5, 100).await, None);
        assert_eq!(s.search("a", &[1.0], 0.5, 10).await, None, "차원 불일치");
    }

    #[tokio::test]
    async fn upsert_replaces_same_ref_caps_capacity_and_rejects_zero_vectors() {
        let s = InMemoryVectorStore::new(2);
        s.upsert(entry("a", "r1", vec![1.0, 0.0], 100)).await;
        s.upsert(entry("a", "r1", vec![0.0, 1.0], 100)).await;
        assert_eq!(s.len(), 1);
        assert_eq!(s.search("a", &[0.0, 1.0], 0.9, 0).await.as_deref(), Some("r1"));
        s.upsert(entry("a", "r2", vec![1.0, 1.0], 100)).await;
        s.upsert(entry("a", "r3", vec![1.0, 2.0], 100)).await;
        assert_eq!(s.len(), 2, "상한 초과 시 오래된 항목 제거");
        assert_eq!(s.search("a", &[0.0, 1.0], 0.99, 0).await, None, "r1이 밀려남");
        s.upsert(entry("a", "z", vec![0.0, 0.0], 100)).await;
        assert_eq!(s.len(), 2);
        s.delete("r2").await;
        assert_eq!((s.len(), s.deleted()), (1, 1));
    }
}
