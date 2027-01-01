use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use nopsy_common::{QuotaError, RouteError};
use serde_json::json;

/// OpenAI 형식 오류 응답.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub kind: &'static str,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, kind: &'static str, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            kind,
            code,
            message: message.into(),
        }
    }
    pub fn unauthorized(msg: &str) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "authentication_error", "invalid_api_key", msg)
    }
    pub fn forbidden(msg: String) -> Self {
        Self::new(StatusCode::FORBIDDEN, "permission_error", "model_not_allowed", msg)
    }
    pub fn forbidden_code(code: &'static str, msg: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, "permission_error", code, msg)
    }
    pub fn bad_request(code: &'static str, msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request_error", code, msg)
    }
    pub fn no_endpoint(model: &str) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "server_error",
            "no_healthy_endpoint",
            format!("no healthy endpoint for {model}"),
        )
    }
    pub fn upstream(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "server_error", "upstream_error", msg)
    }
}

impl From<QuotaError> for ApiError {
    fn from(e: QuotaError) -> Self {
        let (status, kind, code) = match e {
            QuotaError::Rpm => (StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", "rpm_limit"),
            QuotaError::Tpm => (StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", "tpm_limit"),
            QuotaError::Inflight => (StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", "inflight_limit"),
            QuotaError::DailyBudget => (
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_error",
                "daily_budget_exceeded",
            ),
            QuotaError::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "server_error",
                "quota_backend_unavailable",
            ),
        };
        Self::new(status, kind, code, e.to_string())
    }
}

impl From<crate::media::MediaError> for ApiError {
    fn from(e: crate::media::MediaError) -> Self {
        use crate::media::MediaError::*;
        match e {
            HostNotAllowed(m) => Self::forbidden_code("image_host_not_allowed", format!("image URL not allowed: {m}")),
            BlockedAddress(m) => Self::forbidden_code(
                "image_address_blocked",
                format!("image host resolves to a blocked address: {m}"),
            ),
            InvalidUrl(m) => Self::bad_request("invalid_image_url", m),
            UnsupportedImageType(m) => Self::bad_request("unsupported_image_type", m),
            CorruptImage => Self::bad_request("invalid_image", "image header is corrupt or truncated"),
            TooManyImages { max } => Self::bad_request("too_many_images", format!("at most {max} images per request")),
            TooLarge { max } => Self::bad_request("image_too_large", format!("image exceeds {max} bytes")),
            TooManyPixels { max } => {
                Self::bad_request("image_resolution_too_large", format!("image exceeds {max} pixels"))
            }
            Fetch(m) => Self::bad_request("image_fetch_failed", m),
            UnsupportedAudio(m) => Self::bad_request("unsupported_audio", m),
        }
    }
}

impl From<RouteError> for ApiError {
    fn from(e: RouteError) -> Self {
        match e {
            RouteError::UnknownModel(_) => Self::new(
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                "model_not_found",
                e.to_string(),
            ),
            RouteError::TaskMismatch { .. } | RouteError::UnsupportedModality(_) => {
                Self::bad_request("unsupported_task_or_modality", e.to_string())
            }
            RouteError::ContextLengthExceeded(_) => Self::bad_request("context_length_exceeded", e.to_string()),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = json!({"error": {"message": self.message, "type": self.kind, "code": self.code}});
        (self.status, Json(body)).into_response()
    }
}
