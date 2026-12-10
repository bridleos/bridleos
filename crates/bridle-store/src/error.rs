use thiserror::Error;

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("libSQL error: {0}")]
    Libsql(#[from] libsql::Error),

    #[error("JSON serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid capability string stored in database: '{0}'")]
    InvalidCapability(String),

    #[error("not found: {0}")]
    NotFound(String),
}
