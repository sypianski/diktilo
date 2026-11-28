//! Wspólny typ błędu szkieletu.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    /// Funkcjonalność jeszcze nie zaimplementowana (szkielet).
    #[error("nie zaimplementowano: {0}")]
    NotImplemented(&'static str),
    #[error("błąd konfiguracji: {0}")]
    Config(String),
    /// Błąd streamingu realtime (handshake, WebSocket, błąd serwera, timeout).
    #[error("realtime: {0}")]
    Realtime(String),
    /// Błąd zapytania HTTP (np. batch `/v1/audio/transcriptions`).
    #[error("http: {0}")]
    Http(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Błąd walidacji jednego pola (config, tryb, cel zapisu) — dla GUI (TASK-47).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FieldError {
    /// Nazwa pola, np. `speaches_url`, `modes[wklej].name`, `targets[notatki].directory`.
    pub field: String,
    /// Komunikat po polsku.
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

/// Błąd komendy API rdzenia (TASK-47), serializowalny dla okna.
#[derive(Debug, Clone, PartialEq, Eq, Error, serde::Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum CommandError {
    /// Dane nie przeszły walidacji — lista błędów pól.
    #[error("niepoprawne dane: {}", .0.iter().map(|e| format!("{}: {}", e.field, e.message)).collect::<Vec<_>>().join("; "))]
    Invalid(Vec<FieldError>),
    /// Nie ma takiego obiektu (tryb, cel zapisu, wpis historii).
    #[error("nie znaleziono: {0}")]
    NotFound(String),
    /// Demon nie jest podłączony do rdzenia (brak kanału sterowania).
    #[error("demon dyktowania nie działa")]
    NotRunning,
    /// Inny błąd (wejście/wyjście, parsowanie).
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
