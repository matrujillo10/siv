use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;

/// Source location span for diagnostics across `.siv` files and manifests.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct Span {
    pub file: Arc<str>,
    pub line: usize,
    pub col: usize,
    pub offset: usize,
    pub len: usize,
}

impl Span {
    pub fn new(
        file: impl Into<Arc<str>>,
        line: usize,
        col: usize,
        offset: usize,
        len: usize,
    ) -> Self {
        Self {
            file: file.into(),
            line,
            col,
            offset,
            len,
        }
    }

    pub fn merge(&self, end: &Span) -> Span {
        let total_len = (end.offset + end.len).saturating_sub(self.offset);
        Span {
            file: Arc::clone(&self.file),
            line: self.line,
            col: self.col,
            offset: self.offset,
            len: total_len,
        }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.file.is_empty() {
            write!(f, "{}:{}", self.line, self.col)
        } else {
            write!(f, "{}:{}:{}", self.file, self.line, self.col)
        }
    }
}
