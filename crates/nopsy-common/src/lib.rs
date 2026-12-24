//! Nopsy 공유 도메인 타입과 플러그인 trait. 설계: `DESIGN.md`.

pub mod key;
pub mod model;
pub mod request;
pub mod traits;

pub use key::VirtualKey;
pub use model::{MmLimits, Modality, ModelSpec, Task};
pub use request::{CanonicalRequest, Protocol, detect_modalities};
pub use traits::*;
