use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};

#[derive(Deserialize)]
struct BackendInput {
    entities: Vec<ProjectedEntity>,
    relations: Vec<ProjectedRelation>,
}

#[derive(Deserialize)]
struct ProjectedEntity {
    id: String,
    types: Vec<String>,
    #[serde(default)]
    attrs: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    source_file: String,
    #[serde(default)]
    line: usize,
}

#[derive(Deserialize)]
struct ProjectedRelation {
    name: String,
    from: String,
    to: String,
}

#[derive(Serialize)]
struct FindingLine {
    kind: &'static str,
    entity_id: String,
    message: String,
    source_file: String,
    line: usize,
}

fn main() {
    let mut raw = String::new();
    io::stdin().read_to_string(&mut raw).expect("read stdin");
    let input: BackendInput = serde_json::from_str(&raw).expect("parse BackendInput");

    let mut findings = 0usize;
    let by_id: HashMap<&str, &ProjectedEntity> =
        input.entities.iter().map(|e| (e.id.as_str(), e)).collect();

    let mut fronts: Vec<(&str, &str)> = Vec::new();
    let mut exposes: Vec<(&str, &str)> = Vec::new();
    for rel in &input.relations {
        if rel.name == "ServiceBoundary.Gateway.fronts" || rel.name.ends_with(".fronts") {
            fronts.push((rel.from.as_str(), rel.to.as_str()));
        } else if rel.name == "ServiceBoundary.Ingress.exposes" || rel.name.ends_with(".exposes") {
            exposes.push((rel.from.as_str(), rel.to.as_str()));
        }
    }

    for &(gw_id, wk_id) in &fronts {
        let (Some(gw), Some(wk)) = (by_id.get(gw_id), by_id.get(wk_id)) else {
            continue;
        };
        if !has_type(gw, "ServiceBoundary.Gateway") || !has_type(wk, "ServiceBoundary.Worker") {
            continue;
        }
        for &(ing_id, gw2_id) in &exposes {
            if gw2_id != gw_id {
                continue;
            }
            let Some(ing) = by_id.get(ing_id) else {
                continue;
            };
            if !has_type(ing, "ServiceBoundary.Ingress") {
                continue;
            }

            let wk_t = get_i64(wk, "timeout_ms");
            let gw_t = get_i64(gw, "timeout_ms");
            let ing_t = get_i64(ing, "timeout_ms");

            let valid = match (wk_t, gw_t, ing_t) {
                (Some(w), Some(g), Some(i)) => w < g && g < i,
                _ => false,
            };

            if !valid {
                let f = FindingLine {
                    kind: "finding",
                    entity_id: wk.id.clone(),
                    message: format!(
                        "Timeout chain violated: worker ({wk_t:?}ms) < gateway ({gw_t:?}ms) < ingress ({ing_t:?}ms)"
                    ),
                    source_file: wk.source_file.clone(),
                    line: wk.line,
                };
                println!("{}", serde_json::to_string(&f).unwrap());
                findings += 1;
            }
        }
    }

    // Mandatory closing record (ADR-005 Amendment 1): without it `siv` reports ERROR.
    let status = if findings == 0 { "pass" } else { "fail" };
    println!("{{\"kind\":\"done\",\"status\":\"{status}\"}}");
}

fn has_type(e: &ProjectedEntity, ty: &str) -> bool {
    e.types.iter().any(|t| t == ty)
}

fn get_i64(e: &ProjectedEntity, key: &str) -> Option<i64> {
    e.attrs.get(key).and_then(|v| v.as_i64())
}
