use siv_ir::ast::PrimType;
use siv_ir::fact::FactRecord;
use siv_lang::typecheck::Ty;
use siv_solver::SynthesisModel;
use siv_solver::merger::MergedModel;
use siv_solver::smt::{SmtEncoder, attr_sym, cartesian_slots, has_sym, in_sym, rel_sym, sanitize};
use std::collections::{BTreeMap, BTreeSet};

/// Decodes a Z3 `SynthesisModel` (from blocking-clause enumeration) back into concrete
/// `FactRecord`s that can be ingested into SQLite and fed to any Back-end (ADR-007).
pub fn z3_model_to_facts(
    model: &MergedModel,
    scope: usize,
    synth: &SynthesisModel,
) -> Vec<FactRecord> {
    let enc = SmtEncoder::new(model, scope);
    let mut records = Vec::new();
    let mut emitted_slots: BTreeMap<(usize, String), BTreeSet<String>> = BTreeMap::new();

    // 1. Discover every active (slot, canonical_type) from `in_<type>_<slot> == true`
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            for slot in 0..scope {
                let sym = in_sym(&ent.canonical, slot);
                if synth.assignments.get(&sym).map(String::as_str) == Some("true") {
                    emitted_slots
                        .entry((slot, ent.canonical.clone()))
                        .or_default()
                        .insert(ent.canonical.clone());
                }
            }
        }
        for sub in mm.subsets.values() {
            let root = model
                .env
                .root_entity
                .get(&sub.canonical)
                .cloned()
                .unwrap_or_else(|| sub.canonical.clone());
            for slot in 0..scope {
                let sym = in_sym(&sub.canonical, slot);
                if synth.assignments.get(&sym).map(String::as_str) == Some("true") {
                    emitted_slots
                        .entry((slot, root.clone()))
                        .or_default()
                        .insert(sub.canonical.clone());
                }
            }
        }
    }

    // 2. Emit Entity FactRecords with decoded Int/Bool/String/Enum attributes
    for ((slot, root_canon), types) in &emitted_slots {
        // Pick the most specific active subset (maximal under `is_subtype`, deepest chain)
        // rather than the first non-root entry in alphabetical order.
        let chosen_type = most_specific_type(&model.env, root_canon, types);

        let mut attrs = BTreeMap::new();
        if let Some(fields) = model.env.entity_fields.get(root_canon) {
            for (fname, finfo) in fields {
                if finfo.optional {
                    let hsym = has_sym(root_canon, fname, *slot);
                    if synth.assignments.get(&hsym).map(String::as_str) != Some("true") {
                        continue;
                    }
                }
                let asym = attr_sym(root_canon, fname, *slot);
                let raw = synth.assignments.get(&asym).map(String::as_str);
                let val = match &finfo.ty {
                    Ty::Prim(PrimType::Int) => {
                        let n = raw.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
                        serde_json::Value::from(n)
                    }
                    Ty::Prim(PrimType::Bool) => {
                        let b = raw == Some("true");
                        serde_json::Value::Bool(b)
                    }
                    Ty::Prim(PrimType::String) => {
                        // Literal codes decode to the literal; every other code decodes to a string
                        // unique to that code, so distinct solver values stay distinct strings.
                        let s = match raw.and_then(|s| s.parse::<i64>().ok()) {
                            Some(code) => enc.strings.decode(code),
                            None => format!("str_{slot}_{fname}"),
                        };
                        serde_json::Value::String(s)
                    }
                    Ty::Enum(enum_canon) => {
                        let idx = raw.and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                        let variant = model
                            .env
                            .enums
                            .get(enum_canon)
                            .and_then(|vs| vs.iter().nth(idx))
                            .cloned()
                            .unwrap_or_else(|| "Unknown".to_string());
                        serde_json::Value::String(variant)
                    }
                    _ => serde_json::Value::Null,
                };
                attrs.insert(fname.clone(), val);
            }
        }

        records.push(FactRecord::Entity {
            id: format!("slot_{slot}__{}", sanitize(root_canon)),
            fact_type: chosen_type,
            attrs,
            source_file: "<z3-synth>".to_string(),
            line: 0,
        });
    }

    // 3. Emit Relation FactRecords for active binary relations
    for mm in model.env.metamodels.values() {
        for rel in &mm.relations {
            let arity = 1 + rel.params.len();
            if arity != 2 {
                continue;
            }
            let recv_root = model
                .env
                .root_entity
                .get(&rel.receiver)
                .cloned()
                .unwrap_or_else(|| rel.receiver.clone());
            let param_root = model
                .env
                .root_entity
                .get(&rel.params[0])
                .cloned()
                .unwrap_or_else(|| rel.params[0].clone());
            for tuple in cartesian_slots(scope, 2) {
                let rsym = rel_sym(&rel.canonical, &tuple);
                if synth.assignments.get(&rsym).map(String::as_str) == Some("true") {
                    let from_in = in_sym(&rel.receiver, tuple[0]);
                    let to_in = in_sym(&rel.params[0], tuple[1]);
                    if synth.assignments.get(&from_in).map(String::as_str) == Some("true")
                        && synth.assignments.get(&to_in).map(String::as_str) == Some("true")
                    {
                        records.push(FactRecord::Relation {
                            name: rel.canonical.clone(),
                            from: format!("slot_{}__{}", tuple[0], sanitize(&recv_root)),
                            to: vec![format!("slot_{}__{}", tuple[1], sanitize(&param_root))],
                            source_file: "<z3-synth>".to_string(),
                            line: 0,
                        });
                    }
                }
            }
        }
    }

    records
}

fn subset_depth(env: &siv_lang::TypeEnv, ty: &str) -> usize {
    let mut depth = 0;
    let mut cur = ty;
    let mut visited = BTreeSet::new();
    visited.insert(cur);
    while let Some(parent) = env.subset_parent.get(cur) {
        if !visited.insert(parent.as_str()) {
            break;
        }
        depth += 1;
        cur = parent;
    }
    depth
}

fn most_specific_type(
    env: &siv_lang::TypeEnv,
    root_canon: &str,
    types: &BTreeSet<String>,
) -> String {
    let maximal: Vec<&String> = types
        .iter()
        .filter(|t| {
            !types
                .iter()
                .any(|other| other.as_str() != t.as_str() && env.is_subtype(other, t))
        })
        .collect();
    let candidates: Box<dyn Iterator<Item = &String>> = if maximal.is_empty() {
        Box::new(types.iter())
    } else {
        Box::new(maximal.into_iter())
    };
    candidates
        .min_by_key(|t| (std::cmp::Reverse(subset_depth(env, t)), t.as_str()))
        .cloned()
        .unwrap_or_else(|| root_canon.to_string())
}
