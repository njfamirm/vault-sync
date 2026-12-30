use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Db(#[from] crate::server::db::DbError),
    #[error(transparent)]
    Api(#[from] crate::client::http::ApiError),
    #[error("path error: {0}")]
    Path(#[from] crate::core::path::PathError),
}

impl AppError {
    pub fn msg(message: impl Into<String>) -> Self {
        AppError::Message(message.into())
    }
}

pub type AppResult<T> = Result<T, AppError>;
