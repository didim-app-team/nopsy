//! 관리 API 오류 응답 형식(ARCHITECTURE.md §3.11).

use axum::{
    Json,
    extract::{FromRequest, Request, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub details: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

#[derive(Debug, Clone)]
pub enum AdminError {
    Unauthorized(String),
    BadRequest(String),
    ValidationFailed { message: String, details: Vec<String> },
    NotFound(String),
    Conflict(String),
    Unavailable(String),
}

impl AdminError {
    pub fn validation(details: Vec<String>) -> Self {
        let message = if details.is_empty() {
            "validation failed".to_string()
        } else {
            details.join("; ")
        };
        Self::ValidationFailed { message, details }
    }
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        let (status, code, message, details) = match self {
            Self::Unauthorized(m) => (StatusCode::UNAUTHORIZED, "unauthorized", m, Vec::new()),
            Self::BadRequest(m) => (StatusCode::BAD_REQUEST, "bad_request", m, Vec::new()),
            Self::ValidationFailed { message, details } => {
                (StatusCode::BAD_REQUEST, "validation_failed", message, details)
            }
            Self::NotFound(m) => (StatusCode::NOT_FOUND, "not_found", m, Vec::new()),
            Self::Conflict(m) => (StatusCode::CONFLICT, "conflict", m, Vec::new()),
            Self::Unavailable(m) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable", m, Vec::new()),
        };
        (
            status,
            Json(ErrorEnvelope {
                error: ErrorBody {
                    code: code.to_string(),
                    message,
                    details,
                },
            }),
        )
            .into_response()
    }
}

/// JSON 파싱·타입 불일치(422)도 계약된 `400 validation_failed` 봉투로 반환하는 추출기.
pub struct AdminJson<T>(pub T);

impl<S, T> FromRequest<S> for AdminJson<T>
where
    S: Send + Sync,
    Json<T>: FromRequest<S, Rejection = JsonRejection>,
{
    type Rejection = AdminError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(Self(v)),
            Err(rej) => {
                let msg = rej.body_text();
                Err(AdminError::ValidationFailed {
                    message: msg.clone(),
                    details: vec![msg],
                })
            }
        }
    }
}
