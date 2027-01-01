use siv_l2::{certify_ruleset_package, replay_ruleset_scenarios, test_ruleset_package};
use siv_solver::SolverConfig;
use std::fs;
use std::path::PathBuf;

const RULES: &str = r#"
rule code.limit on Code {
  summary "Limit absolute complexity" docs "d.md"
  invariant { for f: Function assert f.complexity <= 15 }
}
temporal rule code.ratchet on Code {
  summary "Protect existing functions" docs "d.md"
  invariant { for f: Function when exists(previous.f) assert f.complexity <= previous.f.complexity }
}
temporal prohibition rule code.deleted on Code {
  summary "Preserve functions" docs "d.md"
  invariant { for f: previous.Function when deleted(f) }
}
"#;

const CASES: &str = r#"
scenario stable on Code expect pass {
  previous { Function before { complexity: 12 } }
  current { Function now { complexity: 12 } }
  pair now with before modified false
}
scenario increased on Code expect { code.limit: pass, code.ratchet: fail, code.deleted: pass } {
  previous { Function before { complexity: 12 } }
  current { Function now { complexity: 13 } }
  pair now with before modified true
}
scenario decreased on Code expect { code.limit: fail, code.ratchet: pass, code.deleted: pass } {
  previous { Function before { complexity: 20 } }
  current { Function now { complexity: 16 } }
  pair now with before modified true
}
scenario removed on Code expect { code.deleted: fail } {
  previous { Function old { complexity: 3 } }
  current {}
}
scenario reused on Code expect { code.deleted: fail, code.ratchet: pass } {
  previous { Function same { complexity: 3 } }
  current { Function same { complexity: 8 } }
}
scenario introduced on Code expect pass {
  previous {}
  current { Function new { complexity: 9 } }
}
"#;

struct Suite(PathBuf);
impl Suite {
    fn new(tag: &str, cases: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("siv-temporal-{tag}-{}", std::process::id()));
        fs::create_dir_all(dir.join("l2/scenarios")).unwrap();
        fs::create_dir_all(dir.join("rules")).unwrap();
        fs::write(dir.join("siv.ruleset.toml"),"[package]\nname=\"temporal\"\nversion=\"0.1.0\"\n[ruleset]\nmetamodel=\"metamodel.siv\"\nrules=[\"rules/history.siv\"]\n").unwrap();
        fs::write(
            dir.join("metamodel.siv"),
            "metamodel Code { entity Function { complexity: Int } entity Other { n: Int } }",
        )
        .unwrap();
        fs::write(dir.join("rules/history.siv"), RULES).unwrap();
        fs::write(dir.join("l2/scenarios/changes.siv"), cases).unwrap();
        Suite(dir)
    }
}

impl Drop for Suite {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn paired_scenarios_run_all_rules_and_replay_both_snapshots() {
    let suite = Suite::new("replay", CASES);
    let report = test_ruleset_package(&suite.0, None).unwrap();
    assert!(report.passed, "{report:#?}");
    assert_eq!(report.scenarios.len(), 6);
    let replay = replay_ruleset_scenarios(&suite.0, &suite.0).unwrap();
    assert_eq!(replay.scenarios.len(), 6);
    assert!(replay.scenarios.iter().all(|s| s.passed), "{replay:#?}");
    let deleted = replay
        .scenarios
        .iter()
        .flat_map(|s| &s.evidence)
        .filter(|e| e.rule == "code.deleted" && !e.violation_fingerprints.is_empty())
        .count();
    assert_eq!(deleted, 2);
}

#[test]
fn certification_cross_checks_synthetic_previous_worlds_in_sql() {
    assert_cross_checks(&Suite::new("certify", CASES));
}

fn assert_cross_checks(suite: &Suite) {
    if std::env::var("SIV_SKIP_Z3").as_deref() == Ok("1") {
        return;
    }
    let config = SolverConfig {
        scope: 2,
        ..SolverConfig::default()
    };
    let report = certify_ruleset_package(&suite.0, &config, 2).unwrap();
    assert!(report.certified, "{report:#?}");
    assert_eq!(report.backends.len(), 3);
    for result in &report.backends {
        assert!(result.negative_worlds_tested > 0, "{result:#?}");
        assert!(result.positive_worlds_tested > 0, "{result:#?}");
        assert_eq!(result.semantics_mismatches, 0);
    }
}

#[test]
fn undeclared_temporal_failure_blocks_otherwise_complete_suite() {
    let cases = format!(
        "{CASES}\n{}",
        r#"scenario surprise on Code expect { code.limit: pass } {
      previous { Function old { complexity: 1 } }
      current { Function new { complexity: 2 } }
      pair new with old modified true
    }"#
    );
    let suite = Suite::new("unexpected", &cases);
    let report = test_ruleset_package(&suite.0, None).unwrap();
    assert!(!report.passed, "{report:#?}");
    assert_eq!(report.scenarios.iter().filter(|s| !s.passed).count(), 1);
}

#[test]
fn no_implicit_empty_base_even_when_only_static_rule_has_an_expectation() {
    let suite = Suite::new(
        "missing",
        "scenario omitted on Code expect { code.limit: pass } { Function f { complexity: 12 } }",
    );
    let err = test_ruleset_package(&suite.0, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("previous {}"), "{err}");
    // An explicitly focused test of a static rule does not require history.
    test_ruleset_package(&suite.0, Some("code.limit")).unwrap();
}

#[test]
fn invalid_correspondences_and_malformed_previous_facts_are_rejected() {
    for (base, pair, detail) in [
        (
            "Function f { complexity: 1 }",
            "pair f with missing modified true",
            "invalid pair",
        ),
        (
            "Function f { complexity: 1 }",
            "pair f with f modified false pair f with f modified false",
            "duplicate correspondence",
        ),
        ("Function f { complexity: 1 }", "pair f with f", "modified"),
        (
            "Function f { complexity: 1 }",
            "pair f with f modified maybe",
            "modified",
        ),
        (
            "Other f { n: 1 }",
            "pair f with f modified false",
            "invalid pair",
        ),
        ("Function f {}", "", "missing required field"),
        (
            "Function f { complexity: 1 } Function f { complexity: 1 }",
            "",
            "duplicate instance",
        ),
    ] {
        let cases = format!(
            "scenario bad on Code expect pass {{ previous {{ {base} }} current {{ Function f {{ complexity: 1 }} }} {pair} }}"
        );
        let suite = Suite::new("invalid", &cases);
        let err = test_ruleset_package(&suite.0, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains(detail), "{err}");
    }
}

#[test]
fn can_exist_respects_explicit_pairs_flags_and_union_scope() {
    if std::env::var("SIV_SKIP_Z3").as_deref() == Ok("1") {
        return;
    }
    let model_file=siv_lang::parse_file("rules.siv",r#"
    metamodel Code { entity Function { label: String } }
    temporal rule code.keep on Code {
      summary "Keep original label on modification" docs "d.md"
      invariant { for f: Function when exists(previous.f) and modified(f) assert f.label == previous.f.label }
    }"#).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&model_file)).unwrap();
    let model = siv_solver::merge_l0_package(&env, &[model_file]).unwrap();
    // A standalone existential query must explicitly identify additions.
    // Leaving the whole previous context implicit would let Z3 invent a pair.
    let ask = |body: &str| {
        let src = format!("scenario query on Code expect fail {{ {body} }}");
        let file = siv_lang::parse_file("case.siv", &src).unwrap();
        let siv_ir::ast::Declaration::Scenario(sc) = &file.declarations[0] else {
            unreachable!()
        };
        siv_solver::check_can_exist(
            &model,
            sc,
            &SolverConfig {
                scope: 1,
                ..Default::default()
            },
        )
    };
    let missing = ask(r#"Function now { label: "new" }"#).unwrap_err();
    assert!(
        missing.to_string().contains("Supply both previous"),
        "{missing}"
    );
    assert!(
        ask(r#"previous {} current { Function now { label: "new" } }"#)
            .unwrap()
            .can_exist
    );
    let check = |pair: &str, scope| {
        let src = format!(
            r#"scenario rename on Code expect pass {{
          previous {{ Function old {{ label: "old" }} }}
          current {{ Function new {{ label: "new" }} }}
          {pair}
        }}"#
        );
        let file = siv_lang::parse_file("case.siv", &src).unwrap();
        let siv_ir::ast::Declaration::Scenario(sc) = &file.declarations[0] else {
            unreachable!()
        };
        siv_solver::check_can_exist(
            &model,
            sc,
            &SolverConfig {
                scope,
                ..Default::default()
            },
        )
    };
    assert!(
        check("pair new with old modified false", 1)
            .unwrap()
            .can_exist
    );
    assert!(
        !check("pair new with old modified true", 1)
            .unwrap()
            .can_exist
    );
    assert!(check("", 1).unwrap_err().to_string().contains("scope"));
    assert!(check("", 2).unwrap().can_exist);
}

#[test]
fn protected_replay_allows_preparing_both_sides_before_temporal_activation() {
    let stage = |name: &str, blocks: &str| {
        let fixture = Suite::new(
            name,
            &format!("scenario stable on Code expect pass {{ {blocks} }}"),
        );
        fs::write(
            fixture.0.join("rules/history.siv"),
            RULES.split("temporal rule").next().unwrap(),
        )
        .unwrap();
        fixture
    };
    let original = stage("original", "Function now { complexity: 12 }");
    let migrated = stage(
        "migrated",
        r#"
        previous { Function old { complexity: 12 } }
        current { Function now { complexity: 12 } }
        pair now with old modified false
    "#,
    );
    let temporal = Suite::new("adopt", CASES);
    let incompatible = replay_ruleset_scenarios(&original.0, &temporal.0).unwrap();
    assert_eq!(
        incompatible.compatibility,
        siv_l2::ReplayCompatibility::IncompatibleMetamodel
    );
    assert!(
        incompatible
            .incompatibility_detail
            .unwrap()
            .contains("previous {}")
    );
    for (before, after) in [
        (&original, &migrated),
        (&migrated, &migrated),
        (&migrated, &temporal),
    ] {
        let replay = replay_ruleset_scenarios(&before.0, &after.0).unwrap();
        assert_eq!(
            replay.compatibility,
            siv_l2::ReplayCompatibility::Compatible
        );
        assert_eq!(replay.scenarios.len(), 1);
        assert!(replay.scenarios[0].passed, "{replay:?}");
    }
}

#[test]
fn optional_field_presence_is_independent_between_snapshots() {
    let suite = Suite::new(
        "presence",
        r#"
    scenario same on Code expect pass {
      previous { Function x { annotation: "stable" } }
      current { Function y { annotation: "stable" } }
      pair y with x modified false
    }
    scenario lost on Code expect { code.preserve: fail } {
      previous { Function x { annotation: "stable" } }
      current { Function y {} }
      pair y with x modified true
    }
    scenario changed on Code expect { code.preserve: fail } {
      previous { Function x { annotation: "stable" } }
      current { Function y { annotation: "incompatible" } }
      pair y with x modified true
    }
    scenario gained on Code expect pass {
      previous { Function x {} }
      current { Function y { annotation: "stable" } }
      pair y with x modified true
    }
    "#,
    );
    fs::write(
        suite.0.join("metamodel.siv"),
        "metamodel Code { entity Function { annotation?: String } }",
    )
    .unwrap();
    let rule = r#"temporal rule code.preserve on Code {
      summary "Preserve an existing annotation" docs "d.md"
      invariant {
        for f: Function when exists(previous.f) and has(previous.f.annotation)
        assert has(f.annotation) and f.annotation == previous.f.annotation
      }
    }"#;
    let file = suite.0.join("rules/history.siv");
    fs::write(&file, rule).unwrap();
    let report = test_ruleset_package(&suite.0, None).unwrap();
    assert!(report.passed, "{report:#?}");
    if std::env::var("SIV_SKIP_Z3").as_deref() != Ok("1") {
        let config = SolverConfig {
            scope: 2,
            ..Default::default()
        };
        let report = certify_ruleset_package(&suite.0, &config, 3).unwrap();
        assert!(report.certified, "{report:#?}");
        assert!(report.backends[0].positive_worlds_tested > 0);
        assert!(report.backends[0].negative_worlds_tested > 0);
    }
    for (guard, expected) in [
        ("exists(previous.f) and ", "guard previous.f.annotation"),
        (
            " and has(previous.f.annotation)",
            "has(previous.f.annotation)",
        ),
        ("has(f.annotation) and ", "has(f.annotation)"),
    ] {
        fs::write(&file, rule.replace(guard, "")).unwrap();
        let err = test_ruleset_package(&suite.0, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains(expected), "{err}");
    }
}

#[test]
fn certify_totals_over_each_snapshot_separately_from_modified_pair_growth() {
    let suite = Suite::new(
        "totals",
        r#"
    scenario merged on Code expect { code.growth: fail, code.total: pass, code.population: pass } {
      previous { Function a { complexity: 5 } Function b { complexity: 7 } }
      current { Function c { complexity: 10 } }
      pair c with a modified true
    }
    scenario split on Code expect { code.growth: pass, code.total: pass, code.population: fail } {
      previous { Function a { complexity: 7 } }
      current { Function b { complexity: 5 } Function c { complexity: 2 } }
      pair b with a modified true
    }
    scenario first on Code expect { code.growth: pass, code.total: fail, code.population: fail } {
      previous {}
      current { Function a { complexity: 1 } }
    }
    scenario different_measurement on Code expect { code.growth: pass, code.total: fail, code.population: pass } {
      previous { Function a { complexity: 7 } }
      current { Function a { complexity: 8 } }
      pair a with a modified false
    }
    scenario stable on Code expect pass {
      previous { Function a { complexity: 7 } }
      current { Function a { complexity: 7 } }
      pair a with a modified true
    }
    "#,
    );
    // Aggregates include additions and deletions. Only the paired rule
    // consults the extractor's modification flag.
    fs::write(suite.0.join("rules/history.siv"), r#"
    temporal rule code.total on Code {
      summary "Keep total complexity from growing" docs "d.md"
      invariant { assert sum(f.complexity for f: Function) <= sum(previous.f.complexity for f: previous.Function) }
    }
    temporal rule code.population on Code {
      summary "Keep the function count from growing" docs "d.md"
      invariant { assert count(f: Function) <= count(f: previous.Function) }
    }
    temporal prohibition rule code.growth on Code {
      summary "Block increases in edited functions" docs "d.md"
      invariant { for f: Function when exists(previous.f) and modified(f) and f.complexity > previous.f.complexity }
    }
    "#).unwrap();
    let report = test_ruleset_package(&suite.0, None).unwrap();
    assert!(report.passed, "{report:#?}");
    assert_cross_checks(&suite);
}

#[test]
fn temporal_rules_reject_executable_backends_before_certification() {
    let suite = Suite::new("backend", CASES);
    let dir = suite.0.join("backends/extra");
    fs::create_dir_all(&dir).unwrap();
    for (name, execution) in [
        ("code.ratchet", "kind = 'formal'\ncommand = ['unused']"),
        (
            "code.deleted",
            "kind = 'programmatic'\nentry = 'unused.wasm'",
        ),
    ] {
        fs::write(
            dir.join("backend.toml"),
            format!("id = 'extra'\nrule = '{name}'\nregime = 'exact_static'\n{execution}\n"),
        )
        .unwrap();
        for err in [
            siv_pkg::load_ruleset_package(&suite.0)
                .unwrap_err()
                .to_string(),
            certify_ruleset_package(&suite.0, &SolverConfig::default(), 2)
                .unwrap_err()
                .to_string(),
        ] {
            assert!(
                err.contains("must target an opaque rule") && err.contains(name),
                "{err}"
            );
        }
    }
}

#[test]
fn text_matches_in_previous_aggregate_filters_cross_check_the_sql_oracle() {
    let suite = Suite::new(
        "text",
        r#"
    scenario kept on Code expect pass {
      previous { Active a { label: "old🚀" } }
      current { Active b { label: "api.🚀" } }
    }
    scenario lost on Code expect { code.labels: fail } {
      previous { Active a { label: "old🚀" } }
      current { Active b { label: "private.🚀" } }
    }
    "#,
    );
    fs::write(
        suite.0.join("metamodel.siv"),
        "metamodel Code { entity Function { label: String } subset Active of Function entity Spare { label: String } }",
    )
    .unwrap();
    fs::write(
        suite.0.join("rules/history.siv"),
        r#"
    temporal rule code.labels on Code {
      summary "Preserve API coverage" docs "d.md"
      invariant {
        assert count(f: Active where starts_with(f.label, "api.") and contains(f.label, "🚀"))
            >= count(g: previous.Active where ends_with(previous.g.label, "🚀"))
      }
    }
    "#,
    )
    .unwrap();
    let report = test_ruleset_package(&suite.0, None).unwrap();
    assert!(report.passed, "{report:#?}");
    if std::env::var("SIV_SKIP_Z3").as_deref() == Ok("1") {
        return;
    }
    let cfg = SolverConfig {
        scope: 2,
        ..Default::default()
    };
    let report = certify_ruleset_package(&suite.0, &cfg, 3).unwrap();
    assert!(report.certified, "{report:#?}");
    let [backend] = report.backends.as_slice() else {
        panic!("expected one rule")
    };
    assert!(backend.positive_worlds_tested > 0);
    assert!(backend.negative_worlds_tested > 0);
    assert_eq!(backend.semantics_mismatches, 0);
}
