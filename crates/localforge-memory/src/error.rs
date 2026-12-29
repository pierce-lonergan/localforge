use thiserror::Error;

pub type Result<T> = std::result::Result<T, MemoryError>;

#[derive(Debug, Error)]
pub enum MemoryError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("blocked by the trust rules: {0}")]
    Trust(String),
    #[error("the user removed this note, so it is not saved again")]
    Forgotten,
    #[error(
        "this store was built with embedder '{stored}', but '{requested}' was requested; \
         vectors from different embedders cannot be compared"
    )]
    EmbedderMismatch { stored: String, requested: String },
    #[error("embedding failed: {0}")]
    Embedding(String),
}
