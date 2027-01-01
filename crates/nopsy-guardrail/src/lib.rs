//! 입출력 가드레일·멀티모달 미디어 검증. 설계: `DESIGN.md`.

pub mod guardrail;
pub mod media;
mod settings;

pub use guardrail::{Guardrail, guard_json, ml_from_settings};
pub use media::{DEFAULT_LIMITS, ImageInfo, MediaError, MediaPolicy, validate_images};
pub use settings::MlSettings;
