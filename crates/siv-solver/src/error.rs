use siv_lang::LangError;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, SolverError>;

#[derive(Debug, Error)]
pub enum SolverError {
    #[error("{0}")]
    Lang(#[from] LangError),

    #[error(
        "SMT solver binary '{binary}' not found or failed to launch: {detail} (install Z3, e.g. `brew install z3`, or configure [solver].binary in siv/runtime.toml)"
    )]
    SolverUnavailable { binary: String, detail: String },

    #[error(
        "invalid solver scope {scope}: the scope is the number of entity slots the bounded encoding considers and must be at least {min} (use e.g. `--scope 4`, or fix `default_scope` in siv/runtime.toml)"
    )]
    InvalidScope { scope: usize, min: usize },

    /// The solver reported an expired time limit outside of a `check-sat` (where it answers
    /// `unknown`, see [`SolverError::Inconclusive`]); the session was discarded.
    #[error(
        "SMT solver timed out (per-query timeout {timeout_ms}ms; raise [solver].timeout_ms in siv/runtime.toml): {context}"
    )]
    Timeout { timeout_ms: u64, context: String },

    #[error(
        "SMT solver returned 'unknown' during {context} (scope={scope}, timeout_ms={timeout_ms})"
    )]
    Inconclusive {
        context: String,
        scope: usize,
        timeout_ms: u64,
    },

    /// The solver stopped answering (hung, or blocked): the host watchdog killed the process.
    #[error(
        "SMT solver did not answer within {waited_ms}ms during {context} (per-query timeout {timeout_ms}ms plus a grace period); the solver process was killed{stderr}"
    )]
    Unresponsive {
        context: String,
        waited_ms: u64,
        timeout_ms: u64,
        stderr: String,
    },

    /// The solver process ended (or closed its output) in the middle of a session.
    #[error("SMT solver terminated unexpectedly during {context}: {detail}")]
    Crashed { context: String, detail: String },

    #[error("SMT solver returned unexpected output: {output}")]
    ProtocolError { output: String },

    #[error("model merge error: {0}")]
    MergeError(String),

    /// The merged model cannot be encoded as SMT-LIB (an unbound variable, an unregistered
    /// literal, a scenario larger than the scope, ...). Distinct from [`SolverError::MergeError`],
    /// which is about assembling the model from rules, binders and exceptions.
    #[error("SMT encoding error: {0}")]
    Encoding(String),
}
