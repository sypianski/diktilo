//! Shared error type of the skeleton.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    /// Functionality not implemented yet (skeleton).
    #[error("nie zaimplementowano: {0}")]
    NotImplemented(&'static str),
    #[error("błąd konfiguracji: {0}")]
    Config(String),
    /// Realtime streaming error (handshake, WebSocket, server error, timeout).
    #[error("realtime: {0}")]
    Realtime(String),
    /// HTTP request error (e.g. batch `/v1/audio/transcriptions`).
    #[error("http: {0}")]
    Http(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Validation error of a single field (config, mode, save target) — for the GUI (TASK-47).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FieldError {
    /// Field name, e.g. `speaches_url`, `modes[wklej].name`, `targets[notatki].directory`.
    pub field: String,
    /// Message in Polish.
    pub message: String,
}

impl FieldError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

/// Error of a core API command (TASK-47), serializable for the window.
#[derive(Debug, Clone, PartialEq, Eq, Error, serde::Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum CommandError {
    /// The data failed validation — a list of field errors.
    #[error("niepoprawne dane: {}", .0.iter().map(|e| format!("{}: {}", e.field, e.message)).collect::<Vec<_>>().join("; "))]
    Invalid(Vec<FieldError>),
    /// No such object (mode, save target, history entry).
    #[error("nie znaleziono: {0}")]
    NotFound(String),
    /// The daemon is not connected to the core (no control channel).
    #[error("demon dyktowania nie działa")]
    NotRunning,
    /// Another error (I/O, parsing).
    #[error("{0}")]
    Failed(String),
}

impl From<Error> for CommandError {
    fn from(e: Error) -> Self {
        CommandError::Failed(e.to_string())
    }
}

impl From<std::io::Error> for CommandError {
    fn from(e: std::io::Error) -> Self {
        CommandError::Failed(e.to_string())
    }
}
