use crate::error::Result;
use siv_ir::ast::{
    Declaration, ExpectedStatus, Literal, ScenarioDecl, ScenarioExpect, ScenarioItem, SivFile,
};
use siv_ir::fact::FactRecord;
use siv_ir::verdict::VerdictStatus;
use siv_lang::TypeEnv;
use siv_pkg::loader::ScenarioSuite;
use std::collections::{BTreeMap, HashMap};

/// Share discovery and migration checks between certification and protected replay.
pub(crate) fn scenario_files(suite: ScenarioSuite) -> Result<Vec<SivFile>> {
    let mut files = Vec::new();
    for entry in suite.files {
        let file = entry.parse()?;
        for declaration in &file.declarations {
            let Declaration::Scenario(sc) = declaration else {
                continue;
            };
            if matches!(sc.expect, ScenarioExpect::Fail) {
                return Err(siv_lang::LangError::Type {
                    span: sc.span.clone(),
                    message:
                        "name the failing rules with 'expect { rule.name: fail }' in l2/scenarios/"
                            .into(),
                }
                .into());
            }
        }
        files.push(file);
    }
    Ok(files)
}

/// Named expectations constrain each backend independently of the package verdict.
pub(crate) fn expectations(
    sc: &ScenarioDecl,
    env: &TypeEnv,
    active_rules: Option<&std::collections::BTreeSet<String>>,
) -> (VerdictStatus, BTreeMap<String, VerdictStatus>) {
    let active = |rule: &str| active_rules.is_none_or(|names| names.contains(rule));
    let mut rules = BTreeMap::new();
    let mut package = VerdictStatus::Pass;
    match &sc.expect {
        ScenarioExpect::Pass => {
            rules.extend(
                env.rules
                    .keys()
                    .filter(|name| active(name))
                    .map(|name| (name.clone(), VerdictStatus::Pass)),
            );
        }
        ScenarioExpect::Fail => package = VerdictStatus::Fail,
        ScenarioExpect::Rules(items) => {
            for (name, status) in items {
                let name = name.as_dotted();
                if !active(&name) {
                    continue;
                }
                let expected = match status {
                    ExpectedStatus::Pass => VerdictStatus::Pass,
                    ExpectedStatus::Fail => {
                        package = VerdictStatus::Fail;
                        VerdictStatus::Fail
                    }
                };
                rules.insert(name, expected);
            }
        }
    }
    (package, rules)
}

pub(crate) fn matches_rules<'a>(
    expected: &BTreeMap<String, VerdictStatus>,
    observed: impl Iterator<Item = (&'a str, VerdictStatus)>,
) -> bool {
    let mut pending = expected
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    for (name, status) in observed {
        pending.remove(name);
        if status != expected.get(name).copied().unwrap_or(VerdictStatus::Pass) {
            return false;
        }
    }
    pending.is_empty()
}

/// Lowers a human-auditable `.siv` `scenario` block directly into `FactRecord`s (ADR-007).
pub fn scenario_to_facts(env: &TypeEnv, sc: &ScenarioDecl) -> Result<Vec<FactRecord>> {
    if sc.temporal.is_some() {
        return Err(siv_lang::LangError::Type {
            span: sc.span.clone(),
            message: format!(
                "cannot flatten temporal scenario '{}' to one set of facts",
                sc.name
            ),
        }
        .into());
    }
    snapshot_facts(env, sc, &sc.items)
}

/// Previous facts have their own binder for preserving overlapping subsets
/// in generated worlds. Pair keys are current IDs.
#[derive(Debug, Clone)]
pub struct PreviousFacts {
    pub records: Vec<FactRecord>,
    pub binder: siv_ir::ir::ResolvedBinder,
    pub pairs: BTreeMap<String, (String, bool)>,
}

pub(crate) fn scenario_world(
    env: &TypeEnv,
    sc: &ScenarioDecl,
    needs_history: bool,
) -> Result<(Vec<FactRecord>, Option<PreviousFacts>)> {
    let previous = if let Some(history) = &sc.temporal {
        Some(PreviousFacts {
            records: snapshot_facts(env, sc, &history.previous)?,
            binder: crate::certifier::empty_binder(),
            pairs: history
                .pairs
                .iter()
                .map(|p| (p.current.clone(), (p.previous.clone(), p.modified)))
                .collect(),
        })
    } else if needs_history {
        return Err(siv_lang::LangError::Type {
            span: sc.span.clone(),
            message: format!(
                "scenario '{}' evaluates temporal rules. Declare previous {{ ... }} and current {{ ... }} blocks before activating temporal rules. Use previous {{}} for an intentionally empty base",
                sc.name
            ),
        }.into());
    } else {
        None
    };
    Ok((snapshot_facts(env, sc, &sc.items)?, previous))
}

fn snapshot_facts(
    env: &TypeEnv,
    sc: &ScenarioDecl,
    items: &[ScenarioItem],
) -> Result<Vec<FactRecord>> {
    let active_mms: Vec<String> = sc.metamodels.iter().map(|m| m.as_dotted()).collect();
    let mut records = Vec::new();
    let mut inst_types: HashMap<String, String> = HashMap::new();

    for item in items {
        if let ScenarioItem::Instance(inst) = item {
            let canon_ty = env.resolve_entity_or_subset(&active_mms, &inst.ty)?;
            let mut attrs = BTreeMap::new();
            for (k, lit, _) in &inst.fields {
                attrs.insert(k.clone(), literal_to_json(lit));
            }
            inst_types.insert(inst.name.clone(), canon_ty.clone());
            records.push(FactRecord::Entity {
                id: inst.name.clone(),
                fact_type: canon_ty,
                attrs,
                source_file: inst.span.file.to_string(),
                line: inst.span.line,
            });
        }
    }

    for item in items {
        if let ScenarioItem::RelFact(rf) = item {
            let recv_ty = inst_types
                .get(&rf.receiver)
                .map(String::as_str)
                .unwrap_or("");
            let rel_name = env
                .find_relation_for_receiver(&active_mms, recv_ty, &rf.relation, &rf.span)
                .map(|r| r.canonical)
                .unwrap_or_else(|_| rf.relation.clone());
            records.push(FactRecord::Relation {
                name: rel_name,
                from: rf.receiver.clone(),
                to: rf.args.clone(),
                source_file: rf.span.file.to_string(),
                line: rf.span.line,
            });
        }
    }

    Ok(records)
}

/// Deterministic single-edit mutant generator for oracle-verified mutation testing (ADR-007).
/// Mutates positive scenarios by perturbing integers, flipping booleans, swapping enum variants,
/// renaming strings, dropping optional fields, or dropping a relation — caller verifies each
/// mutant against the Front-end oracle.
pub fn mutate_scenario_facts(env: &TypeEnv, base: &[FactRecord]) -> Vec<(String, Vec<FactRecord>)> {
    use siv_lang::typecheck::Ty;

    let mut mutants = Vec::new();

    for (idx, rec) in base.iter().enumerate() {
        match rec {
            FactRecord::Header { .. } => {}
            FactRecord::Entity {
                id,
                fact_type,
                attrs,
                ..
            } => {
                let declared_fields = env.entity_fields.get(fact_type);
                for (k, v) in attrs {
                    let field_info = declared_fields.and_then(|m| m.get(k));
                    if field_info.is_some_and(|fi| fi.optional) {
                        let mut cloned = base.to_vec();
                        if let FactRecord::Entity { attrs: ma, .. } = &mut cloned[idx] {
                            ma.remove(k);
                        }
                        mutants.push((format!("mut:{id}.{k}=absent"), cloned));
                    }
                    match v {
                        serde_json::Value::Number(n) => {
                            if let Some(i) = n.as_i64() {
                                for (tag, new_val) in [
                                    ("inc", i.saturating_add(50_000)),
                                    ("zero", 0),
                                    ("eq_shift", i.saturating_sub(1)),
                                ] {
                                    let mut cloned = base.to_vec();
                                    if let FactRecord::Entity { attrs: ma, .. } = &mut cloned[idx] {
                                        ma.insert(k.clone(), serde_json::Value::from(new_val));
                                    }
                                    mutants.push((format!("mut:{id}.{k}={tag}"), cloned));
                                }
                            }
                        }
                        serde_json::Value::Bool(b) => {
                            let mut cloned = base.to_vec();
                            if let FactRecord::Entity { attrs: ma, .. } = &mut cloned[idx] {
                                ma.insert(k.clone(), serde_json::Value::Bool(!b));
                            }
                            mutants.push((format!("mut:{id}.{k}=flip"), cloned));
                        }
                        serde_json::Value::String(s) => {
                            if let Some(fi) = field_info
                                && let Ty::Enum(canon_enum) = &fi.ty
                            {
                                let cur = env.canonical_enum_variant(canon_enum, s);
                                if let Some(variants) = env.enums.get(canon_enum) {
                                    for other in variants {
                                        if Some(other.as_str()) != cur {
                                            let mut cloned = base.to_vec();
                                            if let FactRecord::Entity { attrs: ma, .. } =
                                                &mut cloned[idx]
                                            {
                                                ma.insert(
                                                    k.clone(),
                                                    serde_json::Value::String(other.clone()),
                                                );
                                            }
                                            mutants.push((format!("mut:{id}.{k}={other}"), cloned));
                                        }
                                    }
                                }
                            } else {
                                let mut cloned = base.to_vec();
                                if let FactRecord::Entity { attrs: ma, .. } = &mut cloned[idx] {
                                    ma.insert(
                                        k.clone(),
                                        serde_json::Value::String(format!("{s}_mutated")),
                                    );
                                }
                                mutants.push((format!("mut:{id}.{k}=rename"), cloned));
                            }
                        }
                        _ => {}
                    }
                }
            }
            FactRecord::Relation { name, from, .. } => {
                let mut cloned = base.to_vec();
                cloned.remove(idx);
                mutants.push((format!("mut:drop_rel:{from}.{name}"), cloned));
            }
        }
    }

    mutants
}

fn literal_to_json(lit: &Literal) -> serde_json::Value {
    match lit {
        Literal::String(s) => serde_json::Value::String(s.clone()),
        Literal::Int(n) => serde_json::Value::from(*n),
        Literal::Bool(b) => serde_json::Value::Bool(*b),
        Literal::EnumRef(qi) => serde_json::Value::String(qi.last().to_string()),
    }
}
