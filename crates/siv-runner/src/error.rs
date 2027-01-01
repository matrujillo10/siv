use thiserror::Error;

pub type Result<T> = std::result::Result<T, RunnerError>;

#[derive(Debug, Error)]
pub enum RunnerError {
    #[error(transparent)]
    Baseline(#[from] crate::baseline::BaselineError),

    #[error("store error: {0}")]
    Store(#[from] siv_store::StoreError),

    #[error("SQLite evaluation error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("SQL lowering error: {0}")]
    Lowering(String),

    #[error(
        "temporal rule '{0}' requires paired snapshots and cannot use the external backend protocol"
    )]
    TemporalBackendInput(String),

    #[error("unsupported binder filter: {0}")]
    UnsupportedFilter(String),

    #[error("binder filter could not be decided: {0}")]
    Filter(#[from] crate::projector::FilterError),

    #[error("data quality error during projection: {0}")]
    DataQuality(String),

    #[error("integer overflow while evaluating a rule: {0}")]
    IntegerOverflow(String),

    #[error("entity ID collision across extractors: {0}")]
    EntityIdCollision(String),
}
