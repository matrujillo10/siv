//! From files to candidate objects: reading, multi-document splitting, `List` expansion and the
//! deliberate decision of what is *not* a Kubernetes object.
//!
//! A document is, in this order:
//! - **empty** (`---` with nothing, or only comments): skipped, counted;
//! - **not Kubernetes** (not a mapping, or a mapping with neither `apiVersion` nor `kind`:
//!   `values.yaml`, `Chart.yaml`, CI config, kustomize `resources:` lists): skipped, counted;
//! - **kustomize** (`kustomize.config.k8s.io` group, or `kind: Kustomization|Component`):
//!   skipped, counted, it describes how to build objects and is not one;
//! - **incomplete** (exactly one of `apiVersion` / `kind`): skipped, counted separately, so a
//!   manifest that lost one of them is visible (`k8s.Inventory.skipped_incomplete`);
//! - a **List** (`kind: List`, or `<X>List` with `items`): every item must itself be an object;
//! - an **object**.
//!
//! A syntax error, or a value that is still a template, fails the whole run: the extractor never
//! emits a half-parsed object.

use crate::options::Options;
use crate::read::{Reader, has_template_syntax};
use crate::yaml::{Node, Value, parse_documents};
use siv_extractor_sdk::{ExtractionError, Payload};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Counts {
    pub files: i64,
    pub excluded_files: i64,
    pub documents: i64,
    pub skipped_empty: i64,
    pub skipped_non_k8s: i64,
    pub skipped_incomplete: i64,
    pub skipped_kustomize: i64,
}

/// One Kubernetes object document, not yet interpreted.
pub struct Candidate {
    pub reader: Reader,
    pub node: Node,
    pub api_version: String,
    pub kind: String,
}

const TEMPLATE_HINT: &str = "the file contains `{{`: if it is a Helm/Go template, render it first (for example `helm template`) or exclude it with the `exclude` option";

/// Reads the listed files of one target and returns its candidates, in file then document order.
pub fn collect(
    payload: &Payload,
    files: &[PathBuf],
    opts: &Options,
) -> Result<(Vec<Candidate>, Counts, Option<String>), ExtractionError> {
    let mut counts = Counts::default();
    let mut out = Vec::new();
    let mut first_file = None;
    for abs in files {
        let rel = payload.rel_path(abs)?;
        if opts.excludes(&rel) {
            counts.excluded_files += 1;
            continue;
        }
        first_file.get_or_insert_with(|| rel.clone());
        counts.files += 1;
        let bytes = fs::read(abs).map_err(|e| {
            ExtractionError::at(rel.clone(), None, format!("cannot read file ({e})"))
        })?;
        let text = String::from_utf8(bytes)
            .map_err(|_| ExtractionError::at(rel.clone(), None, "file is not valid UTF-8"))?;
        let reader = Reader::new(rel.clone());
        let docs = parse_documents(&text).map_err(|e| {
            let hint = if has_template_syntax(&text) {
                format!(" ({TEMPLATE_HINT})")
            } else {
                String::new()
            };
            ExtractionError::at(rel.clone(), e.line, format!("{}{hint}", e.message))
        })?;
        for doc in docs {
            counts.documents += 1;
            classify(&reader, doc, false, &mut counts, &mut out)?;
        }
    }
    Ok((out, counts, first_file))
}

fn classify(
    reader: &Reader,
    node: Node,
    in_list: bool,
    counts: &mut Counts,
    out: &mut Vec<Candidate>,
) -> Result<(), ExtractionError> {
    let skip = |counts: &mut Counts, which: fn(&mut Counts) -> &mut i64, why: &str| {
        if in_list {
            Err(reader.err(
                node.line,
                format!("an item of a List is not a Kubernetes object ({why})"),
            ))
        } else {
            *which(counts) += 1;
            Ok(())
        }
    };
    if node.is_null() {
        return skip(counts, |c| &mut c.skipped_empty, "it is empty");
    }
    if !matches!(node.value, Value::Map(_)) {
        return skip(counts, |c| &mut c.skipped_non_k8s, "it is not a mapping");
    }
    let has_api = reader.present(&node, "apiVersion");
    let has_kind = reader.present(&node, "kind");
    match (has_api, has_kind) {
        (false, false) => skip(
            counts,
            |c| &mut c.skipped_non_k8s,
            "it has neither apiVersion nor kind",
        ),
        (true, true) => {
            let api_version = reader
                .opt_str(&node, "apiVersion", "apiVersion")?
                .unwrap_or_default();
            let kind = reader.opt_str(&node, "kind", "kind")?.unwrap_or_default();
            if api_version.is_empty() || kind.is_empty() {
                return Err(reader.err(node.line, "apiVersion and kind must not be empty"));
            }
            if api_version.starts_with("kustomize.config.k8s.io/") {
                return skip(
                    counts,
                    |c| &mut c.skipped_kustomize,
                    "it is a kustomization",
                );
            }
            let items = node.get("items");
            let is_list = kind == "List"
                || (kind.ends_with("List")
                    && items.is_some_and(|i| matches!(i.value, Value::Seq(_))));
            if is_list {
                let Node { value, .. } = items.cloned().unwrap_or(Node {
                    line: node.line,
                    value: Value::Null,
                });
                match value {
                    Value::Null => {}
                    Value::Seq(list) => {
                        for item in list {
                            classify(reader, item, true, counts, out)?;
                        }
                    }
                    _ => {
                        return Err(
                            reader.err(node.line, format!("{kind}.items must be a sequence"))
                        );
                    }
                }
                return Ok(());
            }
            out.push(Candidate {
                reader: reader.clone(),
                node,
                api_version,
                kind,
            });
            Ok(())
        }
        (false, true) => {
            // `kind: Kustomization` without an apiVersion is still a kustomization.
            if matches!(node.get("kind").map(|k| &k.value), Some(Value::Str(k)) if k == "Kustomization" || k == "Component")
            {
                skip(
                    counts,
                    |c| &mut c.skipped_kustomize,
                    "it is a kustomization",
                )
            } else {
                skip(
                    counts,
                    |c| &mut c.skipped_incomplete,
                    "it has a kind but no apiVersion",
                )
            }
        }
        (true, false) => skip(
            counts,
            |c| &mut c.skipped_incomplete,
            "it has an apiVersion but no kind",
        ),
    }
}
