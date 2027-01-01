//! `siv-extract-k8s`: the `Infra` extractor of `siv-stdlib`. Reads Kubernetes manifests (YAML,
//! parsed by `saphyr`) and emits Fact IR with canonical `k8s:<namespace>/<kind>/<name>` IDs.
//! See the package README for the vocabulary, the scope decision and the blind spots.

pub mod collect;
pub mod emit;
pub mod image;
pub mod objects;
pub mod options;
pub mod read;
pub mod selector;
pub mod yaml;

use objects::{GroupKind, Obj, ParseCtx, crd_kind_scope, parse_object};
use options::Options;
use siv_extractor_sdk::{CacheScope, Emitter, ExtractionError, Payload};
use std::collections::BTreeMap;

/// Where an object ID was first defined, to name both places when it is defined twice.
struct Origin {
    scope_key: String,
    file: String,
    line: usize,
}

/// The extractor: one independent extraction per target of the payload.
pub fn extract(payload: &Payload, em: &mut Emitter) -> Result<(), ExtractionError> {
    let opts = Options::from_map(&payload.options)?;
    if payload.cache_scope != CacheScope::PerTarget {
        return Err(ExtractionError::new(
            "invalid payload: siv-extract-k8s resolves selectors and references across a target \
             directory and needs cache_scope = \"per_target\"",
        ));
    }
    let mut seen: BTreeMap<String, Origin> = BTreeMap::new();
    for target in &payload.targets {
        let (candidates, counts, first_file) = collect::collect(payload, &target.files, &opts)?;

        // Scope of the custom kinds the target's own CRDs define, whatever the document order,
        // keyed by `(api_group, kind)` so a CRD cannot override a built-in kind in another group.
        let mut kind_scope: BTreeMap<GroupKind, bool> = BTreeMap::new();
        for c in &candidates {
            if c.kind == "CustomResourceDefinition"
                && let Some((key, cluster)) = crd_kind_scope(&c.reader, &c.node)?
            {
                kind_scope.insert(key, cluster);
            }
        }
        let ctx = ParseCtx {
            default_namespace: &opts.default_namespace,
            kind_scope: &kind_scope,
            cluster_scoped_kinds: &opts.cluster_scoped_kinds,
        };
        let mut objs: Vec<Obj> = Vec::with_capacity(candidates.len());
        for c in candidates {
            let obj = parse_object(&c.reader, &c.node, c.api_version, c.kind, &ctx)?;
            if let Some(first) = seen.get(&obj.id) {
                let msg = if first.scope_key == target.scope_key {
                    format!(
                        "duplicate object {}: already defined at {}:{} (kustomize bases/overlays or \
                         patches in one target? exclude them with the `exclude` option)",
                        obj.id, first.file, first.line
                    )
                } else {
                    format!(
                        "object {} is also defined at {}:{} in target '{}': siv stores one fact per \
                         ID, so a target must not repeat an object of another target",
                        obj.id, first.file, first.line, first.scope_key
                    )
                };
                return Err(ExtractionError::at(obj.file, Some(obj.line), msg));
            }
            seen.insert(
                obj.id.clone(),
                Origin {
                    scope_key: target.scope_key.clone(),
                    file: obj.file.clone(),
                    line: obj.line,
                },
            );
            objs.push(obj);
        }
        emit::emit_target(em, &objs, &counts, &target.scope_key, first_file.as_deref())?;
    }
    Ok(())
}
