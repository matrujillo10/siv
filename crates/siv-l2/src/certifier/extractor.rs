//! Extractor-package certification: fact-schema validation, fixture comparison and the
//! determinism checks (see [`super::incremental`]).

use super::incremental::run_determinism_check;
use super::report::{ExtractorFixtureSummary, ExtractorL2Report};
use crate::error::{L2Error, Result};
use siv_ir::fact::FactRecord;
use siv_ir::manifest::ExtractorRuntimeConfig;
use siv_pkg::load_extractor_package;
use siv_store::ExtractorSchema;
use siv_store::{FactStore, parse_jsonl, run_cli_extractor};
use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

/// Runs L2 certification on an Extractor package (`siv.extractor.toml`, ADR-007 & ADR-012):
/// 1. Validates declared `schema.siv` and checks every emitted entity/attribute/relation against it.
/// 2. Verifies `l2/fixtures/{small,medium,large}/` against `expected.facts.jsonl`.
/// 3. Checks identity across clean roots, creation orders and cached runs, with additional
///    single-file edit checks for `cache_scope = "per_file"`.
pub fn certify_extractor_package(pkg_dir: &Path) -> Result<ExtractorL2Report> {
    let ext = load_extractor_package(pkg_dir)?;
    let schema = ExtractorSchema::new(ext.schema.clone());
    let mut schema_violations = Vec::new();
    let mut fixtures = Vec::new();
    let mut fixture_inputs: Vec<FixtureInput> = Vec::new();

    for size in ["small", "medium", "large"] {
        let fdir = pkg_dir.join("l2/fixtures").join(size);
        if !fdir.is_dir() {
            continue;
        }
        let expected_path = fdir.join("expected.facts.jsonl");
        if !expected_path.is_file() {
            fixtures.push(ExtractorFixtureSummary {
                size: size.to_string(),
                passed: false,
                expected_entities: 0,
                actual_entities: 0,
                expected_relations: 0,
                actual_relations: 0,
                detail: format!("missing {}", expected_path.display()),
            });
            continue;
        }

        let input_dir = if fdir.join("input").is_dir() {
            fdir.join("input")
        } else {
            fdir.clone()
        };
        let options = load_fixture_options(&fdir)?;
        fixture_inputs.push(FixtureInput {
            dir: input_dir.clone(),
            options: options.clone(),
        });

        let exp_src = fs::read_to_string(&expected_path).map_err(|source| L2Error::Io {
            path: expected_path.clone(),
            source,
        })?;
        let (expected_recs, _) = parse_jsonl(Cursor::new(exp_src))?;

        let mut store = FactStore::open_in_memory()?;
        let rt = ExtractorRuntimeConfig {
            targets: vec![siv_ir::manifest::ExtractorTarget::optional(".")],
            trusted: true,
            options,
            ..Default::default()
        };
        run_cli_extractor(&ext.root, &ext.manifest, &rt, &input_dir, &mut store, true)?;

        let actual_entities = store.load_all_entities()?;
        let actual_relations = store.load_all_relations()?;

        validate_facts_against_schema(
            &schema,
            size,
            &actual_entities,
            &actual_relations,
            &mut schema_violations,
        );

        let exp_ent_count = expected_recs
            .iter()
            .filter(|r| matches!(r, FactRecord::Entity { .. }))
            .count();
        let exp_rel_count = expected_recs
            .iter()
            .filter(|r| matches!(r, FactRecord::Relation { .. }))
            .count();

        let (matched, detail) =
            compare_extractor_output(&expected_recs, &actual_entities, &actual_relations);
        fixtures.push(ExtractorFixtureSummary {
            size: size.to_string(),
            passed: matched,
            expected_entities: exp_ent_count,
            actual_entities: actual_entities.len(),
            expected_relations: exp_rel_count,
            actual_relations: actual_relations.len(),
            detail,
        });
    }

    let (incremental_determinism_passed, incremental_determinism_detail) =
        if fixture_inputs.is_empty() {
            (None, None)
        } else {
            let outcome = run_determinism_check(&ext.root, &ext.manifest, &fixture_inputs)?;
            (Some(outcome.passed), Some(outcome.detail))
        };

    let certified = !fixtures.is_empty()
        && fixtures.iter().all(|f| f.passed)
        && schema_violations.is_empty()
        && incremental_determinism_passed.unwrap_or(true);

    Ok(ExtractorL2Report {
        package: ext.manifest.package.name,
        schema_checked: true,
        schema_violations,
        fixtures,
        incremental_determinism_passed,
        incremental_determinism_detail,
        certified,
    })
}

/// One certification fixture's input directory and the `options` it is run with.
pub(super) struct FixtureInput {
    pub(super) dir: PathBuf,
    pub(super) options: serde_json::Map<String, serde_json::Value>,
}

/// Reads the optional `options.json` of a fixture directory (`l2/fixtures/<size>/options.json`):
/// a JSON object passed to the extractor as the payload's `options`, so options-driven behaviour
/// can be certified. Absent file: no options (`{}`). Anything but a JSON object is an error
/// naming the file (never silently ignored).
fn load_fixture_options(fixture_dir: &Path) -> Result<serde_json::Map<String, serde_json::Value>> {
    let path = fixture_dir.join("options.json");
    if !path.exists() {
        return Ok(serde_json::Map::new());
    }
    let src = fs::read_to_string(&path).map_err(|source| L2Error::Io {
        path: path.clone(),
        source,
    })?;
    let invalid = |detail: String| L2Error::InvalidFixtureOptions {
        path: path.clone(),
        detail,
    };
    match serde_json::from_str::<serde_json::Value>(&src) {
        Ok(serde_json::Value::Object(map)) => Ok(map),
        Ok(other) => Err(invalid(format!(
            "expected a JSON object, found {}",
            json_kind(&other)
        ))),
        Err(e) => Err(invalid(format!("not valid JSON: {e}"))),
    }
}

fn json_kind(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

/// Verifies every emitted entity, attribute type, and relation against the extractor's `schema.siv` (ADR-012).
pub(super) fn validate_facts_against_schema(
    schema: &ExtractorSchema,
    fixture_size: &str,
    entities: &[siv_store::RawEntity],
    relations: &[siv_store::RawRelation],
    violations: &mut Vec<String>,
) {
    let types: BTreeMap<_, _> = entities
        .iter()
        .map(|e| (e.id.as_str(), e.fact_type.as_str()))
        .collect();
    for e in entities {
        schema.check_entity(&e.id, &e.fact_type, &e.attrs, |message| {
            violations.push(format!(
                "[{fixture_size}] {}:{}: {message}",
                e.source_file, e.line
            ));
        });
    }
    for r in relations {
        schema.check_relation(
            &r.name,
            &r.from_id,
            &r.to_ids,
            |id| types.get(id).copied(),
            |message| {
                violations.push(format!(
                    "[{fixture_size}] {}:{}: {message}",
                    r.source_file, r.line
                ));
            },
        );
    }
}

pub(super) fn compare_extractor_output(
    expected: &[FactRecord],
    actual_entities: &[siv_store::RawEntity],
    actual_relations: &[siv_store::RawRelation],
) -> (bool, String) {
    let mut exp_ent: BTreeMap<String, (String, BTreeMap<String, serde_json::Value>)> =
        BTreeMap::new();
    let mut exp_rel: Vec<(String, String, Vec<String>)> = Vec::new();
    for r in expected {
        match r {
            FactRecord::Header { .. } => {}
            FactRecord::Entity {
                id,
                fact_type,
                attrs,
                ..
            } => {
                exp_ent.insert(id.clone(), (fact_type.clone(), attrs.clone()));
            }
            FactRecord::Relation { name, from, to, .. } => {
                exp_rel.push((name.clone(), from.clone(), to.clone()));
            }
        }
    }
    exp_rel.sort();

    let mut act_ent: BTreeMap<String, (String, BTreeMap<String, serde_json::Value>)> =
        BTreeMap::new();
    for e in actual_entities {
        act_ent.insert(e.id.clone(), (e.fact_type.clone(), e.attrs.clone()));
    }
    let mut act_rel: Vec<(String, String, Vec<String>)> = actual_relations
        .iter()
        .map(|r| (r.name.clone(), r.from_id.clone(), r.to_ids.clone()))
        .collect();
    act_rel.sort();

    if exp_ent != act_ent {
        return (
            false,
            format!(
                "entity mismatch: expected {} entities, got {}",
                exp_ent.len(),
                act_ent.len()
            ),
        );
    }
    if exp_rel != act_rel {
        return (
            false,
            format!(
                "relation mismatch: expected {} relations, got {}",
                exp_rel.len(),
                act_rel.len()
            ),
        );
    }
    (true, "exact match".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_every_destination_of_a_unary_relation() {
        let file = siv_lang::parse_file(
            "schema.siv",
            "metamodel M { entity A {} entity B {} relation A.links(B) }",
        )
        .unwrap();
        let env = ExtractorSchema::new(siv_lang::typecheck_files(&[file]).unwrap().into());
        for (targets, expected) in [
            (r#"["b","c"]"#, None),
            (r#"["b","a"]"#, Some("got 'a' (M.A)")),
            ("[]", Some("no targets")),
        ] {
            let facts = r#"{"kind":"entity","id":"a","type":"M.A"}
{"kind":"entity","id":"b","type":"M.B"}
{"kind":"entity","id":"c","type":"M.B"}
{"kind":"relation","name":"M.A.links","from":"a","to":TARGETS}"#
                .replace("TARGETS", targets);
            let (records, _) = parse_jsonl(Cursor::new(facts)).unwrap();
            let mut store = FactStore::open_in_memory().unwrap();
            store
                .replace_scope_facts("demo", "1", "scope", "hash", &records)
                .unwrap();
            let mut violations = Vec::new();
            validate_facts_against_schema(
                &env,
                "small",
                &store.load_all_entities().unwrap(),
                &store.load_all_relations().unwrap(),
                &mut violations,
            );
            match expected {
                None => assert!(violations.is_empty(), "{violations:?}"),
                Some(msg) => assert!(
                    violations.len() == 1 && violations[0].contains(msg),
                    "{violations:?}"
                ),
            }
        }
    }
}
