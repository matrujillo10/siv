use crate::scenario::PreviousFacts;
use siv_ir::ast::PrimType;
use siv_ir::fact::FactRecord;
use siv_ir::ir::{ResolvedBinder, ResolvedBinding, previous_type};
use siv_lang::typecheck::Ty;
use siv_solver::SynthesisModel;
use siv_solver::merger::MergedModel;
use siv_solver::smt::{SmtEncoder, attr_sym, cartesian_slots, has_sym, in_sym, rel_sym, sanitize};
use std::collections::{BTreeMap, BTreeSet};

/// Replay input for a synthesized world. Use the binder together with the records:
/// one solver slot may inhabit multiple incomparable subsets of the same root.
#[derive(Clone, Debug)]
pub struct SynthesizedFacts {
    pub records: Vec<FactRecord>,
    pub previous: Option<PreviousFacts>,
    pub binder: ResolvedBinder,
}

/// Decode a Z3 world for the SQL oracle and external backends (ADR-007).
pub fn z3_model_to_facts(
    model: &MergedModel,
    scope: usize,
    synth: &SynthesisModel,
) -> siv_solver::Result<SynthesizedFacts> {
    let enc = SmtEncoder::new(model, scope);
    let (records, binder) = decode_snapshot(&enc, synth, false)?;
    let previous = if model.has_temporal_rules() {
        let (previous_records, prior_binder) = decode_snapshot(&enc, synth, true)?;
        let mut pairs = BTreeMap::new();
        let yes = |name: &str| synth.assignments.get(name).is_some_and(|s| s == "true");
        for mm in model.env.metamodels.values() {
            for ent in mm.entities.values() {
                for slot in 0..scope {
                    if yes(&in_sym(&ent.canonical, slot))
                        && yes(&in_sym(&previous_type(&ent.canonical), slot))
                    {
                        let id = format!("slot_{slot}__{}", sanitize(&ent.canonical));
                        pairs.insert(id.clone(), (id, yes(&format!("modified_{slot}"))));
                    }
                }
            }
        }
        Some(PreviousFacts {
            records: previous_records,
            binder: prior_binder,
            pairs,
        })
    } else {
        None
    };
    Ok(SynthesizedFacts {
        records,
        binder,
        previous,
    })
}

fn decode_snapshot(
    enc: &SmtEncoder<'_>,
    synth: &SynthesisModel,
    old: bool,
) -> siv_solver::Result<(Vec<FactRecord>, ResolvedBinder)> {
    let model = enc.model;
    let scope = enc.scope;
    let version = |ty: &str| {
        if old {
            previous_type(ty)
        } else {
            ty.to_owned()
        }
    };
    let mut memberships = BTreeMap::new();
    let mut records = Vec::new();
    let mut emitted_slots: BTreeMap<(usize, String), BTreeSet<String>> = BTreeMap::new();

    // 1. Discover every active (slot, canonical_type) from `in_<type>_<slot> == true`
    for mm in model.env.metamodels.values() {
        for ent in mm.entities.values() {
            for slot in 0..scope {
                let sym = in_sym(&version(&ent.canonical), slot);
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
                let sym = in_sym(&version(&sub.canonical), slot);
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
        // Projection adds ancestors. Preserve *every* maximal type, even when
        // another branch is deeper. A relation can require either branch.
        let targets: Vec<_> = types
            .iter()
            .filter(|ty| {
                !types
                    .iter()
                    .any(|other| other != *ty && model.env.is_subtype(other, ty))
            })
            .cloned()
            .collect();
        // '+' cannot occur in a canonical type. This deterministic, world-local
        // source name keeps distinct membership sets distinct in world_key.
        let chosen_type = targets.join("+");
        if targets.len() > 1 {
            memberships.entry(chosen_type.clone()).or_insert(targets);
        }

        let mut attrs = BTreeMap::new();
        if let Some(fields) = model.env.entity_fields.get(root_canon) {
            for (fname, finfo) in fields {
                if finfo.optional {
                    let hsym = has_sym(&version(root_canon), fname, *slot);
                    if synth.assignments.get(&hsym).map(String::as_str) != Some("true") {
                        continue;
                    }
                }
                let asym = attr_sym(&version(root_canon), fname, *slot);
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
                        let code = raw.and_then(|s| s.parse::<i64>().ok()).ok_or_else(|| {
                            siv_solver::SolverError::Encoding(format!(
                                "invalid or missing string ID for {asym}"
                            ))
                        })?;
                        serde_json::Value::String(enc.decode_string(
                            root_canon,
                            fname,
                            code,
                            &synth.assignments,
                        )?)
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

    // The supported temporal expressions query previous scalar data only.
    // Current relations have no implied historical counterparts.
    if !old {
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
    }
    let bindings = memberships
        .into_iter()
        .map(|(source_type, targets)| ResolvedBinding {
            qualified_name: None,
            source_type,
            targets,
            filter: None,
            exclusions: Vec::new(),
            defined_in: siv_ir::Span::default(),
        })
        .collect();
    Ok((
        records,
        ResolvedBinder {
            name: "l2_synth".into(),
            bindings,
            relation_bindings: Vec::new(),
            unclassified_policies: Vec::new(),
        },
    ))
}
