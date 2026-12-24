//! 노드 텔레메트리 수집기. 설계는 `../DESIGN.md` 참조.

pub mod collector;
pub mod config;
pub mod exporter;
pub mod kube_pods;
pub mod podres;
pub mod pods;
pub mod publisher;
pub mod rsmd;
pub mod vllm;

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
