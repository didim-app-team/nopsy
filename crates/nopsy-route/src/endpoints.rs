use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use nopsy_common::{CanonicalRequest, Endpoint, EndpointRouter, ModelSpec, Picked};

/// 모델별 정적 엔드포인트 라운드로빈 (헬스 인식 라우터는 `health_router`).
pub struct StaticEndpointRouter {
    by_model: HashMap<String, Vec<Endpoint>>,
    counter: AtomicUsize,
}

impl StaticEndpointRouter {
    pub fn new(entries: Vec<(String, Vec<Endpoint>)>) -> Self {
        Self {
            by_model: entries.into_iter().collect(),
            counter: AtomicUsize::new(0),
        }
    }
}

impl EndpointRouter for StaticEndpointRouter {
    fn pick(&self, model: &ModelSpec, _req: &CanonicalRequest) -> Option<Picked> {
        let eps = self.by_model.get(&model.name).filter(|e| !e.is_empty())?;
        let endpoint = eps[self.counter.fetch_add(1, Ordering::Relaxed) % eps.len()].clone();
        Some(Picked {
            endpoint,
            guard: None,
            mode: "static",
            prefix_hash: None,
        })
    }
}
