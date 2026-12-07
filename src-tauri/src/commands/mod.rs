pub mod app_cmd;
pub mod integration_cmd;
pub mod password_cmd;
pub mod project_cmd;
pub mod task_cmd;

use serde::Serialize;
use todo_core::{ServiceError, TodoError};

#[derive(Serialize)]
pub struct CommandError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
}

impl From<TodoError> for CommandError {
    fn from(err: TodoError) -> Self {
        let (code, message) = match &err {
            TodoError::ValidationError(msg) => ("VALIDATION_ERROR", msg.clone()),
            TodoError::NotFound(msg) => ("NOT_FOUND", msg.clone()),
            TodoError::Conflict(msg) => ("CONFLICT", msg.clone()),
            TodoError::StaleRevision(msg) => ("STALE_REVISION", msg.clone()),
            TodoError::DatabaseError(e) => ("STORAGE_ERROR", e.to_string()),
        };
        CommandError {
            code: code.to_string(),
            message,
            retryable: false,
            operation_id: None,
            next_action: None,
        }
    }
}

impl From<ServiceError> for CommandError {
    fn from(err: ServiceError) -> Self {
        CommandError {
            code: err.code,
            message: err.message,
            retryable: err.retryable,
            operation_id: err.operation_id,
            next_action: err.next_action,
        }
    }
}

pub type CommandResult<T> = std::result::Result<T, CommandError>;
