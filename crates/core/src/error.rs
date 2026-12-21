use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudioError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
    #[serde(default)]
    pub retryable: bool,
}

impl StudioError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            guidance: None,
            retryable: false,
        }
    }
    pub fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }
    pub fn guidance(mut self, guidance: impl Into<String>) -> Self {
        self.guidance = Some(guidance.into());
        self
    }
    pub fn validation(message: impl Into<String>) -> Self {
        Self::new("validation_error", message)
    }
    pub fn not_found(what: impl Into<String>) -> Self {
        Self::new("not_found", format!("{} was not found", what.into()))
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("internal_error", message)
    }
}

impl fmt::Display for StudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}
impl std::error::Error for StudioError {}

impl From<serde_json::Error> for StudioError {
    fn from(e: serde_json::Error) -> Self {
        Self::new("json_error", e.to_string())
    }
}
impl From<std::io::Error> for StudioError {
    fn from(e: std::io::Error) -> Self {
        Self::new("io_error", e.to_string())
    }
}
impl From<rusqlite::Error> for StudioError {
    fn from(e: rusqlite::Error) -> Self {
        Self::new("database_error", e.to_string())
    }
}
impl From<reqwest::Error> for StudioError {
    fn from(e: reqwest::Error) -> Self {
        Self::new("http_error", e.to_string()).retryable(e.is_timeout() || e.is_connect())
    }
}
impl From<tokio::task::JoinError> for StudioError {
    fn from(e: tokio::task::JoinError) -> Self {
        Self::new("task_error", e.to_string())
    }
}

pub type StudioResult<T> = Result<T, StudioError>;
