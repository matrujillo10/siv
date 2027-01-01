use std::path::PathBuf;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, L2Error>;

#[derive(Debug, Error)]
pub enum L2Error {
    #[error("{0}")]
    Pkg(Box<siv_pkg::PkgError>),

    #[error("{0}")]
    Lang(#[from] siv_lang::LangError),

    #[error("unknown rule '{0}' in this package (use its full dotted name)")]
    UnknownRule(String),

    /// Technical abort after identifying custom backend artifacts. The CLI must
    /// revoke these exact keys even though no complete report can be returned.
    #[error("{source}")]
    CertificationAborted {
        #[source]
        source: Box<L2Error>,
        artifact_keys: Vec<String>,
    },

    #[error("L0 consistency analysis failed: {0}")]
    Consistency(String),

    #[error("{0}")]
    Solver(#[from] siv_solver::SolverError),

    #[error("{0}")]
    Store(#[from] siv_store::StoreError),

    #[error("{0}")]
    Runner(#[from] siv_runner::RunnerError),

    #[error("{0}")]
    Certification(#[from] siv_runner::CertificationError),

    #[error(
        "refusing to run external formal backend '{backend}' without a trusted project context"
    )]
    UntrustedExternalFormalBackend { backend: String },

    #[error("cannot replay original extractor fixtures across a change of temporal input mode")]
    IncompatibleFixtureMode,

    #[error("invalid fixture options file '{path}': {detail}")]
    InvalidFixtureOptions { path: PathBuf, detail: String },

    #[error(
        "declarative oracle could not decide rule '{rule}' ({}): {detail}",
        kind.map(|k| format!("{k:?}")).unwrap_or_else(|| "unknown".to_string())
    )]
    UndecidedOracle {
        rule: String,
        kind: Option<siv_ir::verdict::ErrorKind>,
        detail: String,
    },

    #[error("I/O error at '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl From<siv_pkg::PkgError> for L2Error {
    fn from(err: siv_pkg::PkgError) -> Self {
        Self::Pkg(Box::new(err))
    }
}
