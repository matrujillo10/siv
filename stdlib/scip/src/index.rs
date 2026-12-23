//! Loading and validating one `index.scip`.

use crate::paths::{check_declared_root, map_document_path, within_scope};
use protobuf::Message;
use scip::types::occurrence::{Typed_enclosing_range, Typed_range};
use scip::types::{Document, Index, Occurrence};
use siv_extractor_sdk::ExtractionError;
use std::path::Path;

/// `SymbolRole.Definition` and `SymbolRole.Import` bits of `Occurrence.symbol_roles`.
pub const ROLE_DEFINITION: i32 = 0x1;
pub const ROLE_IMPORT: i32 = 0x2;

/// A 0-based `(line, column)` position. Columns are in the document's own
/// `position_encoding`; they are only ever compared with other positions of the same document,
/// so no re-encoding is needed, and lines are the same in every encoding.
pub type Pos = (i32, i32);

/// A half-open `[start, end)` source range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub start: Pos,
    pub end: Pos,
}

impl Range {
    pub fn contains(&self, p: Pos) -> bool {
        self.start <= p && p < self.end
    }
}

/// One decoded index, its documents already mapped to project-relative paths.
pub struct LoadedIndex {
    /// Project-relative path of the `.scip` file (for error messages).
    pub file: String,
    pub index: Index,
    /// Project-relative path of each `index.documents[i]`.
    pub doc_paths: Vec<String>,
}

fn fail(file: &str, msg: impl std::fmt::Display) -> ExtractionError {
    ExtractionError::at(file, None, msg.to_string())
}

/// Reads and validates `abs` (project-relative `file`). `base` is the project-relative
/// directory the documents are relative to, `scope` the project-relative directory of the scope
/// the index belongs to: every document must land inside it, because the host attributes facts
/// to scopes by `source_file`.
pub fn load(
    abs: &Path,
    file: &str,
    base: &str,
    scope: &str,
    project_root: &Path,
) -> Result<LoadedIndex, ExtractionError> {
    let bytes = std::fs::read(abs).map_err(|e| fail(file, format!("cannot read index ({e})")))?;
    let index = Index::parse_from_bytes(&bytes).map_err(|e| {
        fail(
            file,
            format!("not a valid SCIP index: protobuf decoding failed ({e}); the file is corrupt or truncated"),
        )
    })?;
    let Some(meta) = index.metadata.as_ref() else {
        return Err(fail(
            file,
            "not a valid SCIP index: it has no metadata (empty, truncated or not a SCIP file)",
        ));
    };
    if let Err(n) = meta.version.enum_value() {
        return Err(fail(
            file,
            format!(
                "unsupported SCIP protocol version {n} (this extractor reads protocol version 0)"
            ),
        ));
    }
    let base_abs = if base.is_empty() {
        project_root.to_path_buf()
    } else {
        project_root.join(base)
    };
    check_declared_root(&meta.project_root, project_root, &base_abs).map_err(|e| fail(file, e))?;

    let mut doc_paths = Vec::with_capacity(index.documents.len());
    for doc in &index.documents {
        let path = map_document_path(base, &doc.relative_path)
            .map_err(|e| fail(file, format!("document {e}")))?;
        if !within_scope(&path, scope) {
            return Err(fail(
                file,
                format!(
                    "document {:?} resolves to {path:?}, outside the scope directory {scope:?} \
                     this index belongs to (facts are attributed to scopes by source_file); \
                     keep the index in the directory it was generated in, or list a target that \
                     contains the indexed sources",
                    doc.relative_path
                ),
            ));
        }
        doc_paths.push(path);
    }
    Ok(LoadedIndex {
        file: file.to_string(),
        index,
        doc_paths,
    })
}

fn range_from_ints(v: &[i32]) -> Result<Range, String> {
    let (sl, sc, el, ec) = match *v {
        [sl, sc, ec] => (sl, sc, sl, ec),
        [sl, sc, el, ec] => (sl, sc, el, ec),
        _ => return Err(format!("a range of {} integers (expected 3 or 4)", v.len())),
    };
    if sl < 0 || sc < 0 || el < sl || (el == sl && ec < sc) {
        return Err(format!("the invalid range {v:?}"));
    }
    Ok(Range {
        start: (sl, sc),
        end: (el, ec),
    })
}

/// The occurrence's range: the typed form when present, else the deprecated `repeated int32`.
pub fn occurrence_range(o: &Occurrence) -> Result<Range, String> {
    match &o.typed_range {
        Some(Typed_range::SingleLineRange(r)) => {
            range_from_ints(&[r.line, r.start_character, r.end_character])
        }
        Some(Typed_range::MultiLineRange(r)) => {
            range_from_ints(&[r.start_line, r.start_character, r.end_line, r.end_character])
        }
        _ => range_from_ints(&o.range),
    }
}

/// The occurrence's `enclosing_range` (typed form preferred), `None` when the indexer set none.
pub fn enclosing_range(o: &Occurrence) -> Result<Option<Range>, String> {
    match &o.typed_enclosing_range {
        Some(Typed_enclosing_range::SingleLineEnclosingRange(r)) => {
            range_from_ints(&[r.line, r.start_character, r.end_character]).map(Some)
        }
        Some(Typed_enclosing_range::MultiLineEnclosingRange(r)) => {
            range_from_ints(&[r.start_line, r.start_character, r.end_line, r.end_character])
                .map(Some)
        }
        _ if o.enclosing_range.is_empty() => Ok(None),
        _ => range_from_ints(&o.enclosing_range).map(Some),
    }
}

/// Position-validating error for an occurrence of `doc`.
pub fn occurrence_error(
    index: &LoadedIndex,
    doc: &Document,
    symbol: &str,
    what: String,
) -> ExtractionError {
    fail(
        &index.file,
        format!(
            "document {:?}: occurrence of {symbol:?} has {what}",
            doc.relative_path
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_follow_scip_rules() {
        let r = range_from_ints(&[4, 2, 9]).unwrap();
        assert_eq!((r.start, r.end), ((4, 2), (4, 9)));
        let r = range_from_ints(&[4, 0, 6, 40]).unwrap();
        assert!(r.contains((4, 0)) && r.contains((5, 99)) && !r.contains((6, 40)));
        for bad in [
            &[1, 2][..],
            &[1, 2, 3, 4, 5],
            &[-1, 0, 3],
            &[3, 5, 2],
            &[3, 0, 2, 0],
        ] {
            assert!(range_from_ints(bad).is_err(), "{bad:?}");
        }
    }
}
