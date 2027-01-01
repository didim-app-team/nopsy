//! Nopsy 2단 라우팅. 설계: `DESIGN.md`.

pub mod affinity;
pub mod catalog;
pub mod endpoints;

#[cfg(feature = "health")]
pub mod health;
#[cfg(feature = "health")]
pub mod health_router;
#[cfg(feature = "health")]
pub mod valkey_sync;
