use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("backend error: {0}")]
    Backend(String),

    #[error("repository '{0}' not found")]
    RepoNotFound(String),

    #[error("repository '{0}' already exists")]
    RepoAlreadyExists(String),

    #[error("package '{0}' not found")]
    PackageNotFound(String),

    #[error("transaction plan '{0}' not found (it may have been committed already)")]
    PlanNotFound(String),

    #[error("{0}")]
    Privileges(String),

    #[error("{0}")]
    Update(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

impl Error {
    /// Process exit code: zypper reports unknown capabilities as 104.
    pub fn exit_code(&self) -> u8 {
        match self {
            Error::PackageNotFound(_) => 104,
            Error::Privileges(_) => 5,
            _ => 1,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
