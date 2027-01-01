//! `siv-extract-scip`: the `siv-stdlib` `Code` extractor.
//!
//! It reads SCIP indexes produced by the consumer's CI (`scip-python`, `scip-typescript`,
//! `scip-go`) and emits `code.Module`, `code.Function`, `code.Type` and `code.ExternalModule`
//! entities with `calls`, `imports`, `implements` and related relations as Fact IR. It never
//! runs an indexer and never reads source files: its only inputs are the `.scip` files the
//! host lists in the payload, so the host's cache key covers everything the facts depend on.
//! See `README.md` for the model, the ID scheme and the blind spots.

pub mod graph;
pub mod index;
pub mod options;
pub mod paths;
pub mod symbol;

use options::Options;
use siv_extractor_sdk::{CacheScope, Emitter, ExtractionError, Payload};

/// The extractor: one scope per target, all of a target's indexes resolved together.
pub fn extract(payload: &Payload, emitter: &mut Emitter) -> Result<(), ExtractionError> {
    let opts = Options::parse(&payload.options)?;
    if payload.cache_scope != CacheScope::PerTarget {
        return Err(ExtractionError::new(
            "this extractor needs cache_scope = \"per_target\": it attributes facts to the \
             indexed source files, which only a per_target scope can contain",
        ));
    }
    for target in &payload.targets {
        let scope =
            paths::project_relative_dir(payload, &target.path).map_err(ExtractionError::new)?;
        if !target.path.is_dir() {
            return Err(ExtractionError::new(format!(
                "target {:?} must be a directory (per_target scope), not a file",
                target.scope_key
            )));
        }
        let mut loaded = Vec::with_capacity(target.files.len());
        for file in &target.files {
            let rel = payload.rel_path(file)?;
            let base = match &opts.source_root {
                Some(root) => root.clone(),
                None => rel
                    .rsplit_once('/')
                    .map(|(dir, _)| dir.to_string())
                    .unwrap_or_default(),
            };
            loaded.push(index::load(
                file,
                &rel,
                &base,
                &scope,
                &payload.project_root,
            )?);
        }
        let mut scope_em = emitter.scope(&target.scope_key);
        graph::extract_scope(&loaded, &opts, &mut scope_em)?;
    }
    Ok(())
}
