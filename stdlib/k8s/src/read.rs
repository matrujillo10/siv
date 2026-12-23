//! Typed access to a parsed manifest. Every accessor is strict: a field that is present with the
//! wrong type is an error naming `<file>:<line>`, never silently ignored or coerced (a
//! half-read object would be a silently wrong fact). `null` (an empty value) counts as absent.

use crate::yaml::{Node, Value};
use siv_extractor_sdk::ExtractionError;

#[derive(Debug, Clone)]
pub struct Reader {
    pub file: String,
}

/// A value that only a template engine can fill in.
pub fn has_template_syntax(s: &str) -> bool {
    s.contains("{{") || s.contains("{%")
}

impl Reader {
    pub fn new(file: impl Into<String>) -> Self {
        Self { file: file.into() }
    }

    pub fn err(&self, line: usize, message: impl Into<String>) -> ExtractionError {
        ExtractionError::at(self.file.clone(), Some(line), message)
    }

    /// A string value. Template syntax is rejected: the manifest has not been rendered.
    pub fn string(&self, node: &Node, what: &str) -> Result<String, ExtractionError> {
        match &node.value {
            Value::Str(s) => {
                if has_template_syntax(s) {
                    return Err(self.err(
                        node.line,
                        format!(
                            "{what} contains template syntax ({s:?}): the manifest is not \
                             rendered; render it first (for example `helm template`) or exclude \
                             the file with the `exclude` option"
                        ),
                    ));
                }
                Ok(s.clone())
            }
            _ => Err(self.err(
                node.line,
                format!("{what} must be a string, got {}", node.kind_name()),
            )),
        }
    }

    pub fn opt_str(
        &self,
        parent: &Node,
        key: &str,
        what: &str,
    ) -> Result<Option<String>, ExtractionError> {
        match parent.get(key) {
            None => Ok(None),
            Some(n) if n.is_null() => Ok(None),
            Some(n) => self.string(n, what).map(Some),
        }
    }

    pub fn opt_bool(
        &self,
        parent: &Node,
        key: &str,
        what: &str,
    ) -> Result<Option<bool>, ExtractionError> {
        match parent.get(key) {
            None => Ok(None),
            Some(n) if n.is_null() => Ok(None),
            Some(Node {
                value: Value::Bool(b),
                ..
            }) => Ok(Some(*b)),
            Some(n) => Err(self.err(
                n.line,
                format!("{what} must be a boolean, got {}", n.kind_name()),
            )),
        }
    }

    pub fn opt_int(
        &self,
        parent: &Node,
        key: &str,
        what: &str,
    ) -> Result<Option<i64>, ExtractionError> {
        match parent.get(key) {
            None => Ok(None),
            Some(n) if n.is_null() => Ok(None),
            Some(Node {
                value: Value::Int(i),
                ..
            }) => Ok(Some(*i)),
            Some(n) => Err(self.err(
                n.line,
                format!("{what} must be an integer, got {}", n.kind_name()),
            )),
        }
    }

    /// A mapping child (absent or null is `None`).
    pub fn opt_map<'a>(
        &self,
        parent: &'a Node,
        key: &str,
        what: &str,
    ) -> Result<Option<&'a Node>, ExtractionError> {
        match parent.get(key) {
            None => Ok(None),
            Some(n) if n.is_null() => Ok(None),
            Some(
                n @ Node {
                    value: Value::Map(_),
                    ..
                },
            ) => Ok(Some(n)),
            Some(n) => Err(self.err(
                n.line,
                format!("{what} must be a mapping, got {}", n.kind_name()),
            )),
        }
    }

    /// Requires `node` to be a mapping (for sequence items that must be mappings).
    pub fn expect_map<'a>(&self, node: &'a Node, what: &str) -> Result<&'a Node, ExtractionError> {
        if matches!(node.value, Value::Map(_)) {
            Ok(node)
        } else {
            Err(self.err(
                node.line,
                format!("{what} must be a mapping, got {}", node.kind_name()),
            ))
        }
    }

    /// A sequence child (absent or null is empty).
    pub fn opt_seq<'a>(
        &self,
        parent: &'a Node,
        key: &str,
        what: &str,
    ) -> Result<&'a [Node], ExtractionError> {
        match parent.get(key) {
            None => Ok(&[]),
            Some(n) if n.is_null() => Ok(&[]),
            Some(Node {
                value: Value::Seq(items),
                ..
            }) => Ok(items),
            Some(n) => Err(self.err(
                n.line,
                format!("{what} must be a sequence, got {}", n.kind_name()),
            )),
        }
    }

    /// Whether `key` is present with a non-null value.
    pub fn present(&self, parent: &Node, key: &str) -> bool {
        parent.get(key).is_some_and(|n| !n.is_null())
    }

    /// `key: value` string pairs (labels, selectors), values must be strings, sorted by key.
    pub fn string_pairs(
        &self,
        node: &Node,
        what: &str,
    ) -> Result<Vec<(String, String, usize)>, ExtractionError> {
        let Value::Map(entries) = &node.value else {
            return Err(self.err(
                node.line,
                format!("{what} must be a mapping, got {}", node.kind_name()),
            ));
        };
        let mut out = Vec::with_capacity(entries.len());
        for e in entries {
            let key = self.string(
                &Node {
                    line: e.key_line,
                    value: Value::Str(e.key.clone()),
                },
                &format!("a key of {what}"),
            )?;
            let value = self.string(&e.value, &format!("the value of {what}[{key:?}]"))?;
            out.push((key, value, e.key_line));
        }
        out.sort();
        Ok(out)
    }

    /// A list of strings, each one checked like [`Reader::string`].
    pub fn strings(&self, items: &[Node], what: &str) -> Result<Vec<String>, ExtractionError> {
        items.iter().map(|n| self.string(n, what)).collect()
    }
}
