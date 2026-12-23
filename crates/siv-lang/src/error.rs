use siv_ir::Span;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, LangError>;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum LangError {
    #[error("{span}: lexical error: {message}")]
    Lex { span: Span, message: String },

    #[error("{span}: parse error: {message}")]
    Parse { span: Span, message: String },

    #[error("{span}: type error: {message}")]
    Type { span: Span, message: String },

    /// A lowering invariant was violated: something the type checker accepted could not be
    /// translated. Never caused by user input alone.
    #[error("internal error: {message} (this is a bug in siv; please report it)")]
    Internal { message: String },

    #[error("multiple errors ({}):\n{}", .0.len(), format_errors(.0))]
    Multiple(Vec<LangError>),
}

fn format_errors(errs: &[LangError]) -> String {
    errs.iter()
        .map(|e| format!("  - {e}"))
        .collect::<Vec<_>>()
        .join("\n")
}
