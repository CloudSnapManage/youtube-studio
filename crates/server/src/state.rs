use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Instant;
use studio_core::{AppPaths, StudioError};
use studio_db::Database;
use studio_workflow::Engine;

pub struct AppState {
    pub paths: AppPaths,
    pub db: Arc<Database>,
    pub engine: Arc<Engine>,
    pub token: String,
    pub port: u16,
    pub started_at: Instant,
    pub started_at_rfc3339: String,
    pub shutdown_tx: tokio::sync::watch::Sender<bool>,
}

pub struct ApiError(pub StudioError);

impl From<StudioError> for ApiError {
    fn from(e: StudioError) -> Self {
        ApiError(e)
    }
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        ApiError(StudioError::from(e))
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(e: serde_json::Error) -> Self {
        ApiError(StudioError::from(e))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let e = self.0;
        let status = match e.code.as_str() {
            "not_found" => StatusCode::NOT_FOUND,
            "validation_error" => StatusCode::BAD_REQUEST,
            "unauthorized" => StatusCode::UNAUTHORIZED,
            "hermes_sender_not_allowed" => StatusCode::FORBIDDEN,
            "conflict" | "job_not_running" => StatusCode::CONFLICT,
            "approval_artifacts_missing" | "publishing_approval_invalid" => StatusCode::PRECONDITION_FAILED,
            c if c.starts_with("opencode_auth") || c.starts_with("youtube_auth") => StatusCode::UNAUTHORIZED,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = json!({
            "error": {
                "code": e.code,
                "message": e.message,
                "guidance": e.guidance,
                "retryable": e.retryable,
            }
        });
        (status, Json(body)).into_response()
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

pub fn ok<T: serde::Serialize>(value: T) -> Json<Value> {
    Json(serde_json::to_value(value).unwrap_or(Value::Null))
}
