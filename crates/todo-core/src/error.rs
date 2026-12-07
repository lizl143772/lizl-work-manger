use thiserror::Error;

#[derive(Error, Debug)]
pub enum TodoError {
    #[error("Database error: {0}")]
    DatabaseError(#[from] rusqlite::Error),

    #[error("Validation error: {0}")]
    ValidationError(String),

    #[error("Not found: {0}")]
    NotFound(String),

    #[error("Conflict: {0}")]
    Conflict(String),

    /// 乐观并发校验失败：调用方持有的 revision 已过期。
    #[error("Stale revision: {0}")]
    StaleRevision(String),
}

pub type Result<T> = std::result::Result<T, TodoError>;
