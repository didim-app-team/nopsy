//! Nopsy 공유 도메인 타입과 플러그인 trait. 설계: `DESIGN.md`.

pub mod health;
pub mod key;
pub mod model;
pub mod request;
pub mod traits;

pub use health::{
    AllocatedDevice, CIRCUIT_CHANNEL, CircuitEvent, ClassifyConfig, DeviceStatus, HEALTH_KEY_PREFIX, HEALTH_TTL_SECS,
    NpuEndpointHealthSnapshot, RecoveryMachine, RoutingState, ServingRole, classify,
};
pub use key::VirtualKey;
pub use model::{
    MmLimits, Modality, ModelSpec, Rule, RuleWhen, Target, Task, VirtualModel, VirtualModelsFile, validate_catalog,
};
pub use request::{CanonicalRequest, Protocol, RoutingInfo, detect_modalities};
pub use traits::*;
