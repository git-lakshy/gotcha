//! Errors from processing stages, split by whether a retry can help.

#[derive(Debug, thiserror::Error)]
pub enum StageError {
    #[error("temporary failure: {0:#}")]
    Transient(anyhow::Error),
    #[error("permanent failure: {0:#}")]
    Permanent(anyhow::Error),
    /// Nothing is wrong, but it has to wait until this time (Unix seconds).
    #[error("waiting: {1:#}")]
    Later(i64, anyhow::Error),
}

impl StageError {
    pub fn transient(e: impl Into<anyhow::Error>) -> Self {
        Self::Transient(e.into())
    }

    pub fn permanent(e: impl Into<anyhow::Error>) -> Self {
        Self::Permanent(e.into())
    }

    pub fn is_transient(&self) -> bool {
        !matches!(self, Self::Permanent(_))
    }

    /// Whether to put the job back. On its `last` go only a set time is waited for.
    pub fn worth_waiting(&self, last: bool) -> bool {
        match self {
            Self::Transient(_) => !last,
            Self::Permanent(_) => false,
            Self::Later(..) => true,
        }
    }
}
