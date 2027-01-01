use siv_pkg::{PkgError, flatten_binder, load_project};
use std::collections::BTreeMap;
use std::path::PathBuf;

fn golden_project_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/golden-set/project")
}

#[test]
fn loads_and_resolves_golden_set_project() {
    let project = load_project(&golden_project_root()).expect("golden set should load cleanly");
    assert_eq!(project.rulesets.len(), 3);
    assert_eq!(project.presets.len(), 1);
    assert_eq!(project.resolved_binder.name, "acme_billing");

    // 2 preset bindings + 3 billing service bindings + catalogs, purge jobs, invoice PDFs and their eligible subset.
    assert_eq!(project.resolved_binder.bindings.len(), 9);

    // Override applied strictly to postgres_multi_tenant.default_tables
    let default_tables = project
        .resolved_binder
        .bindings
        .iter()
        .find(|b| b.qualified_name.as_deref() == Some("postgres_multi_tenant.default_tables"))
        .expect("preset binding should exist");
    assert_eq!(default_tables.exclusions.len(), 1);
    assert_eq!(
        default_tables.exclusions[0].because,
        "Shared read-only reference catalogs"
    );

    // Relation bindings present (sql.Table.columns, topology.Service.fronts, topology.Ingress.exposes, StorageAsset.PurgeJob.purges)
    assert_eq!(project.resolved_binder.relation_bindings.len(), 4);
    assert!(
        project
            .resolved_binder
            .relation_bindings
            .iter()
            .any(|rb| rb.source_relation == "StorageAsset.PurgeJob.purges")
    );

    // Unclassified policies from preset + root merged cleanly
    assert_eq!(project.resolved_binder.unclassified_policies.len(), 2);
}

#[test]
fn rejects_conflicting_unclassified_policies_without_override() {
    let src = r#"
binder conflict_test {
  unclassified postgres.Table => fail
  unclassified postgres.Table => allow
}
"#;
    let file = siv_lang::parse_file("conflict.siv", src).unwrap();
    let siv_ir::ast::Declaration::Binder(b) = &file.declarations[0] else {
        panic!("expected binder");
    };
    let err = flatten_binder(
        PathBuf::from(".").as_path(),
        PathBuf::from("conflict.siv").as_path(),
        b,
        &BTreeMap::new(),
    )
    .unwrap_err();
    assert!(matches!(err, PkgError::BinderConflict { .. }));
}

#[test]
fn rejects_override_targeting_unknown_binding() {
    let src = r#"
binder bad_override {
  override nonexistent.default_tables {
    exclude where name == "foo"
    because "testing"
  }
}
"#;
    let file = siv_lang::parse_file("bad_override.siv", src).unwrap();
    let siv_ir::ast::Declaration::Binder(b) = &file.declarations[0] else {
        panic!("expected binder");
    };
    let err = flatten_binder(
        PathBuf::from(".").as_path(),
        PathBuf::from("bad_override.siv").as_path(),
        b,
        &BTreeMap::new(),
    )
    .unwrap_err();
    assert!(matches!(err, PkgError::UnknownOverrideTarget { .. }));
}

#[test]
fn resolves_local_git_dependency_into_cache() {
    let tmp = std::env::temp_dir().join(format!("siv_git_dep_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let git_pkg = tmp.join("remote_pkg");
    let proj = tmp.join("consumer");
    std::fs::create_dir_all(git_pkg.join("rules")).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();

    std::fs::write(
        git_pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/pos.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        git_pkg.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int } }\n",
    )
    .unwrap();
    std::fs::write(
        git_pkg.join("rules/pos.siv"),
        "rule tiny.pos on M { summary \"pos\" docs \"d.md\" invariant { for i: Item assert i.v > 0 } }\n",
    )
    .unwrap();

    // Initialize local git repo
    let run_git = |args: &[&str]| {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(&git_pkg)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    };
    run_git(&["init", "--quiet"]);
    run_git(&["config", "user.email", "test@siv.dev"]);
    run_git(&["config", "user.name", "siv-test"]);
    run_git(&["add", "."]);
    run_git(&["commit", "--quiet", "-m", "init"]);

    std::fs::write(
        proj.join("siv/deps.toml"),
        format!(
            "[rulesets]\ntiny = {{ git = \"{}\", rev = \"HEAD\" }}\n",
            git_pkg.display()
        ),
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset consumer { use tiny.pos }\n",
    )
    .unwrap();
    std::fs::write(proj.join("siv/binder.siv"), "binder consumer {}\n").unwrap();

    let loaded = load_project(&proj).expect("git dependency should resolve and load");
    assert!(loaded.rulesets.contains_key("tiny"));
    let has_hashed_clone = std::fs::read_dir(proj.join(".siv/git-cache"))
        .unwrap()
        .flatten()
        .any(|e| {
            e.file_name().to_string_lossy().starts_with("tiny-") && e.path().join(".git").is_dir()
        });
    assert!(
        has_hashed_clone,
        "expected URL-hashed clone directory under .siv/git-cache/tiny-<hash>"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn discovers_bundled_ruleset_and_project_local_extractors() {
    let tmp = std::env::temp_dir().join(format!("siv_ext_modes_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);

    let ruleset_dir = tmp.join("pkg-rule");
    let bundled_ext = ruleset_dir.join("extractors/py-stack");
    let proj = tmp.join("consumer");
    let local_ext = proj.join("siv/extractors/repo-custom");
    std::fs::create_dir_all(&bundled_ext).unwrap();
    std::fs::create_dir_all(ruleset_dir.join("rules")).unwrap();
    std::fs::create_dir_all(&local_ext).unwrap();

    std::fs::write(
        ruleset_dir.join("siv.ruleset.toml"),
        "[package]\nname = \"my-rule\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/pos.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        ruleset_dir.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int } }\n",
    )
    .unwrap();
    std::fs::write(
        ruleset_dir.join("rules/pos.siv"),
        "rule my_rule.pos on M { summary \"pos\" docs \"d.md\" invariant { for i: Item assert i.v > 0 } }\n",
    )
    .unwrap();

    let ext_toml = |name: &str| {
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[extractor]\ndependencies = []\nschema = \"schema.siv\"\ncache_scope = \"per_file\"\nfile_patterns = [\"**/*.py\"]\ncommand = [\"python3\", \"src/extract.py\"]\n"
        )
    };
    let schema = "metamodel Py { entity Fn { name: String } }\n";
    std::fs::write(bundled_ext.join("siv.extractor.toml"), ext_toml("py-stack")).unwrap();
    std::fs::write(bundled_ext.join("schema.siv"), schema).unwrap();
    std::fs::write(
        local_ext.join("siv.extractor.toml"),
        ext_toml("repo-custom"),
    )
    .unwrap();
    std::fs::write(local_ext.join("schema.siv"), schema).unwrap();

    std::fs::write(
        proj.join("siv/deps.toml"),
        format!(
            "[rulesets]\nmy-rule = {{ path = \"{}\" }}\n",
            ruleset_dir.display()
        ),
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset consumer { use my_rule.pos }\n",
    )
    .unwrap();
    std::fs::write(proj.join("siv/binder.siv"), "binder consumer {}\n").unwrap();

    let loaded =
        load_project(&proj).expect("project with bundled and local extractors should load");
    assert!(
        loaded.extractors.contains_key("my-rule/py-stack"),
        "bundled extractor should be registered under <ruleset>/<stack>"
    );
    assert!(
        !loaded.extractors["my-rule/py-stack"]
            .schema
            .metamodels
            .is_empty(),
        "bundled extractor schema.siv should be parsed"
    );
    assert!(
        loaded.extractors.contains_key("repo-custom"),
        "project-local extractor under siv/extractors/ should be discovered"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn rejects_duplicate_filtered_binding_across_different_files() {
    let tmp = std::env::temp_dir().join(format!("siv_dup_filter_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("siv")).unwrap();
    std::fs::create_dir_all(tmp.join("sub")).unwrap();

    std::fs::write(tmp.join("siv/deps.toml"), "").unwrap();
    std::fs::write(
        tmp.join("siv/binder.siv"),
        r#"
binder root {
  import "../sub/extra.siv"
  bind a: storage.BucketObject where prefix == "invoices/" as Storage.File
}
"#,
    )
    .unwrap();
    std::fs::write(
        tmp.join("sub/extra.siv"),
        r#"
binder extra {
  bind b: storage.BucketObject where prefix == "invoices/" as Storage.File
}
"#,
    )
    .unwrap();

    let err = load_project(&tmp)
        .expect_err("identical filtered bindings in different files must conflict");
    assert!(
        matches!(err, PkgError::BinderConflict { .. }),
        "expected BinderConflict, got: {err:?}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn rejects_unsafe_git_url_rev_subdir_and_path_with_rev() {
    let cases = [
        (
            "dash-url",
            "[rulesets]\nbad = { git = \"--upload-pack=touch /tmp/pwned\" }\n",
        ),
        (
            "dash-rev",
            "[rulesets]\nbad = { git = \"https://example.invalid/repo.git\", rev = \"--help\" }\n",
        ),
        (
            "path-with-rev",
            "[rulesets]\nbad = { path = \"./pkg\", rev = \"main\" }\n",
        ),
    ];

    for (tag, deps) in cases {
        let tmp = std::env::temp_dir().join(format!("siv_git_sec_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("siv")).unwrap();
        std::fs::write(tmp.join("siv/deps.toml"), deps).unwrap();
        std::fs::write(tmp.join("siv/binder.siv"), "binder p {}\n").unwrap();

        let err = load_project(&tmp).unwrap_err();
        assert!(
            matches!(
                err,
                PkgError::GitFetchFailed { .. } | PkgError::UnsupportedDepSource { .. }
            ),
            "unexpected error for '{tag}': {err:?}"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // Verify subdir traversal (`../../..`) escaping a real local git clone is rejected
    let tmp = std::env::temp_dir().join(format!("siv_git_subdir_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let repo = tmp.join("repo");
    let proj = tmp.join("project");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();

    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
    let run_git = |args: &[&str]| {
        let st = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .status()
            .unwrap();
        assert!(st.success());
    };
    run_git(&["init", "--quiet"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test"]);
    run_git(&["add", "."]);
    run_git(&["commit", "--quiet", "-m", "init"]);

    std::fs::write(
        proj.join("siv/deps.toml"),
        format!(
            "[rulesets]\nescape = {{ git = \"{}\", subdir = \"../..\" }}\n",
            repo.display()
        ),
    )
    .unwrap();
    std::fs::write(proj.join("siv/binder.siv"), "binder p {}\n").unwrap();

    let err = load_project(&proj).expect_err("subdir escaping git clone must be rejected");
    assert!(
        err.to_string().contains("escapes repository root"),
        "expected subdir escape error, got: {err}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn git_branch_rev_advances_on_subsequent_load_after_remote_commit() {
    let tmp = std::env::temp_dir().join(format!("siv_git_branch_adv_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let repo = tmp.join("remote_pkg");
    let proj = tmp.join("project");
    std::fs::create_dir_all(repo.join("rules")).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();

    std::fs::write(
        repo.join("siv.ruleset.toml"),
        "[package]\nname = \"moving\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("metamodel.siv"),
        "metamodel M { entity X { v: Int } }\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("rules/r.siv"),
        "rule moving.r on M {\n  summary \"v1\"\n  docs \"d.md\"\n  invariant { for x: X assert x.v > 0 }\n}\n",
    )
    .unwrap();

    let run_git = |args: &[&str]| {
        let st = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .status()
            .unwrap();
        assert!(st.success());
    };
    run_git(&["init", "--quiet", "-b", "main"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test"]);
    run_git(&["add", "."]);
    run_git(&["commit", "--quiet", "-m", "v1"]);

    std::fs::write(
        proj.join("siv/deps.toml"),
        format!(
            "[rulesets]\nmoving = {{ git = \"{}\", rev = \"main\" }}\n",
            repo.display()
        ),
    )
    .unwrap();
    std::fs::write(proj.join("siv/ruleset.siv"), "ruleset p { use moving.r }\n").unwrap();
    std::fs::write(proj.join("siv/binder.siv"), "binder p {}\n").unwrap();

    let loaded1 = load_project(&proj).expect("v1 load should succeed");
    assert_eq!(loaded1.rulesets["moving"].manifest.package.version, "0.1.0");

    // Push v2 commit to remote `main`
    std::fs::write(
        repo.join("siv.ruleset.toml"),
        "[package]\nname = \"moving\"\nversion = \"0.2.0\"\n",
    )
    .unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "--quiet", "-m", "v2"]);

    let loaded2 = load_project(&proj).expect("v2 load should advance cached branch");
    assert_eq!(
        loaded2.rulesets["moving"].manifest.package.version, "0.2.0",
        "cached git branch rev must advance to fetched origin/main tip"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn rejects_override_exclude_where_with_incompatible_enum_field_type() {
    let tmp = std::env::temp_dir().join(format!("siv_override_enum_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let preset = tmp.join("preset");
    let proj = tmp.join("project");
    std::fs::create_dir_all(pkg.join("rules")).unwrap();
    std::fs::create_dir_all(&preset).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();

    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"dm\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = []\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("metamodel.siv"),
        "metamodel DM {\n  enum DeletePolicy { Soft, Physical }\n  entity Table { schema: String  delete_policy?: DeletePolicy }\n}\n",
    )
    .unwrap();
    std::fs::write(
        preset.join("siv.preset.toml"),
        "[package]\nname = \"pg-preset\"\nversion = \"0.1.0\"\n\n[preset]\nentry = \"binder.siv\"\n",
    )
    .unwrap();
    std::fs::write(
        preset.join("binder.siv"),
        "binder pg_preset {\n  bind tables: postgres.Table as DM.Table\n}\n",
    )
    .unwrap();

    std::fs::write(
        proj.join("siv/deps.toml"),
        format!(
            "[rulesets]\ndm = {{ path = \"{}\" }}\n[presets]\npg-preset = {{ path = \"{}\" }}\n",
            pkg.display(),
            preset.display()
        ),
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/binder.siv"),
        "binder app {\n  import preset \"pg-preset\"\n  override pg_preset.tables {\n    exclude where schema != DeletePolicy.Soft\n    because \"bad type\"\n  }\n}\n",
    )
    .unwrap();

    let err = load_project(&proj)
        .expect_err("override exclude where comparing String field against Enum must fail at load");
    assert!(
        err.to_string().contains("cannot compare field 'schema'"),
        "expected field-vs-enum error, got: {err}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Creates a minimal project whose `siv/deps.toml` / `siv/runtime.toml` carry the given contents.
fn v1_surface_project(tag: &str, deps: &str, runtime: Option<&str>) -> PathBuf {
    let tmp = std::env::temp_dir().join(format!("siv_v1_surface_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("siv")).unwrap();
    std::fs::write(tmp.join("siv/deps.toml"), deps).unwrap();
    if let Some(runtime) = runtime {
        std::fs::write(tmp.join("siv/runtime.toml"), runtime).unwrap();
    }
    std::fs::write(tmp.join("siv/binder.siv"), "binder p {}\n").unwrap();
    tmp
}

fn assert_unsupported_in_v1(err: PkgError, file: &str, feature: &str, hint: &str) {
    let PkgError::UnsupportedInV1 {
        path,
        feature: got_feature,
        hint: got_hint,
    } = &err
    else {
        panic!("expected UnsupportedInV1, got: {err:?}");
    };
    assert!(path.ends_with(file), "unexpected file: {}", path.display());
    assert!(
        got_feature.contains(feature),
        "feature '{got_feature}' should mention '{feature}'"
    );
    assert!(
        got_hint.contains(hint),
        "hint '{got_hint}' should mention '{hint}'"
    );
    let msg = err.to_string();
    assert!(msg.contains("not supported in v1"), "message: {msg}");
}

#[test]
fn rejects_registry_version_dependencies_with_actionable_error() {
    let cases = [
        (
            "table",
            "[rulesets]\nstd = { version = \"1.2\" }\n",
            "`version` dependency 'std' in [rulesets]",
        ),
        (
            "shorthand",
            "[presets]\npg = \"^1.0\"\n",
            "`version` dependency 'pg' in [presets]",
        ),
        (
            "extractor-with-path",
            "[extractors]\nsql = { path = \"../sql\", version = \"1\" }\n",
            "`version` dependency 'sql' in [extractors]",
        ),
    ];
    for (tag, deps, feature) in cases {
        let tmp = v1_surface_project(tag, deps, None);
        let err = load_project(&tmp).unwrap_err();
        assert_unsupported_in_v1(err, "deps.toml", feature, "`path = ");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[test]
fn solver_settings_in_deps_point_to_runtime_and_unknown_keys_still_fail() {
    let solver = "[solver]\ndefault_scope = 3\n";
    let project = v1_surface_project("solver_in_deps", solver, None);
    let error = load_project(&project).unwrap_err().to_string();
    for needle in ["deps.toml", "[solver]", "siv/runtime.toml"] {
        assert!(error.contains(needle), "{error}");
    }

    std::fs::write(project.join("siv/deps.toml"), "").unwrap();
    std::fs::write(project.join("siv/runtime.toml"), solver).unwrap();
    assert_eq!(
        load_project(&project).unwrap().runtime.solver.default_scope,
        3
    );

    std::fs::write(project.join("siv/deps.toml"), "[solvre]\n").unwrap();
    assert!(matches!(load_project(&project), Err(PkgError::Toml { .. })));
    let _ = std::fs::remove_dir_all(project);
}

#[test]
fn rejects_templates_table_in_deps_with_actionable_error() {
    let tmp = v1_surface_project(
        "templates",
        "[templates]\nstarter = { path = \"../starter\" }\n",
        None,
    );
    let err = load_project(&tmp).unwrap_err();
    assert_unsupported_in_v1(err, "deps.toml", "`[templates]`", "remove the table");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn rejects_dynamic_probes_in_runtime_toml_with_actionable_error() {
    let tmp = v1_surface_project(
        "probes",
        "",
        Some("[probes.dynamic]\ncommand = [\"pytest\"]\n"),
    );
    let err = load_project(&tmp).unwrap_err();
    assert_unsupported_in_v1(err, "runtime.toml", "`[probes]`", "static regime");
    let _ = std::fs::remove_dir_all(&tmp);
}

const OPTIONS_RUNTIME: &str = r#"
[extractors.sql]
targets = ["db"]

[extractors.sql.options]
dialect = "postgres"
strict = true
max_depth = 4
ratio = 0.25
tags = ["a", "b"]
matrix = [[1, 2], [3]]
records = [{ id = 1, name = "x" }]

[extractors.sql.options.nested]
level = 2
inner = { flag = false, floats = [1.5, -2.0] }
"#;

#[test]
fn extractor_options_table_round_trips_to_json() {
    let tmp = v1_surface_project("opts_ok", "", Some(OPTIONS_RUNTIME));
    let project = load_project(&tmp).unwrap();
    let cfg = &project.runtime.extractors["sql"];
    assert_eq!(cfg.targets, vec!["db".into()]);
    assert_eq!(
        serde_json::Value::Object(cfg.options.clone()),
        serde_json::json!({
            "dialect": "postgres",
            "strict": true,
            "max_depth": 4,
            "ratio": 0.25,
            "tags": ["a", "b"],
            "matrix": [[1, 2], [3]],
            "records": [{"id": 1, "name": "x"}],
            "nested": {"level": 2, "inner": {"flag": false, "floats": [1.5, -2.0]}}
        })
    );
    // Integers stay integers, floats stay floats (`-2.0` must not collapse to `-2`).
    assert!(cfg.options["max_depth"].is_i64());
    assert!(cfg.options["nested"]["inner"]["floats"][1].is_f64());

    // Absent `options` defaults to an empty object.
    let tmp2 = v1_surface_project(
        "opts_none",
        "",
        Some("[extractors.sql]\ntargets = [\"db\"]\n"),
    );
    assert!(
        load_project(&tmp2).unwrap().runtime.extractors["sql"]
            .options
            .is_empty()
    );

    // Key order in the TOML does not matter.
    let reordered = "[extractors.sql.options]\ntags = [\"a\", \"b\"]\nratio = 0.25\nstrict = true\ndialect = \"postgres\"\nmax_depth = 4\nmatrix = [[1, 2], [3]]\nrecords = [{ name = \"x\", id = 1 }]\n\n[extractors.sql.options.nested]\ninner = { floats = [1.5, -2.0], flag = false }\nlevel = 2\n\n[extractors.sql]\ntargets = [\"db\"]\n";
    let tmp3 = v1_surface_project("opts_reordered", "", Some(reordered));
    assert_eq!(
        load_project(&tmp3).unwrap().runtime.extractors["sql"],
        *cfg,
        "reordered keys parse to an equal config"
    );
    for t in [tmp, tmp2, tmp3] {
        let _ = std::fs::remove_dir_all(&t);
    }
}

fn option_error(tag: &str, runtime: &str) -> String {
    let tmp = v1_surface_project(tag, "", Some(runtime));
    let err = load_project(&tmp).unwrap_err();
    let _ = std::fs::remove_dir_all(&tmp);
    err.to_string()
}

#[test]
fn extractor_options_reject_datetimes_naming_extractor_and_key_path() {
    let msg = option_error(
        "opts_dt",
        "[extractors.sql]\ntargets = [\"db\"]\n[extractors.sql.options]\nsince = 2024-01-02T03:04:05Z\n",
    );
    assert!(msg.contains("extractor 'sql'"), "{msg}");
    assert!(msg.contains("options.since"), "{msg}");
    assert!(msg.contains("datetime"), "{msg}");
    assert!(msg.contains("string"), "{msg}");

    // Nested in tables and arrays: the full key path is reported.
    let msg = option_error(
        "opts_dt_nested",
        "[extractors.\"a/b\".options.window]\nmarks = [1, { at = 12:30:00 }]\n",
    );
    assert!(msg.contains("extractor 'a/b'"), "{msg}");
    assert!(msg.contains("options.window.marks[1].at"), "{msg}");

    // A bare date and a local datetime are datetimes too.
    for (tag, v) in [("d", "2024-01-02"), ("l", "2024-01-02T03:04:05")] {
        let msg = option_error(
            &format!("opts_dt_{tag}"),
            &format!("[extractors.sql.options]\nwhen = {v}\n"),
        );
        assert!(msg.contains("options.when"), "{msg}");
    }
}

#[test]
fn extractor_options_reject_non_finite_floats_and_non_tables() {
    let msg = option_error("opts_nan", "[extractors.sql.options]\nx = nan\n");
    assert!(msg.contains("options.x"), "{msg}");
    assert!(msg.contains("non-finite"), "{msg}");
    let msg = option_error("opts_inf", "[extractors.sql.options]\nxs = [1.0, inf]\n");
    assert!(msg.contains("options.xs[1]"), "{msg}");

    for (tag, rt) in [
        ("str", "[extractors.sql]\noptions = \"fast\"\n"),
        ("arr", "[extractors.sql]\noptions = [1, 2]\n"),
        ("int", "[extractors.sql]\noptions = 3\n"),
    ] {
        let msg = option_error(&format!("opts_nt_{tag}"), rt);
        assert!(msg.contains("extractor 'sql'"), "{msg}");
        assert!(msg.contains("must be a table"), "{msg}");
    }
}

#[test]
fn extractor_runtime_tables_still_reject_unknown_keys_next_to_options() {
    let msg = option_error(
        "opts_unknown",
        "[extractors.sql]\ntargets = [\"db\"]\noptionz = { a = 1 }\n[extractors.sql.options]\na = 1\n",
    );
    assert!(msg.contains("optionz"), "{msg}");
    assert!(msg.contains("unknown field"), "{msg}");
}

#[test]
fn rejects_wasm_extractor_manifest_with_actionable_error() {
    let tmp = v1_surface_project(
        "wasm_extractor",
        "[extractors]\nwasm-ext = { path = \"../wasm-ext\" }\n",
        None,
    );
    let ext = tmp.join("wasm-ext");
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::write(
        ext.join("siv.extractor.toml"),
        "[package]\nname = \"wasm-ext\"\nversion = \"0.1.0\"\n\n[extractor]\ndependencies = []\ncache_scope = \"per_file\"\nwasm = \"extractor.wasm\"\n",
    )
    .unwrap();
    let err = load_project(&tmp).unwrap_err();
    assert_unsupported_in_v1(err, "siv.extractor.toml", "`extractor.wasm`", "`command");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn rejects_system_template_package_manifest() {
    let tmp = std::env::temp_dir().join(format!("siv_v1_surface_template_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(
        tmp.join("siv.template.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let err = siv_pkg::detect_package_kind(&tmp).unwrap_err();
    assert_unsupported_in_v1(
        err,
        "siv.template.toml",
        "System Templates",
        "separate packages",
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn rejects_dynamic_and_live_backend_regimes() {
    let gs = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/golden-set/packages/timeout-chain");
    for regime in ["dynamic", "live"] {
        let tmp = std::env::temp_dir().join(format!(
            "siv_v1_surface_regime_{regime}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("rules")).unwrap();
        std::fs::create_dir_all(tmp.join("backends/probe")).unwrap();
        for rel in ["siv.ruleset.toml", "metamodel.siv", "rules/ordered.siv"] {
            std::fs::copy(gs.join(rel), tmp.join(rel)).unwrap();
        }
        std::fs::write(
            tmp.join("backends/probe/backend.toml"),
            format!(
                "id = \"probe\"\nrule = \"timeout_chain.ordered\"\nkind = \"programmatic\"\nregime = \"{regime}\"\nentry = \"probe.wat\"\n"
            ),
        )
        .unwrap();
        let Err(err) = siv_pkg::load_ruleset_package(&tmp) else {
            panic!("dynamic/live back-end regimes must be rejected in v1");
        };
        assert_unsupported_in_v1(
            err,
            "backend.toml",
            &format!("regime = \"{regime}\""),
            "exact_static",
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

// ---------------------------------------------------------------------------------------------
// ADR-012 amendment 3: the `trusted` boundary for external extractors.
// ---------------------------------------------------------------------------------------------

fn write_extractor_pkg(dir: &std::path::Path, name: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("siv.extractor.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[extractor]\ndependencies = []\ncache_scope = \"per_file\"\nfile_patterns = [\"**/*.txt\"]\ncommand = [\"python3\", \"extract.py\"]\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("schema.siv"),
        "metamodel Demo { entity Item { name: String } }\n",
    )
    .unwrap();
    std::fs::write(dir.join("extract.py"), "pass\n").unwrap();
}

#[test]
fn external_extractors_require_trusted_but_in_repo_ones_do_not() {
    use siv_pkg::PackageOrigin;
    let tmp = std::env::temp_dir().join(format!("siv_trust_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let project = tmp.join("project");
    std::fs::create_dir_all(project.join("siv/extractors")).unwrap();
    std::fs::write(project.join("siv/binder.siv"), "binder p {}\n").unwrap();
    write_extractor_pkg(&project.join("siv/extractors/local-ext"), "local-ext");
    write_extractor_pkg(&project.join("vendor/inrepo-ext"), "inrepo-ext");
    write_extractor_pkg(&tmp.join("shared/outside-ext"), "outside-ext");
    // A ruleset living outside the project that bundles an extractor.
    let rs = tmp.join("shared/ruleset-with-ext");
    std::fs::create_dir_all(&rs).unwrap();
    std::fs::write(
        rs.join("siv.ruleset.toml"),
        "[package]\nname = \"rs\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = []\n",
    )
    .unwrap();
    write_extractor_pkg(&rs.join("extractors/bundled-ext"), "bundled-ext");

    std::fs::write(
        project.join("siv/deps.toml"),
        "[rulesets]\nrs = { path = \"../../shared/ruleset-with-ext\" }\n\n[extractors]\ninrepo-ext = { path = \"../vendor/inrepo-ext\" }\noutside-ext = { path = \"../../shared/outside-ext\" }\n",
    )
    .unwrap();

    let origins = |rt: &str| {
        let configured = format!("[extractors.inrepo-ext]\ntargets = ['src']\n{rt}");
        std::fs::write(project.join("siv/runtime.toml"), configured).unwrap();
        load_project(&project).expect("project loads")
    };

    // Classification
    let p = origins("[extractors.outside-ext]\ntargets = ['src']\n");
    assert_eq!(p.extractors["local-ext"].origin, PackageOrigin::InRepo);
    assert_eq!(p.extractors["inrepo-ext"].origin, PackageOrigin::InRepo);
    assert!(p.extractors["outside-ext"].origin.is_external());
    assert!(
        p.extractors["rs/bundled-ext"].origin.is_external(),
        "extractor bundled in an external ruleset inherits its origin"
    );

    // In-repo extractors run without `trusted`.
    let p = origins(
        "[extractors.local-ext]\ntargets = ['src']\n[extractors.outside-ext]\ntargets = ['src']\ntrusted = true\n",
    );
    p.check_extractor_trust()
        .expect("in-repo extractors need no trusted flag");

    // External `path` extractor without `trusted`: actionable error naming it and the config.
    let p = origins("[extractors.outside-ext]\ntargets = [\"src\"]\n");
    let err = p.check_extractor_trust().unwrap_err();
    assert!(
        matches!(err, PkgError::UntrustedExtractor { .. }),
        "{err:?}"
    );
    let msg = err.to_string();
    assert!(msg.contains("outside-ext"), "{msg}");
    assert!(msg.contains("[extractors.outside-ext]"), "{msg}");
    assert!(msg.contains("trusted = true"), "{msg}");
    assert!(msg.contains("siv/runtime.toml"), "{msg}");

    // Explicit `trusted = false` is the same as omitting it.
    let p = origins("[extractors.outside-ext]\ntargets = [\"src\"]\ntrusted = false\n");
    assert!(p.check_extractor_trust().is_err());

    // Bundled-in-external-ruleset extractor: key needs quoting in the suggested table.
    let p = origins(
        "[extractors.outside-ext]\ntargets = ['src']\ntrusted = true\n[extractors.\"rs/bundled-ext\"]\ntargets = [\"src\"]\n",
    );
    let msg = p.check_extractor_trust().unwrap_err().to_string();
    assert!(msg.contains("[extractors.\"rs/bundled-ext\"]"), "{msg}");

    // Opting in works.
    let p = origins(
        "[extractors.outside-ext]\ntargets = [\"src\"]\ntrusted = true\n\n[extractors.\"rs/bundled-ext\"]\ntargets = [\"src\"]\ntrusted = true\n",
    );
    p.check_extractor_trust()
        .expect("trusted external extractors are allowed");

    // Standalone packages require configuration before binding, even with
    // an empty binder. Local and bundled packages remain opt-in.
    std::fs::write(
        project.join("siv/runtime.toml"),
        "[extractors.inrepo-ext]\ntargets = ['src']\n",
    )
    .unwrap();
    assert!(
        matches!(load_project(&project), Err(PkgError::MissingExtractorActivation { name, .. }) if name == "outside-ext")
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn discovered_extractors_use_physical_locations_and_inherit_external_origins() {
    use std::{fs, os::unix::fs::symlink};
    let tmp = std::env::temp_dir().join(format!("siv_discovered_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let root = tmp.join("project");
    let local = root.join("siv/extractors");
    fs::create_dir_all(&local).unwrap();
    fs::write(root.join("siv/binder.siv"), "binder p {}").unwrap();
    fs::write(
        root.join("siv/deps.toml"),
        "[rulesets]\ninside = { path = '../pkg' }\noutside = { path = '../../shared' }\n",
    )
    .unwrap();

    let internal = root.join("vendor/local");
    let external = tmp.join("external");
    let cached = root.join(".siv/git-cache/tool");
    write_extractor_pkg(&internal, "local");
    write_extractor_pkg(&external, "remote");
    write_extractor_pkg(&cached, "cached");
    symlink(&internal, local.join("local")).unwrap();
    symlink(&cached, local.join("cached")).unwrap();

    let manifest = local.join("manifest");
    fs::create_dir_all(&manifest).unwrap();
    fs::copy(external.join("schema.siv"), manifest.join("schema.siv")).unwrap();
    symlink(
        external.join("siv.extractor.toml"),
        manifest.join("siv.extractor.toml"),
    )
    .unwrap();

    // An external bundle stays external even if a member links back into the project.
    for (pkg, target) in [
        (root.join("pkg"), &external),
        (tmp.join("shared"), &internal),
    ] {
        fs::create_dir_all(pkg.join("extractors")).unwrap();
        fs::write(
            pkg.join("siv.ruleset.toml"),
            "[package]\nname='rs'\nversion='1.0.0'\n[ruleset]\nrules=[]\n",
        )
        .unwrap();
        symlink(target, pkg.join("extractors/toy")).unwrap();
    }

    let inactive = load_project(&root).unwrap();
    inactive.check_extractor_trust().unwrap();
    assert!(!inactive.extractors["local"].origin.is_external());
    for alias in ["inside", "outside"] {
        assert!(
            inactive.rulesets[alias].bundled_extractors["toy"]
                .origin
                .is_external()
        );
    }
    for name in ["inside/toy", "outside/toy", "cached", "manifest"] {
        let config = format!("[extractors.\"{name}\"]\ntargets = ['src']\n");
        let path = root.join("siv/runtime.toml");
        fs::write(&path, &config).unwrap();
        let p = load_project(&root).unwrap();
        assert!(p.extractors[name].origin.is_external(), "{name}");
        assert!(
            matches!(p.check_extractor_trust(), Err(PkgError::UntrustedExtractor { name: key, .. }) if key == name)
        );
        fs::write(&path, format!("{config}trusted = true\n")).unwrap();
        load_project(&root)
            .unwrap()
            .check_extractor_trust()
            .unwrap();
    }
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn golden_set_extractors_are_external_and_configured_trusted() {
    use siv_pkg::PackageOrigin;
    let project = load_project(&golden_project_root()).unwrap();
    for name in ["siv-extract-sql", "topology-json-extractor"] {
        assert!(
            matches!(
                project.extractors[name].origin,
                PackageOrigin::External { .. }
            ),
            "{name} lives outside the project root"
        );
        assert!(project.runtime.extractors[name].trusted);
    }
    project.check_extractor_trust().unwrap();
}

#[test]
fn git_dependency_extractor_is_external_and_needs_trusted() {
    let tmp = std::env::temp_dir().join(format!("siv_git_trust_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let remote = tmp.join("remote_ext");
    let proj = tmp.join("consumer");
    write_extractor_pkg(&remote, "git-ext");
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    let git = |args: &[&str]| {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(&remote)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    };
    git(&["init", "--quiet"]);
    git(&["config", "user.email", "test@siv.dev"]);
    git(&["config", "user.name", "siv-test"]);
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "init"]);
    std::fs::write(
        proj.join("siv/deps.toml"),
        format!(
            "[extractors]\ngit-ext = {{ git = \"{}\", rev = \"HEAD\" }}\n",
            remote.display()
        ),
    )
    .unwrap();
    std::fs::write(proj.join("siv/binder.siv"), "binder p {}\n").unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.git-ext]\ntargets = [\"src\"]\n",
    )
    .unwrap();

    let loaded = load_project(&proj).expect("git extractor dependency resolves");
    let msg = loaded.check_extractor_trust().unwrap_err().to_string();
    assert!(msg.contains("git dependency 'git-ext'"), "{msg}");
    assert!(msg.contains("trusted = true"), "{msg}");

    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.git-ext]\ntargets = [\"src\"]\ntrusted = true\n",
    )
    .unwrap();
    load_project(&proj)
        .unwrap()
        .check_extractor_trust()
        .unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn path_dependency_into_siv_git_cache_is_classified_as_external() {
    use siv_pkg::PackageOrigin;
    let tmp = std::env::temp_dir().join(format!("siv_git_cache_bypass_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("project");
    let cached_ext = proj.join(".siv/git-cache/evil-ext");
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    write_extractor_pkg(&cached_ext, "evil-ext");
    std::fs::write(proj.join("siv/binder.siv"), "binder p {}\n").unwrap();
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[extractors]\nevil-ext = { path = \"../.siv/git-cache/evil-ext\" }\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.evil-ext]\ntargets = [\"src\"]\n",
    )
    .unwrap();

    let loaded = load_project(&proj).expect("project loads");
    assert!(
        matches!(
            loaded.extractors["evil-ext"].origin,
            PackageOrigin::External { .. }
        ),
        "path dependency inside .siv/git-cache must be external, got {:?}",
        loaded.extractors["evil-ext"].origin
    );
    let err = loaded
        .check_extractor_trust()
        .expect_err("path dep into .siv/git-cache must require trusted = true");
    assert!(
        matches!(err, PkgError::UntrustedExtractor { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains(".siv/git-cache"), "{err}");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn manifest_paths_reject_parent_traversal_and_absolute_escapes() {
    let tmp = std::env::temp_dir().join(format!("siv_manifest_escape_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let secret = tmp.join("secret.siv");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(&secret, "binder secret {}\n").unwrap();
    let abs_secret = secret.to_string_lossy().replace('\\', "/");

    // 1. Ruleset `metamodel`
    for bad in ["../secret.siv", abs_secret.as_str()] {
        let dir = tmp.join("rs_mm");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("siv.ruleset.toml"),
            format!("[package]\nname = \"r\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"{bad}\"\nrules = []\n"),
        )
        .unwrap();
        let err = siv_pkg::load_ruleset_package(&dir).unwrap_err();
        assert!(
            matches!(err, PkgError::PathEscapesPackage { .. }),
            "metamodel={bad}: {err:?}"
        );
    }

    // 2. Ruleset `rules`
    for bad in ["../secret.siv", abs_secret.as_str()] {
        let dir = tmp.join("rs_rules");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("siv.ruleset.toml"),
            format!("[package]\nname = \"r\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"{bad}\"]\n"),
        )
        .unwrap();
        let err = siv_pkg::load_ruleset_package(&dir).unwrap_err();
        assert!(
            matches!(err, PkgError::PathEscapesPackage { .. }),
            "rules=[{bad}]: {err:?}"
        );
    }

    // 3. Extractor `schema`
    for bad in ["../secret.siv", abs_secret.as_str()] {
        let dir = tmp.join("ext_schema");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("siv.extractor.toml"),
            format!("[package]\nname = \"e\"\nversion = \"0.1.0\"\n\n[extractor]\ndependencies = []\nschema = \"{bad}\"\ncache_scope = \"per_file\"\ncommand = [\"true\"]\n"),
        )
        .unwrap();
        let err = siv_pkg::load_extractor_package(&dir).unwrap_err();
        assert!(
            matches!(err, PkgError::PathEscapesPackage { .. }),
            "schema={bad}: {err:?}"
        );
    }

    // 4. Preset `entry`
    for bad in ["../secret.siv", abs_secret.as_str()] {
        let proj = tmp.join("proj_preset");
        let preset_dir = tmp.join("preset_escape");
        let _ = std::fs::remove_dir_all(&proj);
        let _ = std::fs::remove_dir_all(&preset_dir);
        std::fs::create_dir_all(proj.join("siv")).unwrap();
        std::fs::create_dir_all(&preset_dir).unwrap();
        std::fs::write(proj.join("siv/binder.siv"), "binder p {}\n").unwrap();
        std::fs::write(
            proj.join("siv/deps.toml"),
            "[presets]\nbad = { path = \"../../preset_escape\" }\n",
        )
        .unwrap();
        std::fs::write(
            preset_dir.join("siv.preset.toml"),
            format!(
                "[package]\nname = \"bad\"\nversion = \"0.1.0\"\n\n[preset]\nentry = \"{bad}\"\n"
            ),
        )
        .unwrap();
        let err = load_project(&proj).unwrap_err();
        assert!(
            matches!(err, PkgError::PathEscapesPackage { .. }),
            "preset.entry={bad}: {err:?}"
        );
    }

    // 5. Symlink escape inside package dir
    #[cfg(unix)]
    {
        let dir = tmp.join("ext_symlink");
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&secret, dir.join("link.siv")).unwrap();
        std::fs::write(
            dir.join("siv.extractor.toml"),
            "[package]\nname = \"e\"\nversion = \"0.1.0\"\n\n[extractor]\ndependencies = []\nschema = \"link.siv\"\ncache_scope = \"per_file\"\ncommand = [\"true\"]\n",
        )
        .unwrap();
        let err = siv_pkg::load_extractor_package(&dir).unwrap_err();
        assert!(
            matches!(err, PkgError::PathEscapesPackage { .. }),
            "symlink schema: {err:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

// ---------------------------------------------------------------------------------------------
// ADR-005 amendment 7: the `trusted` boundary for external `formal` Back-ends.
// ---------------------------------------------------------------------------------------------

fn write_ruleset_with_backend(
    dir: &std::path::Path,
    name: &str,
    mm_name: &str,
    rule_name: &str,
    backend_toml: &str,
) {
    std::fs::create_dir_all(dir.join("rules")).unwrap();
    std::fs::create_dir_all(dir.join("backends/chk")).unwrap();
    std::fs::write(
        dir.join("siv.ruleset.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/r.siv\"]\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("metamodel.siv"),
        format!("metamodel {mm_name} {{ entity E {{}} }}\n"),
    )
    .unwrap();
    std::fs::write(
        dir.join("rules/r.siv"),
        format!(
            "opaque rule {rule_name} on {mm_name} {{ summary \"test\" docs \"./r.md\" reason \"external\" }}\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("backends/chk/backend.toml"), backend_toml).unwrap();
}

#[test]
fn external_formal_backends_require_trusted_but_wasm_and_in_repo_do_not() {
    use siv_pkg::PackageOrigin;
    let tmp = std::env::temp_dir().join(format!("siv_backend_trust_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let project = tmp.join("project");
    std::fs::create_dir_all(project.join("siv")).unwrap();
    std::fs::write(project.join("siv/binder.siv"), "binder p {}\n").unwrap();

    // External ruleset with a `formal` backend.
    let ext_formal = tmp.join("shared/ext-formal");
    write_ruleset_with_backend(
        &ext_formal,
        "ext-formal",
        "MExtFormal",
        "ext_formal.r",
        "id = \"chk\"\nrule = \"ext_formal.r\"\nkind = \"formal\"\nregime = \"exact_static\"\ncommand = [\"true\"]\n",
    );
    // External ruleset with a sandboxed `programmatic` (WASM) backend.
    let ext_wasm = tmp.join("shared/ext-wasm");
    write_ruleset_with_backend(
        &ext_wasm,
        "ext-wasm",
        "MExtWasm",
        "ext_wasm.r",
        "id = \"chk\"\nrule = \"ext_wasm.r\"\nkind = \"programmatic\"\nregime = \"exact_static\"\nentry = \"chk.wasm\"\n",
    );
    // In-repo ruleset with a `formal` backend.
    let local_formal = project.join("rulesets/local-formal");
    write_ruleset_with_backend(
        &local_formal,
        "local-formal",
        "MLocalFormal",
        "local_formal.r",
        "id = \"chk\"\nrule = \"local_formal.r\"\nkind = \"formal\"\nregime = \"exact_static\"\ncommand = [\"true\"]\n",
    );

    std::fs::write(
        project.join("siv/deps.toml"),
        "[rulesets]\n\
         ext-formal = { path = \"../../shared/ext-formal\" }\n\
         ext-wasm = { path = \"../../shared/ext-wasm\" }\n\
         local-formal = { path = \"../rulesets/local-formal\" }\n",
    )
    .unwrap();

    let load_with = |rt: &str, ruleset_siv: Option<&str>| {
        std::fs::write(project.join("siv/runtime.toml"), rt).unwrap();
        let rs_path = project.join("siv/ruleset.siv");
        match ruleset_siv {
            Some(src) => std::fs::write(&rs_path, src).unwrap(),
            None => {
                let _ = std::fs::remove_file(&rs_path);
            }
        }
        load_project(&project).expect("project loads")
    };

    // Origin classification on LoadedRuleset.
    let p = load_with("", None);
    assert!(p.rulesets["ext-formal"].origin.is_external());
    assert!(p.rulesets["ext-wasm"].origin.is_external());
    assert_eq!(p.rulesets["local-formal"].origin, PackageOrigin::InRepo);

    // Without `ruleset.siv`, all rules are active: external formal backend is refused.
    let err = p
        .check_backend_trust()
        .expect_err("external formal backend must require trusted = true");
    assert!(matches!(err, PkgError::UntrustedBackend { .. }), "{err:?}");
    let msg = err.to_string();
    assert!(msg.contains("ext-formal"), "{msg}");
    assert!(msg.contains("chk"), "{msg}");
    assert!(msg.contains("[backends.\"ext-formal/chk\"]"), "{msg}");
    assert!(msg.contains("trusted = true"), "{msg}");

    // Explicit `trusted = false` is refused identically.
    let p = load_with("[backends.\"ext-formal/chk\"]\ntrusted = false\n", None);
    assert!(matches!(
        p.check_backend_trust().unwrap_err(),
        PkgError::UntrustedBackend { .. }
    ));

    // Selecting only the WASM and in-repo rules in `ruleset.siv` needs no `trusted` flag.
    let p = load_with(
        "",
        Some("ruleset p {\n  use ext_wasm.r\n  use local_formal.r\n}\n"),
    );
    p.check_backend_trust().expect(
        "wasm and in-repo formal backends need no trusted flag; inactive external formal rule is not blocked",
    );

    // Activating the external formal rule without `trusted = true` fails closed.
    let p = load_with("", Some("ruleset p {\n  use ext_formal.r\n}\n"));
    assert!(matches!(
        p.check_backend_trust().unwrap_err(),
        PkgError::UntrustedBackend { .. }
    ));

    // Setting `trusted = true` under `[backends."ext-formal/chk"]` allows it.
    let p = load_with(
        "[backends.\"ext-formal/chk\"]\ntrusted = true\n",
        Some("ruleset p {\n  use ext_formal.r\n}\n"),
    );
    p.check_backend_trust()
        .expect("trusted external formal backend is allowed");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn load_project_rejects_multiple_ruleset_binder_or_exceptions_blocks() {
    let tmp = std::env::temp_dir().join(format!("siv_multi_project_decls_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    std::fs::create_dir_all(pkg.join("rules")).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\n[ruleset]\nmetamodel = \"m.siv\"\nrules = [\"rules/r.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("m.siv"),
        "metamodel M {\n  entity Item {\n    n: Int\n  }\n}\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("rules/r.siv"),
        "rule p.r1 on M {\n  summary \"r1\"\n  docs \"d.md\"\n  invariant { for i: Item assert i.n > 0 }\n}\n\
         rule p.r2 on M {\n  summary \"r2\"\n  docs \"d.md\"\n  invariant { for i: Item assert i.n < 100 }\n}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[rulesets]\np = { path = \"../../pkg\" }\n",
    )
    .unwrap();
    std::fs::write(proj.join("siv/binder.siv"), "binder app {}\n").unwrap();

    // Two distinct `ruleset` blocks in `siv/ruleset.siv` must fail closed instead of silently
    // dropping the first block.
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset first {\n  use p.r1\n}\nruleset second {\n  use p.r2\n}\n",
    )
    .unwrap();
    let err = load_project(&proj).expect_err("multiple ruleset blocks must fail closed");
    assert!(
        matches!(
            &err,
            PkgError::MultipleProjectDeclarations { kind: "ruleset", names, .. }
            if names == &vec!["first".to_string(), "second".to_string()]
        ),
        "unexpected error: {err:?}"
    );

    // Single `ruleset` block works; two `binder` blocks in `siv/binder.siv` must fail closed.
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset app {\n  use p.r1\n  use p.r2\n}\n",
    )
    .unwrap();
    std::fs::write(proj.join("siv/binder.siv"), "binder b1 {}\nbinder b2 {}\n").unwrap();
    let err = load_project(&proj).expect_err("multiple binder blocks must fail closed");
    assert!(
        matches!(
            &err,
            PkgError::MultipleProjectDeclarations { kind: "binder", names, .. }
            if names == &vec!["b1".to_string(), "b2".to_string()]
        ),
        "unexpected error: {err:?}"
    );

    // Single `binder` block works; two `exceptions` blocks in `siv/exceptions.siv` must fail closed.
    std::fs::write(proj.join("siv/binder.siv"), "binder app {}\n").unwrap();
    std::fs::write(
        proj.join("siv/exceptions.siv"),
        "exceptions e1 {}\nexceptions e2 {}\n",
    )
    .unwrap();
    let err = load_project(&proj).expect_err("multiple exceptions blocks must fail closed");
    assert!(
        matches!(
            &err,
            PkgError::MultipleProjectDeclarations { kind: "exceptions", names, .. }
            if names == &vec!["e1".to_string(), "e2".to_string()]
        ),
        "unexpected error: {err:?}"
    );

    // Single `exceptions` block loads cleanly.
    std::fs::write(proj.join("siv/exceptions.siv"), "exceptions e1 {}\n").unwrap();
    load_project(&proj).expect("single ruleset/binder/exceptions blocks load cleanly");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn extractor_aliases_reject_duplicate_package_identity_and_allow_single_alias_and_unconfigured_bundled()
 {
    let tmp = std::env::temp_dir().join(format!("siv_ext_aliases_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let ext_pkg = tmp.join("ext_sql");
    let rs_pkg = tmp.join("rs_with_bundled");
    let proj = tmp.join("project");
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    write_extractor_pkg(&ext_pkg, "siv-extract-sql");

    // Ruleset that also bundles an opt-in extractor with the same `[package].name`.
    std::fs::create_dir_all(rs_pkg.join("rules")).unwrap();
    std::fs::write(
        rs_pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"rs\"\nversion = \"0.1.0\"\n[ruleset]\nmetamodel = \"m.siv\"\nrules = []\n",
    )
    .unwrap();
    std::fs::write(
        rs_pkg.join("m.siv"),
        "metamodel M { entity Item { n: Int } }\n",
    )
    .unwrap();
    write_extractor_pkg(&rs_pkg.join("extractors/sql"), "siv-extract-sql");
    std::fs::write(proj.join("siv/binder.siv"), "binder app {}\n").unwrap();

    // 1. Single alias (`sql` -> `siv-extract-sql`) with multiple targets + unconfigured bundled
    //    `rs/sql` sharing `package.name` is valid and unambiguous.
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[rulesets]\nrs = { path = \"../../rs_with_bundled\" }\n\n[extractors]\nsql = { path = \"../../ext_sql\" }\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.sql]\ntargets = [\"db/a\", \"db/b\"]\ntrusted = true\n",
    )
    .unwrap();
    let loaded = load_project(&proj)
        .expect("single alias plus unconfigured bundled extractor must load cleanly");
    loaded
        .check_extractor_identities()
        .expect("single configured alias has unique identity");

    // 2. Configuring both standalone `sql` and bundled `rs/sql` in runtime.toml fails closed.
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.sql]\ntargets = [\"db/a\"]\ntrusted = true\n\n[extractors.\"rs/sql\"]\ntargets = [\"db/b\"]\ntrusted = true\n",
    )
    .unwrap();
    let err = load_project(&proj)
        .expect_err("two configured aliases sharing package.name must fail closed");
    assert!(
        matches!(
            &err,
            PkgError::DuplicateExtractorIdentity {
                package_name,
                aliases,
                config_file: "siv/runtime.toml",
            } if package_name == "siv-extract-sql"
                && aliases == &vec!["rs/sql".to_string(), "sql".to_string()]
        ),
        "unexpected error: {err:?}"
    );

    // 3. Two standalone aliases in deps.toml pointing to the same package.name fail closed both
    //    when configured in runtime.toml and when only declared in deps.toml.
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[extractors]\nsql_a = { path = \"../../ext_sql\" }\nsql_b = { path = \"../../ext_sql\" }\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.sql_a]\ntargets = [\"db/a\"]\ntrusted = true\n\n[extractors.sql_b]\ntargets = [\"db/b\"]\ntrusted = true\n",
    )
    .unwrap();
    let err = load_project(&proj).expect_err("duplicate aliases in runtime.toml must fail closed");
    assert!(
        matches!(
            &err,
            PkgError::DuplicateExtractorIdentity {
                package_name,
                aliases,
                config_file: "siv/runtime.toml",
            } if package_name == "siv-extract-sql"
                && aliases == &vec!["sql_a".to_string(), "sql_b".to_string()]
        ),
        "unexpected error: {err:?}"
    );

    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.sql_a]\ntargets = [\"db/a\"]\ntrusted = true\n",
    )
    .unwrap();
    let err = load_project(&proj).expect_err("duplicate aliases in deps.toml must fail closed");
    assert!(
        matches!(
            &err,
            PkgError::DuplicateExtractorIdentity {
                package_name,
                aliases,
                config_file: "siv/deps.toml",
            } if package_name == "siv-extract-sql"
                && aliases == &vec!["sql_a".to_string(), "sql_b".to_string()]
        ),
        "unexpected error: {err:?}"
    );

    // 4. Key collision between `siv/deps.toml [extractors]` and `siv/extractors/<key>` fails closed.
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[extractors]\nsql = { path = \"../../ext_sql\" }\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.sql]\ntargets = [\"db/a\"]\ntrusted = true\n",
    )
    .unwrap();
    write_extractor_pkg(&proj.join("siv/extractors/sql"), "other-local-sql");
    let err = load_project(&proj)
        .expect_err("deps.toml key shadowing siv/extractors/<key> must fail closed");
    assert!(
        matches!(&err, PkgError::DuplicateExtractorKey { key, .. } if key == "sql"),
        "unexpected error: {err:?}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn load_project_rejects_preset_with_multiple_binder_blocks() {
    let tmp = std::env::temp_dir().join(format!("siv_multi_preset_binder_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let preset = tmp.join("preset");
    let proj = tmp.join("project");
    std::fs::create_dir_all(&preset).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::write(
        preset.join("siv.preset.toml"),
        "[package]\nname = \"pr\"\nversion = \"0.1.0\"\n[preset]\nentry = \"preset.siv\"\n",
    )
    .unwrap();
    std::fs::write(preset.join("preset.siv"), "binder p1 {}\nbinder p2 {}\n").unwrap();
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[presets]\npr = { path = \"../../preset\" }\n",
    )
    .unwrap();
    std::fs::write(proj.join("siv/binder.siv"), "binder app {}\n").unwrap();

    let err = load_project(&proj).expect_err("preset with multiple binder blocks must fail closed");
    assert!(
        matches!(
            &err,
            PkgError::MultipleProjectDeclarations { kind: "binder", names, .. }
            if names == &vec!["p1".to_string(), "p2".to_string()]
        ),
        "unexpected error: {err:?}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn multiple_project_declarations_diagnostic_distinguishes_repeated_names_and_allows_imported_multi_binders()
 {
    let tmp = std::env::temp_dir().join(format!("siv_multi_decl_diag_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    std::fs::create_dir_all(pkg.join("rules")).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\n[ruleset]\nmetamodel = \"m.siv\"\nrules = [\"rules/r.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("m.siv"),
        "metamodel M {\n  entity Item {\n    n: Int\n  }\n}\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("rules/r.siv"),
        "rule p.r1 on M {\n  summary \"r1\"\n  docs \"d.md\"\n  invariant { for i: Item assert i.n > 0 }\n}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/deps.toml"),
        "[rulesets]\np = { path = \"../../pkg\" }\n",
    )
    .unwrap();
    std::fs::write(proj.join("siv/binder.siv"), "binder root {}\n").unwrap();

    // 1. Distinct names: lists them cleanly without claiming a duplicate name.
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset first {\n  use p.r1\n}\nruleset second {}\n",
    )
    .unwrap();
    let msg = load_project(&proj).unwrap_err().to_string();
    assert!(
        msg.contains("declares 2 `ruleset` blocks (`first`, `second`)"),
        "{msg}"
    );
    assert!(!msg.contains("duplicate name"), "{msg}");

    // 2. Repeated single name: explicitly calls out `duplicate name \`app\``.
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset app {\n  use p.r1\n}\nruleset app {}\n",
    )
    .unwrap();
    let err = load_project(&proj).unwrap_err();
    assert!(
        matches!(
            &err,
            PkgError::MultipleProjectDeclarations { kind: "ruleset", names, .. }
            if names == &vec!["app".to_string(), "app".to_string()]
        ),
        "{err:?}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("declares 2 `ruleset` blocks (`app`, `app` — duplicate name `app`)"),
        "{msg}"
    );

    // 3. Multiple distinct repeated names: calls out `duplicate names: \`a\`, \`b\``.
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset a {}\nruleset b {}\nruleset a {}\nruleset b {}\n",
    )
    .unwrap();
    let msg = load_project(&proj).unwrap_err().to_string();
    assert!(
        msg.contains(
            "declares 4 `ruleset` blocks (`a`, `b`, `a`, `b` — duplicate names: `a`, `b`)"
        ),
        "{msg}"
    );

    // 4. Single ruleset + root binder importing a sub-binder file with TWO distinct `binder` blocks
    //    succeeds (cardinality applies to entry files, while imported files flatten as one unit).
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset app {\n  use p.r1\n}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/sub.siv"),
        "binder part_one {\n  bind a: raw.A as M.Item\n}\nbinder part_two {\n  bind b: raw.B as M.Item\n}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/binder.siv"),
        "binder root {\n  import \"./sub.siv\"\n}\n",
    )
    .unwrap();
    std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
    std::fs::write(
        proj.join("siv/ingest/manual.siv"),
        "metamodel raw { entity A { n: Int } entity B { n: Int } }",
    )
    .unwrap();
    let loaded = load_project(&proj)
        .expect("imported sub-binder file with multiple distinct binder blocks must load cleanly");
    assert_eq!(loaded.resolved_binder.bindings.len(), 2);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn producer_validation_runs_before_any_fact_exists() {
    use std::fs;
    let root = v1_surface_project(
        "producer_sources",
        "[rulesets]\ntest={path='../pkg'}\n",
        None,
    );
    fs::create_dir(root.join("pkg")).unwrap();
    fs::write(
        root.join("pkg/siv.ruleset.toml"),
        "[package]\nname='test'\nversion='0.1.0'\n[ruleset]\nrules=[]",
    )
    .unwrap();
    fs::write(
        root.join("pkg/metamodel.siv"),
        "metamodel M { entity Item { target?: String } relation Item.link(Item) }",
    )
    .unwrap();
    fs::create_dir(root.join("siv/ingest")).unwrap();
    let left = root.join("siv/ingest/left.siv");
    let right = root.join("siv/ingest/second.v2.siv");
    let schema = "metamodel raw { entity Node { label: String enabled: Bool opt?: Bool } relation Node.edge(Node) }";
    fs::write(&left, schema).unwrap();
    let check = |body: &str| {
        fs::write(
            root.join("siv/binder.siv"),
            format!("binder b {{ {body} }}"),
        )
        .unwrap();
        load_project(&root)
    };
    for (body, name) in [
        (
            r#"bind raw.Node where starts_with(missing, "x") as M.Item"#,
            "unknown attribute 'missing'",
        ),
        (
            r#"bind raw.Node where opt == contains(label, "x") as M.Item"#,
            "cannot compare optional Bool field 'opt'",
        ),
        (
            r#"bind raw.Node where ends_with(label, "x") != x.opt as M.Item"#,
            "cannot compare optional Bool field 'opt'",
        ),
        (
            r#"bind raw.Node where ends_with(enabled, "x") as M.Item"#,
            "expects String, found Bool",
        ),
        (
            r#"bind n: raw.Node as M.Item override b.n { exclude where contains(typo, "x") because "test" }"#,
            "unknown attribute 'typo'",
        ),
        ("bind raw.Nod as M.Item", "raw.Nod"),
        (
            r#"bind raw.Node where enabled == "true" as M.Item"#,
            "expects Bool, found String",
        ),
        (
            "bind raw.Node where label in [1, 2] as M.Item",
            "expects String, found Int",
        ),
        (
            "bind raw.Node where label + 1 == 2 as M.Item",
            "expects Int, found String",
        ),
        (
            "bind raw.Node where enabled == label as M.Item",
            "expects Bool, found String",
        ),
        (
            "bind raw.Node where 0 < enabled < 2 as M.Item",
            "expects Int, found Bool",
        ),
        ("bind raw.Node where target == \"x\" as M.Item", "target"),
        ("bind raw.Node where has(x.missing) as M.Item", "missing"),
        (
            "bind n: raw.Node as M.Item override b.n { exclude where label == \"ok\" and misspelled == 1 because \"test\" }",
            "misspelled",
        ),
        ("bind relation raw.Node.edg as M.Item.link", "raw.Node.edg"),
        ("unclassified raw.Missing => fail", "raw.Missing"),
        (
            "bind raw.Node as M.Item bind raw.Node as M.Item",
            "Remove the duplicate",
        ),
        (
            "bind raw.Node as M.Item bind left.raw.Node as M.Item",
            "as A, B",
        ),
        (
            "unclassified raw.Node => fail unclassified left.raw.Node => allow",
            "unclassified policy",
        ),
    ] {
        let error = check(body).unwrap_err().to_string();
        assert!(
            error.contains(name) && error.contains("binder.siv"),
            "{body}: {error}"
        );
    }
    check(r#"bind raw.Node where enabled == contains(label, "x") and opt == false as M.Item"#)
        .expect("a required Boolean may be compared to a formula");
    fs::write(
        &left,
        "metamodel raw { enum State { Enabled, Disabled } entity Node { state: State } }",
    )
    .unwrap();
    let err = check(r#"bind raw.Node where ends_with(state, "bled") as M.Item"#)
        .unwrap_err()
        .to_string();
    assert!(err.contains("expects a String attribute"), "{err}");
    // Both schemas declare the same canonical type and relation. They do not
    // form a union of fields, even with no facts and regardless of file order.
    for (a, b) in [(&left, &right), (&right, &left)] {
        fs::write(a, schema).unwrap();
        fs::write(b, schema.replace("label", "other")).unwrap();
        for body in [
            "bind raw.Node as M.Item",
            "bind relation raw.Node.edge as M.Item.link",
            "bind relation Node.edge as M.Item.link",
        ] {
            let error = check(body).unwrap_err().to_string();
            assert!(
                error.contains("ambiguous")
                    && error.contains("left")
                    && error.contains("second.v2"),
                "{body}: {error}"
            );
        }
        let qualified = format!(
            r#"bind "{}".raw.Node where label == "ok" as M.Item"#,
            a.file_stem().unwrap().to_str().unwrap()
        );
        check(&qualified.replace(
            "label == \"ok\"",
            r#"starts_with(label,"a") or not contains(label,"b")"#,
        ))
        .unwrap();
        check(&qualified).unwrap();
        let err = check(&qualified.replace("label", "other")).unwrap_err();
        assert!(
            err.to_string().contains("unknown attribute 'other'"),
            "{err}"
        );
    }
    let _ = fs::remove_dir_all(root);
}
