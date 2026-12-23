use thiserror::Error;

/// Errors emitted by `fasttext-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Tantivy index error: {0}")]
    Tantivy(#[from] tantivy::TantivyError),

    #[error("Tantivy directory error: {0}")]
    OpenDirectory(#[from] tantivy::directory::error::OpenDirectoryError),

    #[error("Tantivy query parse error: {0}")]
    QueryParse(#[from] tantivy::query::QueryParserError),

    #[error("SQLite metadata error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Invalid index path: {0}")]
    InvalidPath(String),
}

pub type CoreResult<T> = Result<T, CoreError>;
