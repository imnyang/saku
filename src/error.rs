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

    /// A missing capability/package/patch/source package reported by a
    /// backend, preserving the backend's diagnostic text.
    #[error("backend error: {0}")]
    NotFound(String),

    /// Invalid command arguments (zypper exit code 3).
    #[error("backend error: {0}")]
    InvalidArgs(String),

    /// An error reported by libzypp or repository handling (exit code 4).
    #[error("backend error: {0}")]
    Zypp(String),

    /// A backend-reported duplicate item (exit code 4).
    #[error("backend error: {0}")]
    AlreadyExists(String),

    /// A transaction commit failed (exit code 8).
    #[error("backend error: {0}")]
    CommitFailed(String),

    /// Insufficient privileges for the operation (exit code 5).
    #[error("{0}")]
    Privileges(String),

    /// No (enabled) repositories are defined (exit code 6).
    #[error("{0}")]
    NoRepos(String),

    #[error("transaction plan '{0}' not found (it may have been committed already)")]
    PlanNotFound(String),

    #[error("{0}")]
    Update(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

impl Error {
    /// Process exit code following zypper's exit code contract.
    pub fn exit_code(&self) -> u8 {
        match self {
            Error::InvalidArgs(_) | Error::RepoNotFound(_) => 3,
            Error::Zypp(_) | Error::RepoAlreadyExists(_) | Error::AlreadyExists(_) => 4,
            Error::Privileges(_) => 5,
            Error::NoRepos(_) => 6,
            Error::CommitFailed(_) => 8,
            Error::PackageNotFound(_) | Error::NotFound(_) => 104,
            _ => 1,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
