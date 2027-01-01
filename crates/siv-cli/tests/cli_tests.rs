use std::path::PathBuf;
use std::process::Command;

fn siv_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_siv"))
}

fn golden_project() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/golden-set/project")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// Directory holding `siv-extract-sql` next to `siv` in the target directory.
/// `cargo test --workspace` builds it; running only `-p siv-cli` does not, so build it then.
fn siv_extract_sql_dir() -> PathBuf {
    let dir = siv_bin().parent().unwrap().to_path_buf();
    let bin = dir.join(format!("siv-extract-sql{}", std::env::consts::EXE_SUFFIX));
    if !bin.is_file() {
        let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        cmd.args(["build", "--locked", "-p", "siv-extract-sql"]);
        if !cfg!(debug_assertions) {
            cmd.arg("--release");
        }
        let status = cmd
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("failed to build siv-extract-sql");
        assert!(status.success(), "cannot build siv-extract-sql");
    }
    assert!(
        bin.is_file(),
        "siv-extract-sql not found in {}",
        dir.display()
    );
    dir
}

fn path_with(dir: &std::path::Path) -> std::ffi::OsString {
    let mut paths = vec![dir.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).unwrap()
}

fn require_z3() -> bool {
    if std::env::var("SIV_SKIP_Z3").as_deref() == Ok("1") {
        eprintln!("SKIPPED: SIV_SKIP_Z3=1 set");
        return false;
    }
    let available = Command::new("z3")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !available {
        panic!(
            "z3 binary not found in PATH (install z3, or set SIV_SKIP_Z3=1 to explicitly skip solver tests locally)"
        );
    }
    true
}

#[test]
fn cli_binder_resolved_human_and_json() {
    let out = Command::new(siv_bin())
        .args([
            "--project",
            golden_project().to_str().unwrap(),
            "binder",
            "--resolved",
        ])
        .output()
        .expect("failed to execute siv");
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("Resolved Binder: acme_billing"));
    assert!(stdout.contains("postgres_multi_tenant.default_tables"));
    assert!(stdout.contains("Shared read-only reference catalogs"));
    assert!(stdout.contains("StorageAsset.PurgeJob.purges  ==>  DataModel.Operation.deletes"));

    let json_out = Command::new(siv_bin())
        .args([
            "--project",
            golden_project().to_str().unwrap(),
            "--format",
            "json",
            "binder",
            "--resolved",
        ])
        .output()
        .expect("failed to execute siv");
    assert_eq!(json_out.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["name"], "acme_billing");
    assert_eq!(parsed["bindings"].as_array().unwrap().len(), 9);
}

#[test]
fn cli_init_scaffolds_project_and_updates_gitignore() {
    let tmp = std::env::temp_dir().join(format!("siv_init_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let out = Command::new(siv_bin())
        .args(["--project", tmp.to_str().unwrap(), "init"])
        .output()
        .expect("failed to execute siv init");
    assert_eq!(out.status.code(), Some(0));

    assert!(tmp.join("siv/deps.toml").is_file());
    assert!(tmp.join("siv/runtime.toml").is_file());
    assert!(tmp.join("siv/ruleset.siv").is_file());
    assert!(tmp.join("siv/binder.siv").is_file());
    assert!(tmp.join("siv/exceptions.siv").is_file());

    let gitignore = std::fs::read_to_string(tmp.join(".gitignore")).unwrap();
    assert!(gitignore.contains(".siv/"));

    // Running `siv binder --resolved` on a freshly initialized project succeeds with exit 0
    let out2 = Command::new(siv_bin())
        .args(["--project", tmp.to_str().unwrap(), "binder", "--resolved"])
        .output()
        .expect("failed to execute siv binder");
    assert_eq!(out2.status.code(), Some(0));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cli_missing_project_returns_exit_code_3() {
    let tmp = std::env::temp_dir().join(format!("siv_missing_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let out = Command::new(siv_bin())
        .args(["--project", tmp.to_str().unwrap(), "binder", "--resolved"])
        .output()
        .expect("failed to execute siv");
    assert_eq!(out.status.code(), Some(3));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cli_check_l1_l0_and_can_exist() {
    if !require_z3() {
        return;
    }
    // 1. L1 check on Golden Set project -> exit 0
    let out = Command::new(siv_bin())
        .args([
            "--project",
            golden_project().to_str().unwrap(),
            "check",
            "--strict",
            "--scope",
            "4",
        ])
        .output()
        .expect("failed to execute siv check");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("[L1 (Composed) PASS]"));

    // 2. L0 check inside a single ruleset package -> exit 0
    let pkg = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/golden-set/packages/multi-tenant");
    let out_l0 = Command::new(siv_bin())
        .args(["--project", pkg.to_str().unwrap(), "check", "--scope", "4"])
        .output()
        .expect("failed to execute siv check L0");
    assert_eq!(out_l0.status.code(), Some(0));
    let stdout_l0 = String::from_utf8(out_l0.stdout).unwrap();
    assert!(stdout_l0.contains("[L0 (Intrinsic) PASS]"));

    // 3. --can-exist on inverted_timeouts.siv -> exit 1 with blocking core
    let bad_sc = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../../examples/golden-set/packages/timeout-chain/l2/scenarios/inverted_timeouts.siv",
    );
    let out_ce = Command::new(siv_bin())
        .args([
            "--project",
            golden_project().to_str().unwrap(),
            "check",
            "--scope",
            "4",
            "--can-exist",
            bad_sc.to_str().unwrap(),
        ])
        .output()
        .expect("failed to execute siv check --can-exist");
    assert_eq!(out_ce.status.code(), Some(1));
    let stdout_ce = String::from_utf8(out_ce.stdout).unwrap();
    assert!(stdout_ce.contains("[CAN-EXIST BLOCKED]"));
    assert!(stdout_ce.contains("rule:timeout_chain.ordered"));
}

#[test]
fn cli_can_exist_requires_one_scenario_instead_of_checking_only_the_first() {
    let pkg = repo_root().join("examples/python-layers/policy");
    let probe = |path: &std::path::Path, code: i32| {
        let out = Command::new(siv_bin())
            .arg("--project")
            .arg(&pkg)
            .args(["--format", "json", "check", "--scope", "4", "--can-exist"])
            .arg(path)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };

    // The first example is satisfiable, while the next two are blocked.
    let suite = pkg.join("l2/scenarios/database.siv");
    let many = probe(&suite, 3);
    assert_eq!(many["status"], "ERROR");
    assert_eq!(many["exit_code"], 3);
    assert!(many.get("can_exist").is_none());
    let message = many["message"].as_str().unwrap();
    for text in ["contains 3", "own_database", "inline_sql", "siv test"] {
        assert!(message.contains(text), "{message}");
    }

    let empty = probe(&pkg.join("metamodel.siv"), 3);
    assert!(
        empty["message"]
            .as_str()
            .unwrap()
            .contains("contains no `scenario`")
    );

    let path = std::env::temp_dir().join(format!("siv_can_exist_{}.siv", std::process::id()));
    let allowed = r#"scenario allowed on Layers expect { arch.queries_in_db: fail } {
        Query q { layer: "db", method: "execute" }
    }"#;
    let blocked = r#"scenario blocked on Layers expect pass {
        Query q { layer: "service", method: "execute" }
    }"#;
    for (a, b) in [(allowed, blocked), (blocked, allowed)] {
        std::fs::write(&path, format!("{a}\n{b}")).unwrap();
        let result = probe(&path, 3);
        assert!(result["message"].as_str().unwrap().contains("contains 2"));
    }
    if require_z3() {
        // Satisfiability answers are independent of package expectations.
        for (case, name, status) in [(allowed, "allowed", 0), (blocked, "blocked", 1)] {
            std::fs::write(&path, case).unwrap();
            let result = probe(&path, status);
            assert_eq!(result["scenario"], name);
            assert_eq!(result["can_exist"], status == 0);
            assert_eq!(result["inconclusive"], false);
            assert_eq!(result["scope"], 4);
        }
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn cli_ingest_run_and_emit_rules_check_workflow() {
    // Use an isolated temp copy of the golden-set project so `.siv/cache/facts.db` and `rules.siv.md` stay clean
    let tmp = std::env::temp_dir().join(format!("siv_slice3_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj_dir = tmp.join("project");
    std::fs::create_dir_all(proj_dir.join("siv")).unwrap();
    std::fs::create_dir_all(proj_dir.join("services/billing")).unwrap();

    // Point deps.toml at absolute path of golden-set packages
    let pkgs_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/golden-set/packages")
        .canonicalize()
        .unwrap();
    let deps_toml = format!(
        "[rulesets]\nmulti-tenant = {{ path = \"{}/multi-tenant\" }}\nretention = {{ path = \"{}/retention\" }}\ntimeout-chain = {{ path = \"{}/timeout-chain\" }}\n\n[presets]\npostgres-multi-tenant = {{ path = \"{}/postgres-multi-tenant-preset\" }}\n",
        pkgs_dir.display(),
        pkgs_dir.display(),
        pkgs_dir.display(),
        pkgs_dir.display(),
    );
    std::fs::write(proj_dir.join("siv/deps.toml"), deps_toml).unwrap();
    // Manual-ingest workflow has no CLI extractors configured in runtime.toml
    std::fs::write(proj_dir.join("siv/runtime.toml"), "").unwrap();
    for f in ["ruleset.siv", "binder.siv", "exceptions.siv"] {
        std::fs::copy(
            golden_project().join("siv").join(f),
            proj_dir.join("siv").join(f),
        )
        .unwrap();
    }
    std::fs::copy(
        golden_project().join("services/billing/siv.binder.siv"),
        proj_dir.join("services/billing/siv.binder.siv"),
    )
    .unwrap();

    std::fs::create_dir_all(proj_dir.join("siv/ingest")).unwrap();
    std::fs::write(
        proj_dir.join("siv/ingest/manual.siv"),
        concat!(
            include_str!("../../../stdlib/sql/schema.siv"),
            "\n",
            include_str!("../../../examples/golden-set/project/siv/ingest/manual.siv"),
            "\n",
            include_str!(
                "../../../examples/golden-set/extractors/topology-json-extractor/schema.siv"
            ),
        ),
    )
    .unwrap();
    // 1. Ingest compliant Fact IR JSONL
    let facts_path = tmp.join("facts.jsonl");
    std::fs::write(
        &facts_path,
        concat!(
            "{\"kind\":\"entity\",\"id\":\"sql:public.invoices\",\"type\":\"sql.Table\",\"attrs\":{\"name\":\"invoices\",\"schema\":\"public\",\"rls_enabled\":false,\"rls_forced\":false,\"has_primary_key\":true},\"source_file\":\"db/001.sql\",\"line\":3}\n",
            "{\"kind\":\"entity\",\"id\":\"sql:public.invoices.org_id\",\"type\":\"sql.Column\",\"attrs\":{\"name\":\"org_id\",\"data_type\":\"text\",\"nullable\":false,\"has_default\":false,\"primary_key\":false,\"unique\":false,\"indexed\":true},\"source_file\":\"db/001.sql\",\"line\":4}\n",
            "{\"kind\":\"relation\",\"name\":\"sql.Table.columns\",\"from\":\"sql:public.invoices\",\"to\":\"sql:public.invoices.org_id\",\"source_file\":\"db/001.sql\",\"line\":4}\n",
        ),
    )
    .unwrap();

    let ing = Command::new(siv_bin())
        .args([
            "--project",
            proj_dir.to_str().unwrap(),
            "ingest",
            facts_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ing.status.code(), Some(0));
    assert!(proj_dir.join(".siv/data/ingest.db").is_file());
    assert!(!proj_dir.join(".siv/cache/facts.db").exists());

    // 2. `siv run --static` passes (exit 0)
    let run_ok = Command::new(siv_bin())
        .args(["--project", proj_dir.to_str().unwrap(), "run", "--static"])
        .output()
        .unwrap();
    assert_eq!(
        run_ok.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run_ok.stdout),
        String::from_utf8_lossy(&run_ok.stderr)
    );
    let run_stdout = String::from_utf8(run_ok.stdout).unwrap();
    assert!(run_stdout.contains("pass=4 fail=0"));
    std::fs::remove_dir_all(proj_dir.join(".siv/cache")).unwrap();
    let rebuilt = Command::new(siv_bin())
        .arg("--project")
        .arg(&proj_dir)
        .args(["run", "--no-cache"])
        .output()
        .unwrap();
    assert_eq!(rebuilt.status.code(), Some(0), "{rebuilt:?}");
    assert_eq!(rebuilt.stdout, run_stdout.as_bytes());

    // 3. `siv emit-rules --check` fails before generation (exit 1), succeeds after `siv emit-rules` (exit 0)
    let check_stale = Command::new(siv_bin())
        .args([
            "--project",
            proj_dir.to_str().unwrap(),
            "emit-rules",
            "--check",
        ])
        .output()
        .unwrap();
    assert_eq!(check_stale.status.code(), Some(1));

    let emit = Command::new(siv_bin())
        .args(["--project", proj_dir.to_str().unwrap(), "emit-rules"])
        .output()
        .unwrap();
    assert_eq!(emit.status.code(), Some(0));
    let rules_md = std::fs::read_to_string(proj_dir.join("rules.siv.md")).unwrap();
    assert!(rules_md.contains("`column_name = \"org_id\"`"));
    assert!(rules_md.contains("Shared read-only reference catalogs"));
    assert!(rules_md.contains("Only purge-eligible records may be physically deleted"));

    let check_fresh = Command::new(siv_bin())
        .args([
            "--project",
            proj_dir.to_str().unwrap(),
            "emit-rules",
            "--check",
        ])
        .output()
        .unwrap();
    assert_eq!(check_fresh.status.code(), Some(0));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cli_certify_timeout_chain_in_configured_mode() {
    if !require_z3() {
        return;
    }
    let pkg = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/golden-set/packages/timeout-chain");
    // `certify` persists certification artifacts under `<project>/.siv/cache/l2/`: use a scratch project.
    let scratch = std::env::temp_dir().join(format!("siv_certify_scratch_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let out = Command::new(siv_bin())
        .args([
            "--project",
            scratch.to_str().unwrap(),
            "certify",
            pkg.to_str().unwrap(),
        ])
        .output()
        .expect("failed to run siv certify");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("[L2 CERTIFIED] ruleset='timeout-chain'"));
    assert!(stdout.contains("scenarios/valid_timeouts (expected=PASS, actual=PASS)"));
    assert!(stdout.contains("scenarios/inverted_timeouts (expected=FAIL, actual=FAIL)"));
    assert!(stdout.contains("FP=0, FN=0, ERR=0"));
    assert!(stdout.contains("declarative:timeout_chain.ordered"));
    assert!(stdout.contains("tier=declarative_exact"), "{stdout}");
    assert!(!stdout.contains("wasm-timeout-checker"));
    assert!(artifact_files(&scratch).is_empty());
    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn cli_certify_external_reference_extractors() {
    let root = repo_root();
    let sql_path = path_with(&siv_extract_sql_dir());
    let scratch =
        std::env::temp_dir().join(format!("siv_l2_ext_extractors_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();

    // 1. stdlib/sql (siv-extract-sql, per_target cache_scope, small/medium/large fixtures)
    let sql_out = Command::new(siv_bin())
        .env("PATH", &sql_path)
        .args([
            "--project",
            scratch.to_str().unwrap(),
            "certify",
            root.join("stdlib/sql").to_str().unwrap(),
        ])
        .output()
        .expect("failed running siv certify on stdlib/sql");
    assert_eq!(
        sql_out.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&sql_out.stdout),
        String::from_utf8_lossy(&sql_out.stderr)
    );
    let sql_stdout = String::from_utf8(sql_out.stdout).unwrap();
    assert!(sql_stdout.contains("[L2 CERTIFIED] extractor='siv-extract-sql'"));
    assert!(sql_stdout.contains("[fixture PASS] small"));
    assert!(sql_stdout.contains("[fixture PASS] medium"));
    assert!(sql_stdout.contains("[fixture PASS] large"));

    // 2. topology-json-extractor (per_file cache_scope + automatic incremental determinism)
    let topo_out = Command::new(siv_bin())
        .args([
            "--project",
            scratch.to_str().unwrap(),
            "certify",
            root.join("examples/golden-set/extractors/topology-json-extractor")
                .to_str()
                .unwrap(),
        ])
        .output()
        .expect("failed running siv certify on topology-json-extractor");
    assert_eq!(
        topo_out.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&topo_out.stdout),
        String::from_utf8_lossy(&topo_out.stderr)
    );
    let topo_stdout = String::from_utf8(topo_out.stdout).unwrap();
    assert!(topo_stdout.contains("[L2 CERTIFIED] extractor='topology-json-extractor'"));
    assert!(topo_stdout.contains("[incremental determinism] PASS"));

    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn cli_full_v0_golden_set_end_to_end_without_manual_jsonl() {
    let sql_path = path_with(&siv_extract_sql_dir());
    let tmp = std::env::temp_dir().join(format!("siv_slice5_e2e_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("project");
    for sub in ["siv", "services/billing", "db/migrations", "topology"] {
        std::fs::create_dir_all(proj.join(sub)).unwrap();
    }

    let root = repo_root();
    let gs_root = root.join("examples/golden-set");

    // Write deps.toml pointing to absolute Golden Set packages & external extractors
    let deps_toml = format!(
        "[rulesets]\nmulti-tenant = {{ path = \"{0}/packages/multi-tenant\" }}\nretention = {{ path = \"{0}/packages/retention\" }}\ntimeout-chain = {{ path = \"{0}/packages/timeout-chain\" }}\n\n[presets]\npostgres-multi-tenant = {{ path = \"{0}/packages/postgres-multi-tenant-preset\" }}\n\n[extractors]\nsiv-extract-sql = {{ path = \"{1}/stdlib/sql\" }}\ntopology-json-extractor = {{ path = \"{0}/extractors/topology-json-extractor\" }}\n",
        gs_root.display(),
        root.display(),
    );
    std::fs::write(proj.join("siv/deps.toml"), deps_toml).unwrap();
    std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
    for rel in [
        "siv/ingest/manual.siv",
        "siv/runtime.toml",
        "siv/ruleset.siv",
        "siv/binder.siv",
        "siv/exceptions.siv",
        "services/billing/siv.binder.siv",
        "db/migrations/001_init.sql",
        "db/migrations/002_customers.sql",
        "topology/worker.json",
        "topology/gateway.json",
        "topology/ingress.json",
        "rules.siv.md",
    ] {
        std::fs::copy(golden_project().join(rel), proj.join(rel)).unwrap();
    }

    // 1. L1 check -> exit 0
    if require_z3() {
        let ver = Command::new(siv_bin())
            .args([
                "--project",
                proj.to_str().unwrap(),
                "check",
                "--strict",
                "--scope",
                "4",
            ])
            .output()
            .unwrap();
        assert_eq!(ver.status.code(), Some(0));
    }

    // 2. Full `siv run --static` with ZERO manual JSONL -> extracts SQL + JSON topology, runs the configured backends -> exit 0
    let run1 = Command::new(siv_bin())
        .env("PATH", &sql_path)
        .args(["--project", proj.to_str().unwrap(), "run", "--static"])
        .output()
        .unwrap();
    assert_eq!(
        run1.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run1.stdout),
        String::from_utf8_lossy(&run1.stderr)
    );
    let out1 = String::from_utf8(run1.stdout).unwrap();
    assert!(out1.contains("pass=4 fail=0"));

    // 2b. The built-in engine needs no separate artifact.
    if require_z3() {
        let tier_of = |proj: &std::path::Path| -> String {
            let out = Command::new(siv_bin())
                .env("PATH", &sql_path)
                .args([
                    "--project",
                    proj.to_str().unwrap(),
                    "--format",
                    "json",
                    "run",
                    "--static",
                ])
                .output()
                .unwrap();
            let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(out.status.code(), Some(0), "{report}");
            verdict_of(&report, "timeout_chain.ordered")["l2_tier"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let pkg = gs_root.join("packages/timeout-chain");
        assert_eq!(tier_of(&proj), "declarative_exact");
        let (code, out) = certify(&proj, &pkg);
        assert_eq!(code, Some(0), "{out}");
        assert_eq!(tier_of(&proj), "declarative_exact");
    }

    // 3. `siv emit-rules --check` -> exit 0
    let chk = Command::new(siv_bin())
        .args(["--project", proj.to_str().unwrap(), "emit-rules", "--check"])
        .output()
        .unwrap();
    assert_eq!(chk.status.code(), Some(0));

    // 4. Add an unclassified SQL table (`analytics.raw_events`) -> exit 2 (`unclassified sql.Table => fail`)
    let extra_sql = proj.join("db/migrations/003_unclassified.sql");
    // No columns here, so only the classification policy is at issue.
    std::fs::write(&extra_sql, "CREATE TABLE analytics.raw_events ();\n").unwrap();
    let run_unclass = Command::new(siv_bin())
        .env("PATH", &sql_path)
        .args(["--project", proj.to_str().unwrap(), "run", "--static"])
        .output()
        .unwrap();
    assert_eq!(
        run_unclass.status.code(),
        Some(2),
        "expected exit 2 on unclassified table, stdout: {}",
        String::from_utf8_lossy(&run_unclass.stdout)
    );
    std::fs::remove_file(&extra_sql).unwrap();

    // 5. Break worker timeout (5000ms >= 3000ms gateway) -> exit 1 in either mode
    std::fs::write(
        proj.join("topology/worker.json"),
        "{\n  \"kind\": \"Deployment\",\n  \"name\": \"billing-worker\",\n  \"tier\": \"worker\",\n  \"timeout_ms\": 5000\n}\n",
    )
    .unwrap();
    let run_fail = Command::new(siv_bin())
        .env("PATH", &sql_path)
        .args(["--project", proj.to_str().unwrap(), "run", "--static"])
        .output()
        .unwrap();
    assert_eq!(
        run_fail.status.code(),
        Some(1),
        "expected exit 1 on broken timeout chain, stdout: {}",
        String::from_utf8_lossy(&run_fail.stdout)
    );
    let fail_stdout = String::from_utf8(run_fail.stdout).unwrap();
    assert!(fail_stdout.contains("[FAIL] timeout_chain.ordered"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cli_checks_extractor_configuration_reports_empty_domains_and_preserves_ingest() {
    let tmp = std::env::temp_dir().join(format!("siv_cfg_honesty_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("project");
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::create_dir_all(proj.join("services/billing")).unwrap();

    let root = repo_root();
    let gs_root = root.join("examples/golden-set");
    let deps_with_ext = format!(
        "[rulesets]\nmulti-tenant = {{ path = \"{0}/packages/multi-tenant\" }}\n\n[presets]\npostgres-multi-tenant = {{ path = \"{0}/packages/postgres-multi-tenant-preset\" }}\n\n[extractors]\nsiv-extract-sql = {{ path = \"{1}/stdlib/sql\" }}\n",
        gs_root.display(),
        root.display(),
    );
    std::fs::write(proj.join("siv/deps.toml"), &deps_with_ext).unwrap();
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset demo {\n  use multi_tenant.require_column(column_name: \"org_id\")\n}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/binder.siv"),
        "binder demo {\n  import preset \"postgres-multi-tenant\"\n}\n",
    )
    .unwrap();

    // 1. Typo `[extractor.siv-extract-sql]` in runtime.toml MUST fail with exit 3 (not silent PASS!)
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractor.siv-extract-sql]\ntargets = [\"db\"]\ntrusted = true\n",
    )
    .unwrap();
    let typo_out = Command::new(siv_bin())
        .args(["--project", proj.to_str().unwrap(), "run", "--static"])
        .output()
        .unwrap();
    assert_eq!(
        typo_out.status.code(),
        Some(3),
        "runtime.toml typo must return exit 3, stdout={}, stderr={}",
        String::from_utf8_lossy(&typo_out.stdout),
        String::from_utf8_lossy(&typo_out.stderr)
    );

    // 2. Extractor in deps.toml omitted from runtime.toml MUST fail with exit 3
    std::fs::write(proj.join("siv/runtime.toml"), "").unwrap();
    for args in [&["run", "--static"][..], &["check"]] {
        let missing_rt = Command::new(siv_bin())
            .arg("--project")
            .arg(&proj)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(missing_rt.status.code(), Some(3), "{missing_rt:?}");
        let stderr = String::from_utf8_lossy(&missing_rt.stderr);
        assert!(
            stderr.contains("no [extractors.siv-extract-sql] entry in siv/runtime.toml"),
            "{stderr}"
        );
    }

    // 3. Remove extractor from deps.toml so 0 entities exist:
    //    - default `siv run` -> PASS annotated with `0 entities`
    // The retired option must be rejected by the CLI, never silently ignored.
    let deps_no_ext = format!(
        "[rulesets]\nmulti-tenant = {{ path = \"{0}/packages/multi-tenant\" }}\n\n[presets]\npostgres-multi-tenant = {{ path = \"{0}/packages/postgres-multi-tenant-preset\" }}\n",
        gs_root.display()
    );
    std::fs::write(proj.join("siv/deps.toml"), deps_no_ext).unwrap();
    std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
    std::fs::write(
        proj.join("siv/ingest/sql.siv"),
        include_str!("../../../stdlib/sql/schema.siv"),
    )
    .unwrap();
    let run_zero = Command::new(siv_bin())
        .args(["--project", proj.to_str().unwrap(), "run", "--static"])
        .output()
        .unwrap();
    assert_eq!(run_zero.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&run_zero.stdout).contains("0 entities"),
        "expected visible 0-entity annotation: {}",
        String::from_utf8_lossy(&run_zero.stdout)
    );

    let run_strict_cov = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "run",
            "--static",
            "--strict-coverage",
        ])
        .output()
        .unwrap();
    assert_eq!(run_strict_cov.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&run_strict_cov.stderr).contains("--strict-coverage"));

    std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
    std::fs::write(
        proj.join("siv/ingest/manual.siv"),
        "metamodel postgres { entity Table { name: String schema: String } }",
    )
    .unwrap();
    // 4. Ingest a fact, verify `siv facts --stats` reports it, then `siv cache clear` preserves it
    let facts_file = tmp.join("one.jsonl");
    std::fs::write(
        &facts_file,
        "{\"kind\":\"entity\",\"id\":\"tbl:a\",\"type\":\"postgres.Table\",\"attrs\":{\"name\":\"a\",\"schema\":\"public\"},\"source_file\":\"a.sql\",\"line\":1}\n",
    )
    .unwrap();
    assert_eq!(
        Command::new(siv_bin())
            .args([
                "--project",
                proj.to_str().unwrap(),
                "ingest",
                facts_file.to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .code(),
        Some(0)
    );

    let stats_json = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "--format",
            "json",
            "facts",
            "--stats",
        ])
        .output()
        .unwrap();
    assert_eq!(stats_json.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&stats_json.stdout).unwrap();
    assert_eq!(parsed["total_entities"], 1);
    assert_eq!(parsed["entities_by_type"]["postgres.Table"], 1);

    let clear_out = Command::new(siv_bin())
        .args(["--project", proj.to_str().unwrap(), "cache", "clear"])
        .output()
        .unwrap();
    assert_eq!(clear_out.status.code(), Some(0));

    let stats_after = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "--format",
            "json",
            "facts",
            "--stats",
        ])
        .output()
        .unwrap();
    let parsed_after: serde_json::Value = serde_json::from_slice(&stats_after.stdout).unwrap();
    assert_eq!(parsed_after["total_entities"], 1);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn executable_manifests_must_target_a_local_opaque_rule_before_dispatch() {
    let tmp = std::env::temp_dir().join(format!("siv_backend_target_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let backend = pkg.join("backends/min-checker");
    let proj = tmp.join("consumer");
    write_opaque_pkg(&pkg);
    std::fs::create_dir_all(&backend).unwrap();
    write_project(&proj, &pkg, "opq-pkg", "use opq_pkg.min_val");
    std::fs::write(pkg.join("rules/min_val.siv"),
      r#"rule opq_pkg.min_val(floor: Int = 10) on M { summary "floor" docs "x" invariant { for i: Item assert i.v >= floor } }"#).unwrap();
    // Declarative parameters still resolve at the consumer.
    ingest_item(&proj, &tmp, 20);
    assert_eq!(run_json(&proj).0, Some(0));
    write_project(&proj, &pkg, "opq-pkg", "use opq_pkg.min_val(floor: 42)");
    assert_eq!(run_json(&proj).0, Some(1));
    let marker = tmp.join("dispatched");
    std::fs::write(
        backend.join("check.py"),
        format!("open({:?},'w').close()", marker.display().to_string()),
    )
    .unwrap();
    for execution in [
        "kind='formal'\ncommand=['python3','check.py']",
        "kind='programmatic'\nentry='unused.wasm'",
    ] {
        std::fs::write(
            backend.join("backend.toml"),
            format!(
                "id='min-checker'\nrule='opq_pkg.min_val'\nregime='exact_static'\n{execution}\n"
            ),
        )
        .unwrap();
        for cmd in ["test", "certify", "check", "run"] {
            let mut command = Command::new(siv_bin());
            command
                .arg("--project")
                .arg(&proj)
                .args(["--format", "json", cmd]);
            if matches!(cmd, "test" | "certify") {
                command.arg(&pkg);
            }
            let out = command.output().unwrap();
            let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(out.status.code(), Some(3), "{cmd}: {json}");
            let text = json.to_string();
            for part in [
                "backend.toml",
                "min-checker",
                "opq_pkg.min_val",
                "opaque",
                "declarative",
            ] {
                assert!(text.contains(part), "{cmd}: {json}");
            }
            assert!(!marker.exists());
            assert!(artifact_files(&proj).is_empty());
        }
    }
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn cli_invalid_source_contract_aborts_even_for_inactive_target_model() {
    let sql_path = path_with(&siv_extract_sql_dir());
    let tmp = std::env::temp_dir().join(format!("siv_unattr_dq_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("project");
    for sub in ["siv", "services/billing", "db/migrations", "topology"] {
        std::fs::create_dir_all(proj.join(sub)).unwrap();
    }

    let root = repo_root();
    let gs_root = root.join("examples/golden-set");

    let deps_toml = format!(
        "[rulesets]\nmulti-tenant = {{ path = \"{0}/packages/multi-tenant\" }}\nretention = {{ path = \"{0}/packages/retention\" }}\ntimeout-chain = {{ path = \"{0}/packages/timeout-chain\" }}\n\n[presets]\npostgres-multi-tenant = {{ path = \"{0}/packages/postgres-multi-tenant-preset\" }}\n\n[extractors]\nsiv-extract-sql = {{ path = \"{1}/stdlib/sql\" }}\ntopology-json-extractor = {{ path = \"{0}/extractors/topology-json-extractor\" }}\n",
        gs_root.display(),
        root.display(),
    );
    std::fs::write(proj.join("siv/deps.toml"), deps_toml).unwrap();
    // Ruleset WITHOUT `timeout_chain.ordered` -> no active rule on `ServiceBoundary`
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset acme_billing {\n  use multi_tenant.require_column(column_name: \"org_id\")\n  use multi_tenant.no_physical_delete\n  use retention.purge_expired\n}\n",
    )
    .unwrap();
    std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
    for rel in [
        "siv/ingest/manual.siv",
        "siv/runtime.toml",
        "siv/binder.siv",
        "siv/exceptions.siv",
        "services/billing/siv.binder.siv",
        "db/migrations/001_init.sql",
        "db/migrations/002_customers.sql",
        "topology/worker.json",
        "topology/ingress.json",
    ] {
        std::fs::copy(golden_project().join(rel), proj.join(rel)).unwrap();
    }
    // Corrupt `timeout_ms: "30s"` in gateway.json (ServiceBoundary)
    std::fs::write(
        proj.join("topology/gateway.json"),
        "{\n  \"kind\": \"Service\",\n  \"name\": \"billing-gateway\",\n  \"tier\": \"gateway\",\n  \"timeout_ms\": \"30s\",\n  \"fronts\": \"billing-worker\"\n}\n",
    )
    .unwrap();

    let out = Command::new(siv_bin())
        .env("PATH", &sql_path)
        .args([
            "--project",
            proj.to_str().unwrap(),
            "--format",
            "json",
            "run",
            "--static",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(3),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // The source contract applies even when no active rule reads this type.
    assert_eq!(parsed["status"], "aborted", "{parsed}");
    assert_eq!(parsed["exit_code"], 3);
    assert!(parsed.get("verdicts").is_none());
    for part in ["timeout_ms", "Int", "gateway.json"] {
        assert!(parsed.to_string().contains(part), "{parsed}");
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cli_rejects_flags_removed_from_v1_surface() {
    let cases: [&[&str]; 4] = [
        &["run", "--dynamic"],
        &["run", "--static", "--dynamic"],
        &["check", "--diff", "main"],
        &["certify", "--formal"],
    ];
    for args in cases {
        let out = Command::new(siv_bin())
            .args(args)
            .output()
            .expect("failed to execute siv");
        // clap argument errors exit with code 2 before any command runs
        assert_eq!(out.status.code(), Some(2), "args: {args:?}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.contains("unexpected argument"),
            "args {args:?} stderr: {stderr}"
        );
    }
}

#[test]
fn cli_help_omits_retired_and_deferred_flags() {
    for sub in ["run", "check", "certify", "govern", "govern evaluate"] {
        let out = Command::new(siv_bin())
            .args(sub.split_whitespace())
            .arg("--help")
            .output()
            .expect("failed to execute siv");
        assert_eq!(out.status.code(), Some(0));
        let help = String::from_utf8(out.stdout).unwrap();
        for removed in ["--dynamic", "--diff", "--formal", "--strict-coverage"] {
            assert!(
                !help.contains(removed),
                "`siv {sub} --help` must not list {removed}:\n{help}"
            );
        }
    }
}

#[test]
fn cli_reports_v2_manifest_keys_as_unsupported_in_v1() {
    let tmp = std::env::temp_dir().join(format!("siv_cli_v2_manifest_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("siv")).unwrap();
    std::fs::write(
        tmp.join("siv/deps.toml"),
        "[rulesets]\nstd = { version = \"1.2\" }\n",
    )
    .unwrap();
    std::fs::write(tmp.join("siv/binder.siv"), "binder p {}\n").unwrap();
    let out = Command::new(siv_bin())
        .args(["--project", tmp.to_str().unwrap(), "binder", "--resolved"])
        .output()
        .expect("failed to execute siv");
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("not supported in v1") && stderr.contains("`path = "),
        "stderr: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&tmp);
}

/// ADR-005 Amendment 1, end to end: a formal backend that exits 0 must close its stdout with a
/// `done` record; silence or a contradictory `done` is a technical ERROR (exit 3), never PASS.
#[test]
fn cli_formal_backend_without_valid_done_record_is_error_exit_3() {
    let cases: [(&str, &str, i32, &str); 3] = [
        // (label, shell script printed by the backend, expected exit code, expected stdout fragment)
        (
            "done-pass",
            r#"echo '{"kind":"done","status":"pass"}'"#,
            0,
            "",
        ),
        ("silent", "true", 3, "missing closing record"),
        (
            "fail-without-finding",
            r#"echo '{"kind":"done","status":"fail"}'"#,
            3,
            "says status \"fail\" but no findings",
        ),
    ];
    for (label, script, want_exit, want_fragment) in cases {
        let tmp =
            std::env::temp_dir().join(format!("siv_done_proto_{}_{}", std::process::id(), label));
        let _ = std::fs::remove_dir_all(&tmp);
        let pkg = tmp.join("pkg");
        let backend_dir = pkg.join("backends/proto");
        let proj = tmp.join("project");
        std::fs::create_dir_all(pkg.join("rules")).unwrap();
        std::fs::create_dir_all(&backend_dir).unwrap();
        std::fs::create_dir_all(proj.join("siv")).unwrap();

        std::fs::write(
            pkg.join("siv.ruleset.toml"),
            "[package]\nname = \"proto-pkg\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/min_val.siv\"]\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("metamodel.siv"),
            "metamodel M { entity Item { v: Int } }\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("rules/min_val.siv"),
            r#"opaque rule proto_pkg.min_val on M { summary "Protocol" docs "d" reason "external" }"#,
        )
        .unwrap();
        let backend_toml = format!(
            "id = \"proto-backend\"\nrule = \"proto_pkg.min_val\"\nkind = \"formal\"\nregime = \"exact_static\"\ncommand = [\"sh\", \"-c\", \"{}\"]\ntimeout_ms = 5000\n",
            script.replace('\\', "\\\\").replace('"', "\\\"")
        );
        std::fs::write(backend_dir.join("backend.toml"), backend_toml).unwrap();
        std::fs::write(
            proj.join("siv/deps.toml"),
            format!(
                "[rulesets]\nproto-pkg = {{ path = \"{}\" }}\n",
                pkg.display()
            ),
        )
        .unwrap();
        std::fs::write(
            proj.join("siv/runtime.toml"),
            "[backends.\"proto-pkg/proto-backend\"]\ntrusted = true\n",
        )
        .unwrap();
        std::fs::write(
            proj.join("siv/ruleset.siv"),
            "ruleset consumer {\n  use proto_pkg.min_val\n}\n",
        )
        .unwrap();
        std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
        std::fs::write(
            proj.join("siv/ingest/manual.siv"),
            "metamodel raw { entity Item { v: Int } }",
        )
        .unwrap();
        std::fs::write(
            proj.join("siv/binder.siv"),
            "binder consumer {\n  bind items: raw.Item as M.Item\n}\n",
        )
        .unwrap();
        let facts = tmp.join("facts.jsonl");
        std::fs::write(
            &facts,
            "{\"kind\":\"entity\",\"id\":\"item:1\",\"type\":\"raw.Item\",\"attrs\":{\"v\":20},\"source_file\":\"x.py\",\"line\":1}\n",
        )
        .unwrap();
        assert_eq!(
            Command::new(siv_bin())
                .args([
                    "--project",
                    proj.to_str().unwrap(),
                    "ingest",
                    facts.to_str().unwrap(),
                ])
                .status()
                .unwrap()
                .code(),
            Some(0),
            "{label}: ingest"
        );

        let run = Command::new(siv_bin())
            .args(["--project", proj.to_str().unwrap(), "run", "--static"])
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&run.stdout);
        assert_eq!(
            run.status.code(),
            Some(want_exit),
            "{label}: stdout={out}, stderr={}",
            String::from_utf8_lossy(&run.stderr)
        );
        if !want_fragment.is_empty() {
            assert!(out.contains("InvalidOutput"), "{label}: {out}");
            assert!(out.contains(want_fragment), "{label}: {out}");
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

// ---------------------------------------------------------------------------
// L2 certification tiers (ADR-007 / ADR-010 amendments): real artifacts, minimum-tier
// aggregation, blocking NO_EVIDENCE for opaque rules without a Back-end.
// ---------------------------------------------------------------------------

/// Formal Back-end implementing `i.v >= floor` over the least-privilege JSON input.
/// Closes stdout with the mandatory `{"kind":"done",...}` record (ADR-005 Amendment 1).
const MIN_CHECKER_PY: &str = r#"import json, sys

data = json.load(sys.stdin)
floor = data["params"].get("floor", 10)
failed = False
for e in data["entities"]:
    v = e["attrs"].get("v")
    if v is not None and v < floor:
        failed = True
        print(json.dumps({"kind": "finding", "entity_id": e["id"], "message": "v below floor"}))
print(json.dumps({"kind": "done", "status": "fail" if failed else "pass"}))
"#;

fn backend_toml(id: &str, rule: &str) -> String {
    format!(
        "id = \"{id}\"\nrule = \"{rule}\"\nkind = \"formal\"\nregime = \"exact_static\"\ncommand = [\"python3\", \"check.py\"]\ntimeout_ms = 10000\n"
    )
}

fn write_project(proj: &std::path::Path, pkg: &std::path::Path, pkg_name: &str, use_line: &str) {
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::write(
        proj.join("siv/deps.toml"),
        format!(
            "[rulesets]\n{pkg_name} = {{ path = \"{}\" }}\n",
            pkg.display()
        ),
    )
    .unwrap();
    let runtime_toml = if pkg.join("backends/min-checker").is_dir() {
        format!("[backends.\"{pkg_name}/min-checker\"]\ntrusted = true\n")
    } else {
        String::new()
    };
    std::fs::write(proj.join("siv/runtime.toml"), runtime_toml).unwrap();
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        format!("ruleset consumer {{\n  {use_line}\n}}\n"),
    )
    .unwrap();
    std::fs::create_dir_all(proj.join("siv/ingest")).unwrap();
    std::fs::write(
        proj.join("siv/ingest/manual.siv"),
        "metamodel raw { entity Item { v: Int g?: Int } } metamodel M { entity Root {} }",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/binder.siv"),
        "binder consumer {\n  bind items: raw.Item as M.Item\n}\n",
    )
    .unwrap();
}

fn ingest_item(proj: &std::path::Path, tmp: &std::path::Path, v: i64) {
    let facts = tmp.join("facts.jsonl");
    std::fs::write(
        &facts,
        format!(
            "{{\"kind\":\"entity\",\"id\":\"item:1\",\"type\":\"raw.Item\",\"attrs\":{{\"v\":{v}}},\"source_file\":\"x.py\",\"line\":1}}\n"
        ),
    )
    .unwrap();
    let st = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "ingest",
            facts.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert_eq!(st.code(), Some(0));
}

/// `siv --project <proj> --format json run --static`, returning (exit code, parsed report, stderr).
fn run_json(proj: &std::path::Path) -> (Option<i32>, serde_json::Value, String) {
    run_json_extra(proj, &[])
}

fn run_json_extra(
    proj: &std::path::Path,
    flags: &[&str],
) -> (Option<i32>, serde_json::Value, String) {
    let out = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "--format",
            "json",
            "run",
            "--static",
        ])
        .args(flags)
        .output()
        .unwrap();
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "run did not print JSON ({e}): stdout={}, stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    (
        out.status.code(),
        report,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn verdict_of<'a>(report: &'a serde_json::Value, rule: &str) -> &'a serde_json::Value {
    report["verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["rule"] == rule)
        .unwrap_or_else(|| panic!("no verdict for {rule}: {report}"))
}

fn certify(proj: &std::path::Path, pkg: &std::path::Path) -> (Option<i32>, String) {
    let out = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "certify",
            pkg.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    (
        out.status.code(),
        format!(
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn artifact_files(proj: &std::path::Path) -> Vec<PathBuf> {
    let dir = proj.join(".siv/cache/l2");
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    v.sort();
    v
}

#[test]
fn findings_distinguish_identical_guide_names_in_different_packages() {
    let tmp = std::env::temp_dir().join(format!("siv_guides_{}", std::process::id()));
    let proj = tmp.join("project");
    write_project(
        &proj,
        &tmp.join("left"),
        "billing",
        "use fees.floor\n  use api.limit",
    );
    for (package, mm, rule) in [("left", "M", "fees.floor"), ("right", "N", "api.limit")] {
        let pkg = tmp.join(package);
        std::fs::create_dir_all(pkg.join("docs")).unwrap();
        std::fs::write(pkg.join("docs/fix.md"), rule).unwrap();
        std::fs::write(
            pkg.join("siv.ruleset.toml"),
            format!(
                r#"[package]
name = "{package}"
version = "0.1.0"
[ruleset]
metamodel = "model.siv"
rules = ["policy.siv"]
"#
            ),
        )
        .unwrap();
        std::fs::write(
            pkg.join("model.siv"),
            format!("metamodel {mm} {{ entity Item {{ v: Int }} }}"),
        )
        .unwrap();
        std::fs::write(
            pkg.join("policy.siv"),
            format!(
                r#"rule {rule} on {mm} {{
          summary "Item below floor" docs "docs/fix.md#minimum"
          invariant {{ for i: Item assert i.v >= 10 }}
        }}"#
            ),
        )
        .unwrap();
    }
    std::fs::write(
        proj.join("siv/deps.toml"),
        r#"[rulesets]
billing = { path = "../../left" }
access = { path = "../../right" }
"#,
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/binder.siv"),
        "binder consumer { bind items: raw.Item as M.Item, N.Item }",
    )
    .unwrap();
    ingest_item(&proj, &tmp, 1);
    let (exit, json, _) = run_json(&proj);
    assert_eq!(exit, Some(1), "{json}");
    let human = Command::new(siv_bin())
        .arg("--project")
        .arg(&proj)
        .args(["run", "--static"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&human.stdout);
    assert_eq!(human.status.code(), Some(1), "{text}");
    let sarif = Command::new(siv_bin())
        .arg("--project")
        .arg(&proj)
        .args(["--format", "sarif", "run", "--static"])
        .output()
        .unwrap();
    assert_eq!(sarif.status.code(), Some(1));
    let log: serde_json::Value = serde_json::from_slice(&sarif.stdout).unwrap();
    let descriptors = log["runs"][0]["tool"]["driver"]["rules"]
        .as_array()
        .unwrap();
    for (rule, key) in [("fees.floor", "billing"), ("api.limit", "access")] {
        let v = verdict_of(&json, rule);
        assert_eq!(v["docs"], "docs/fix.md#minimum");
        assert_eq!(v["docs_package"], key);
        let d = descriptors.iter().find(|d| d["id"] == rule).unwrap();
        assert_eq!(d["properties"]["docs"], v["docs"]);
        assert_eq!(d["properties"]["docsPackage"], key);
        assert_eq!(
            d["help"]["text"],
            format!("Documentation (ruleset {key}): docs/fix.md#minimum")
        );
        assert!(d.get("helpUri").is_none());
        assert!(
            text.contains(&format!(
                "(docs relative to ruleset {key}: docs/fix.md#minimum)"
            )),
            "{text}"
        );
    }
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn typed_exception_preserves_other_findings_with_shared_first_entity() {
    let tmp = std::env::temp_dir().join(format!("siv_waiver_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        r#"[package]
name = "min-pkg"
version = "0.1.0"
[ruleset]
metamodel = "metamodel.siv"
rules = ["min.siv"]
"#,
    )
    .unwrap();
    std::fs::write(
        pkg.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int } }",
    )
    .unwrap();
    std::fs::write(
        pkg.join("min.siv"),
        r#"rule check.min on M {
        summary "Minimum value" docs "d.md"
        invariant { for i: Item assert i.v >= 10 }
    }"#,
    )
    .unwrap();
    write_project(&proj, &pkg, "min-pkg", "use check.min");
    std::fs::write(
        proj.join("siv/exceptions.siv"),
        r#"exceptions consumer {
        except check.min for items when v == 1 because "Legacy"
    }"#,
    )
    .unwrap();

    ingest_item(&proj, &tmp, 1);
    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(0), "{report}");
    let verdict = verdict_of(&report, "check.min");
    assert_eq!(verdict["entities_evaluated"], 0);
    assert_eq!(verdict["l2_tier"], "declarative_exact");
    assert_eq!(verdict["findings"].as_array().unwrap().len(), 0);

    let more = tmp.join("more.jsonl");
    std::fs::write(
        &more,
        r#"{"kind":"entity","id":"other","type":"raw.Item","attrs":{"v":2}}"#,
    )
    .unwrap();
    assert!(
        Command::new(siv_bin())
            .arg("--project")
            .arg(&proj)
            .arg("ingest")
            .arg(more)
            .status()
            .unwrap()
            .success()
    );
    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(1), "{report}");
    let findings = verdict_of(&report, "check.min")["findings"]
        .as_array()
        .unwrap();
    assert_eq!(findings.len(), 1, "{report}");
    assert_eq!(findings[0]["entity_id"], "other", "{report}");
    let message = findings[0]["message"].as_str().unwrap();
    assert!(message.contains("Minimum value"), "{report}");

    // Both tuples share the SAME first ID. Exempting only one second
    // argument must keep the finding for that first ID.
    std::fs::write(
        pkg.join("metamodel.siv"),
        "metamodel M { entity Root {} entity Item { v: Int } }",
    )
    .unwrap();
    std::fs::write(
        pkg.join("min.siv"),
        r#"rule check.min on M {
        summary "Minimum value" docs "d.md"
        invariant { for r: Root, i: Item assert i.v >= 10 }
    }"#,
    )
    .unwrap();
    let root = tmp.join("root.jsonl");
    std::fs::write(&root, r#"{"kind":"entity","id":"root","type":"M.Root"}"#).unwrap();
    assert!(
        Command::new(siv_bin())
            .arg("--project")
            .arg(&proj)
            .arg("ingest")
            .arg(root)
            .status()
            .unwrap()
            .success()
    );
    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(1), "{report}");
    let findings = verdict_of(&report, "check.min")["findings"]
        .as_array()
        .unwrap();
    assert_eq!(findings.len(), 1, "{report}");
    assert_eq!(
        findings[0]["tuple"],
        serde_json::json!(["root", "other"]),
        "{report}"
    );
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn cli_opaque_backend_tier_follows_real_l2_artifact() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_l2_tier_formal_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let backend_dir = pkg.join("backends/min-checker");
    let proj = tmp.join("project");
    std::fs::create_dir_all(pkg.join("rules")).unwrap();
    std::fs::create_dir_all(pkg.join("l2/scenarios")).unwrap();
    std::fs::create_dir_all(&backend_dir).unwrap();
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"tier-pkg\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/min_val.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int } }\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("rules/min_val.siv"),
        r#"opaque rule tier_pkg.min_val on M { summary "Minimum" reason "External" docs "d.md" }"#,
    )
    .unwrap();
    std::fs::write(
        pkg.join("l2/scenarios/ok.siv"),
        "scenario ok on M expect pass {\n  Item a { v: 20 }\n}\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("l2/scenarios/low.siv"),
        "scenario low on M expect { tier_pkg.min_val: fail } {\n  Item a { v: 1 }\n}\n",
    )
    .unwrap();
    std::fs::write(
        backend_dir.join("backend.toml"),
        backend_toml("min-checker", "tier_pkg.min_val") + "cacheable = true\n",
    )
    .unwrap();
    std::fs::write(backend_dir.join("check.py"), MIN_CHECKER_PY).unwrap();

    write_project(&proj, &pkg, "tier-pkg", "use tier_pkg.min_val");
    ingest_item(&proj, &tmp, 20);

    // 1. No certification yet -> honest `uncertified`.
    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(0), "{report}");
    let v = verdict_of(&report, "tier_pkg.min_val");
    assert_eq!(v["status"], "PASS");
    assert_eq!(v["l2_tier"], "uncertified", "{v}");
    assert!(artifact_files(&proj).is_empty());

    // Human output shows the honest tier too.
    let human = Command::new(siv_bin())
        .args(["--project", proj.to_str().unwrap(), "run", "--static"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&human.stdout).contains("(L2: uncertified"),
        "{}",
        String::from_utf8_lossy(&human.stdout)
    );

    assert_eq!(run_json(&proj).1["projection_skipped"], true);

    // 2. `siv certify` against the project writes `<project>/.siv/cache/l2/<sha256>.json`.
    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("[L2 artifact] wrote"), "{out}");
    let files = artifact_files(&proj);
    assert_eq!(files.len(), 1, "{files:?}");
    let artifact: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&files[0]).unwrap()).unwrap();
    assert_eq!(artifact["tier"], "empirical");
    assert_eq!(artifact["inputs"]["rule"], "tier_pkg.min_val");
    assert_eq!(artifact["inputs"]["backend_id"], "min-checker");
    assert_eq!(
        files[0].file_stem().unwrap().to_str().unwrap(),
        artifact["key"].as_str().unwrap()
    );

    // 3. Same project, same backend -> certified tier.
    let (code, report, stderr) = run_json(&proj);
    assert_eq!(code, Some(0), "{report}");
    assert!(stderr.is_empty(), "no warnings expected: {stderr}");
    assert_eq!(
        verdict_of(&report, "tier_pkg.min_val")["l2_tier"],
        "empirical"
    );

    assert_eq!(report["projection_skipped"], false);
    assert_eq!(run_json(&proj).1["projection_skipped"], true);
    // 4. Editing the backend invalidates the certification.
    std::fs::write(
        backend_dir.join("check.py"),
        format!("{MIN_CHECKER_PY}# edited\n"),
    )
    .unwrap();
    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(0));
    assert_eq!(
        verdict_of(&report, "tier_pkg.min_val")["l2_tier"],
        "uncertified"
    );

    // 5. Re-certifying the edited backend restores a certified tier (new key, old file stays inert).
    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(0), "{out}");
    let (_, report, _) = run_json(&proj);
    assert_eq!(
        verdict_of(&report, "tier_pkg.min_val")["l2_tier"],
        "empirical"
    );

    // A corrupt artifact is never trusted.
    for f in artifact_files(&proj) {
        std::fs::write(f, "{ corrupt").unwrap();
    }
    let (code, report, stderr) = run_json(&proj);
    assert_eq!(code, Some(0));
    assert_eq!(
        verdict_of(&report, "tier_pkg.min_val")["l2_tier"],
        "uncertified"
    );
    assert!(
        stderr.contains("invalid L2 certification artifact"),
        "{stderr}"
    );

    assert_eq!(report["projection_skipped"], false);
    assert_eq!(run_json(&proj).1["projection_skipped"], false);

    // A new optional field in the metamodel invalidates the certificate.
    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(
        verdict_of(&run_json(&proj).1, "tier_pkg.min_val")["l2_tier"],
        "empirical"
    );
    std::fs::write(
        pkg.join("metamodel.siv"),
        "metamodel M {\n  entity Item {\n    v: Int\n    w?: Int\n  }\n}\n",
    )
    .unwrap();
    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(
        verdict_of(&report, "tier_pkg.min_val")["l2_tier"],
        "uncertified"
    );

    // If artifacts cannot be persisted, `--format json` prints exactly one JSON document
    //    (the error), not the report followed by an error object.
    let _ = std::fs::remove_dir_all(proj.join(".siv/cache/l2"));
    std::fs::write(proj.join(".siv/cache/l2"), "not a directory").unwrap();
    let out = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "--format",
            "json",
            "certify",
            pkg.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout must be a single JSON document ({e}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    assert!(
        doc.get("verdicts").is_none() && doc.get("backends").is_none(),
        "{doc}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

const OPAQUE_RULES: &str = "opaque rule opq_pkg.min_val on M {\n  summary \"v >= 10\"\n  reason \"checked by an external program\"\n  docs \"d.md\"\n}\n";

fn write_opaque_pkg(pkg: &std::path::Path) {
    std::fs::create_dir_all(pkg.join("rules")).unwrap();
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"opq-pkg\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/min_val.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int } }\n",
    )
    .unwrap();
    std::fs::write(pkg.join("rules/min_val.siv"), OPAQUE_RULES).unwrap();
}

#[test]
#[cfg(unix)]
fn opaque_cache_rechecks_command_files_environment_and_current_authorization() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_opaque_cache_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("consumer");
    let backend = pkg.join("backends/min-checker");
    write_opaque_pkg(&pkg);
    fs::create_dir_all(&backend).unwrap();
    write_project(&proj, &pkg, "opq-pkg", "use opq_pkg.min_val");
    ingest_item(&proj, &tmp, 10);
    // Both the explicit executable and its file argument live outside the package.
    let wrapper = tmp.join("checker");
    let script = tmp.join("external.py");
    fs::write(&wrapper, "#!/bin/sh\nexec python3 \"$@\"\n").unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(&script, MIN_CHECKER_PY).unwrap();
    let manifest = backend.join("backend.toml");
    let base = backend_toml("min-checker", "opq_pkg.min_val")
        .replace("python3", wrapper.to_str().unwrap())
        .replace("check.py", script.to_str().unwrap());
    fs::write(&manifest, &base).unwrap();
    let probe = |value: &str, args: &[&str], code, hit, memory: &str| {
        let result = Command::new(siv_bin())
            .args([
                "--project",
                proj.to_str().unwrap(),
                "--format",
                "json",
                "run",
                "--static",
                "--profile",
            ])
            .args(args)
            .env("SIV_SUBPROCESS_ENV_PASSTHROUGH", "FLOOR_OVERRIDE")
            .env("SIV_SUBPROCESS_MEMORY_LIMIT_MB", memory)
            .env("FLOOR_OVERRIDE", value)
            .output()
            .unwrap();
        let out = String::from_utf8(result.stdout).unwrap();
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.code(), Some(code), "{out}\n{stderr}");
        let report: serde_json::Value = serde_json::from_str(&out).unwrap();
        let v = verdict_of(&report, "opq_pkg.min_val");
        assert_eq!(v["backends"][0]["cache_hit"], hit, "{report}");
        assert_eq!(report["projection_skipped"], hit, "{report}");
        assert_eq!(report["profile"]["rules"][0]["cache_hit"], hit, "{report}");
        assert!(!out.contains(value) && !stderr.contains(value));
        let db = fs::read(proj.join(".siv/cache/facts.db")).unwrap();
        assert!(!db.windows(value.len()).any(|s| s == value.as_bytes()));
        report["profile"]["rules"][0]["cache_reason"].clone()
    };
    let check = |v: &str, args: &[&str], code, hit| probe(v, args, code, hit, "2048");
    let a = "override_for_first_probe";
    let b = "override_for_second_probe";
    assert_eq!(check(a, &[], 0, false), "backend_not_cacheable");
    check(a, &[], 0, false);
    fs::write(&manifest, format!("{base}cacheable = true\n")).unwrap();
    assert_eq!(check(a, &[], 0, false), "no_valid_entry");
    assert_eq!(check(a, &[], 0, true), "reused");
    assert_eq!(check(a, &["--no-cache"], 0, false), "disabled");
    check(a, &[], 0, true);
    probe(a, &[], 0, false, "1024");
    probe(a, &[], 0, true, "1024");
    check(a, &[], 0, false);
    check(a, &[], 0, true);
    // Changing the script can turn the reused pass into an actual failure.
    fs::write(
        &script,
        MIN_CHECKER_PY.replace(
            "floor = data[\"params\"].get(\"floor\", 10)",
            "import os\nfloor = 11 if 'first' in os.environ['FLOOR_OVERRIDE'] else 10",
        ),
    )
    .unwrap();
    check(a, &[], 1, false);
    check(a, &[], 1, true);
    assert_eq!(check(b, &[], 0, false), "no_valid_entry");
    check(b, &[], 0, true);
    // An ignored build subdirectory can still carry an execution dependency.
    fs::create_dir_all(backend.join("target")).unwrap();
    fs::write(backend.join("target/input.txt"), "new settings").unwrap();
    check(b, &[], 0, false);
    check(b, &[], 0, true);
    fs::write(&wrapper, "#!/bin/sh\nexit 12\n").unwrap();
    check(b, &[], 3, false);
    check(b, &[], 3, false);
    fs::write(&wrapper, "#!/bin/sh\n# restored\nexec python3 \"$@\"\n").unwrap();
    check(b, &[], 0, false);
    check(b, &[], 0, true);
    fs::write(&manifest, format!("{base}cacheable = false\n")).unwrap();
    check(b, &[], 0, false);
    check(b, &[], 0, false);
    fs::write(&manifest, format!("{base}cacheable = true\n")).unwrap();
    check(b, &[], 0, true);
    // A directory argument has no file identity. A live run can still succeed.
    let ambiguous = base.replace("external.py\"]", "external.py\", \".\"]");
    fs::write(&manifest, format!("{ambiguous}cacheable = true\n")).unwrap();
    assert_eq!(check(b, &[], 0, false), "unavailable");
    check(b, &[], 0, false);
    fs::write(&manifest, format!("{base}cacheable = true\n")).unwrap();
    check(b, &[], 0, false);
    check(b, &[], 0, true);
    fs::write(proj.join("siv/runtime.toml"), "").unwrap();
    let (code, _, _) = run_json(&proj);
    assert_eq!(code, Some(3));
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn opaque_cache_binds_wasm_module_to_the_current_projection() {
    use std::fs;
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_opaque_wasm_cache_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("consumer");
    let backend = pkg.join("backends/wasm");
    write_opaque_pkg(&pkg);
    fs::create_dir_all(&backend).unwrap();
    write_project(&proj, &pkg, "opq-pkg", "use opq_pkg.min_val");
    fs::write(
        backend.join("backend.toml"),
        r#"
id = "wasm"
rule = "opq_pkg.min_val"
kind = "programmatic"
entry = "checker.wat"
regime = "exact_static"
cacheable = true
"#,
    )
    .unwrap();
    let module = backend.join("checker.wat");
    fs::write(&module, r#"(module
  (import "wasi_snapshot_preview1" "fd_write" (func $write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 64) "\00\04\00\00\1f\00\00\00")
  (data (i32.const 1024) "{\"kind\":\"done\",\"status\":\"pass\"}\n")
  (func (export "_start") (drop (call $write (i32.const 1) (i32.const 64) (i32.const 1) (i32.const 96)))))"#).unwrap();
    for value in [11, 12] {
        ingest_item(&proj, &tmp, value);
        for hit in [false, true] {
            let (code, report, stderr) = run_json(&proj);
            assert_eq!(code, Some(0), "{report} {stderr}");
            assert_eq!(report["projection_skipped"], hit, "{report}");
        }
    }
    fs::write(&module, "invalid module").unwrap();
    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(3), "{report}");
    assert_eq!(report["projection_skipped"], false);
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn cli_opaque_rule_without_backend_is_blocking_no_evidence() {
    let tmp = std::env::temp_dir().join(format!("siv_opaque_no_backend_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    write_opaque_pkg(&pkg);
    write_project(&proj, &pkg, "opq-pkg", "use opq_pkg.min_val");
    ingest_item(&proj, &tmp, 20);

    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(2), "{report}");
    let v = verdict_of(&report, "opq_pkg.min_val");
    assert_eq!(v["status"], "NO_EVIDENCE");
    assert_eq!(v["blocking_no_evidence"], true);
    assert!(v["l2_tier"].is_null());
    assert_eq!(report["exit_code"], 2);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn opaque_backend_cannot_opt_out_of_scenario_expectations() {
    let tmp = std::env::temp_dir().join(format!("siv_backend_direction_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    write_opaque_pkg(&pkg);
    let backend = pkg.join("backends/min-checker");
    std::fs::create_dir_all(&backend).unwrap();
    write_project(&proj, &pkg, "opq-pkg", "use opq_pkg.min_val");
    let manifest =
        backend_toml("min-checker", "opq_pkg.min_val").replace("exact_static", "soundy_static");
    for direction in ["fn", "fp"] {
        std::fs::write(
            backend.join("backend.toml"),
            format!("{manifest}error_direction = '{direction}'\n"),
        )
        .unwrap();
        let (code, out) = certify(&proj, &pkg);
        assert_eq!(code, Some(3), "{out}");
        for expected in ["error_direction", "backend.toml", "match every scenario"] {
            assert!(out.contains(expected), "{out}");
        }
        assert!(artifact_files(&proj).is_empty());
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cli_l2_requires_opaque_evidence_and_uses_the_backend_for_negative_scenarios() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_opaque_evidence_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    write_opaque_pkg(&pkg);
    // Trust the backend for the consumer's run even before its manifest exists.
    std::fs::create_dir_all(pkg.join("backends/min-checker")).unwrap();
    write_project(&proj, &pkg, "opq-pkg", "use opq_pkg.min_val");

    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains("NO_EVIDENCE") && out.contains("opq_pkg.min_val"),
        "{out}"
    );

    let dir = pkg.join("backends/min-checker");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("backend.toml"),
        backend_toml("min-checker", "opq_pkg.min_val"),
    )
    .unwrap();
    std::fs::write(dir.join("check.py"), MIN_CHECKER_PY).unwrap();
    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains("NO_EVIDENCE") && out.contains("scenarios=0/0"),
        "{out}"
    );
    assert!(out.contains("no applicable scenarios"), "{out}");
    assert!(
        !out.contains("diff_worlds") && !out.contains("differential worlds"),
        "{out}"
    );
    assert!(artifact_files(&proj).is_empty());

    ingest_item(&proj, &tmp, 20);
    let suite = pkg.join("l2/scenarios");
    std::fs::create_dir_all(&suite).unwrap();
    std::fs::write(
        suite.join("ok.siv"),
        "scenario ok on M expect pass { Item a { v: 20 } }",
    )
    .unwrap();
    let scenario = suite.join("low.siv");
    std::fs::write(
        &scenario,
        "scenario low on M expect { opq_pkg.min_val: fail } { Item a { v: 1 } }",
    )
    .unwrap();
    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("expected=FAIL, actual=FAIL"), "{out}");
    assert_eq!(artifact_files(&proj).len(), 1);

    // Changing the suite selects a new key even before the next certification.
    // An artifact for the previous content remains inert.
    let original = artifact_files(&proj);
    let assert_uncertified = || {
        let (_, report, _) = run_json(&proj);
        assert_eq!(
            verdict_of(&report, "opq_pkg.min_val")["l2_tier"],
            "uncertified"
        );
    };
    std::fs::remove_file(&scenario).unwrap();
    assert_uncertified();
    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(1), "{out}");
    assert_eq!(artifact_files(&proj), original);

    // A real PASS cannot satisfy an expected failure.
    std::fs::write(
        &scenario,
        "scenario low on M expect { opq_pkg.min_val: fail } { Item a { v: 20 } }",
    )
    .unwrap();
    assert_uncertified();
    let output = Command::new(siv_bin())
        .current_dir(&pkg)
        .args(["test", "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let test: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let backend = &test["backends"][0];
    assert_eq!(backend["rule"], "opq_pkg.min_val", "{test}");
    assert_eq!(backend["passed"], false, "{test}");
    assert_eq!(backend["scenarios_failed"], 1, "{test}");
    assert_eq!(
        backend["discrepancies"][0]["backend_status"], "PASS",
        "{test}"
    );
    assert!(backend.get("artifact_key").is_none());
    assert!(backend.get("certified").is_none());
    assert_eq!(artifact_files(&proj), original);
    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(1), "{out}");
    assert!(
        out.contains("expected=FAIL, actual=PASS") && out.contains("FN=1"),
        "{out}"
    );
    assert_eq!(artifact_files(&proj), original);
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn cli_opaque_rule_backend_is_uncertified_until_certify_writes_empirical_artifact() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_opaque_tier_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let backend_dir = pkg.join("backends/min-checker");
    let proj = tmp.join("project");
    write_opaque_pkg(&pkg);
    std::fs::create_dir_all(pkg.join("l2/scenarios")).unwrap();
    std::fs::write(
        pkg.join("l2/scenarios/low.siv"),
        "scenario low on M expect { opq_pkg.min_val: fail } { Item a { v: 1 } }",
    )
    .unwrap();
    std::fs::write(
        pkg.join("l2/scenarios/ok.siv"),
        "scenario ok on M expect pass {\n  Item a { v: 20 }\n}\n",
    )
    .unwrap();
    std::fs::create_dir_all(&backend_dir).unwrap();
    std::fs::write(
        backend_dir.join("backend.toml"),
        backend_toml("min-checker", "opq_pkg.min_val"),
    )
    .unwrap();
    std::fs::write(backend_dir.join("check.py"), MIN_CHECKER_PY).unwrap();
    write_project(&proj, &pkg, "opq-pkg", "use opq_pkg.min_val");
    ingest_item(&proj, &tmp, 20);

    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(0), "{report}");
    let v = verdict_of(&report, "opq_pkg.min_val");
    assert_eq!(v["status"], "PASS");
    assert_eq!(v["blocking_no_evidence"], false);
    assert_eq!(v["l2_tier"], "uncertified");

    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(artifact_files(&proj).len(), 1, "{out}");

    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(
        verdict_of(&report, "opq_pkg.min_val")["l2_tier"],
        "empirical"
    );

    // A backend that fails certification must not keep (or earn) a certified tier.
    std::fs::write(
        backend_dir.join("check.py"),
        "import sys\nprint('{\"entity_id\": \"x\", \"message\": \"always fails\"}')\n",
    )
    .unwrap();
    let (code, _) = certify(&proj, &pkg);
    assert_eq!(code, Some(1), "buggy backend must fail L2");
    let (_, report, _) = run_json(&proj);
    assert_eq!(
        verdict_of(&report, "opq_pkg.min_val")["l2_tier"],
        "uncertified"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cli_l2_tier_follows_shared_scenarios_scope_and_schema() {
    if !require_z3() {
        return;
    }
    let tmp = std::env::temp_dir().join(format!("siv_shared_tier_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    write_opaque_pkg(&pkg);
    let dir = pkg.join("backends/min-checker");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("backend.toml"),
        backend_toml("min-checker", "opq_pkg.min_val"),
    )
    .unwrap();
    std::fs::write(dir.join("check.py"), MIN_CHECKER_PY).unwrap();
    write_project(&proj, &pkg, "opq-pkg", "use opq_pkg.min_val");
    ingest_item(&proj, &tmp, 20);

    let scenarios = pkg.join("l2/scenarios");
    std::fs::create_dir_all(&scenarios).unwrap();
    let example = scenarios.join("minimum.siv");
    let source = "scenario ok on M expect pass { Item a { v: 20 } }\n\
        scenario low on M expect { opq_pkg.min_val: fail } { Item b { v: 1 } }";
    std::fs::write(&example, source).unwrap();
    let tier = |expected: &str| {
        let (code, report, stderr) = run_json(&proj);
        assert_eq!(code, Some(0), "{report} {stderr}");
        assert_eq!(
            verdict_of(&report, "opq_pkg.min_val")["l2_tier"],
            expected,
            "{report} {stderr}"
        );
        stderr
    };
    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(0), "{out}");
    let files = artifact_files(&proj);
    let artifact: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&files[0]).unwrap()).unwrap();
    let evidence = &artifact["inputs"]["evidence"];
    assert_eq!(evidence["solver_scope"], 6);
    assert_eq!(
        evidence["models_per_polarity"],
        siv_runner::L2_MODELS_PER_POLARITY
    );
    assert_eq!(evidence["scenario_digest"].as_str().unwrap().len(), 64);
    tier("empirical");

    std::fs::write(scenarios.join("README.md"), "review notes").unwrap();
    std::fs::write(pkg.join("rules/min_val.siv"), format!("\n{OPAQUE_RULES}")).unwrap();
    tier("empirical");
    std::fs::write(&example, source.replace(": fail", ": pass")).unwrap();
    tier("uncertified");
    std::fs::write(&example, source.replace("v: 20", "v: 21")).unwrap();
    tier("uncertified");
    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(0), "{out}");
    assert_eq!(artifact_files(&proj).len(), 2);
    tier("empirical");

    let runtime = proj.join("siv/runtime.toml");
    let config = std::fs::read_to_string(&runtime).unwrap();
    std::fs::write(&runtime, format!("{config}\n[solver]\ndefault_scope = 3\n")).unwrap();
    tier("uncertified");
    std::fs::write(&runtime, config).unwrap();
    let schema = pkg.join("metamodel.siv");
    let mm = std::fs::read_to_string(&schema).unwrap();
    std::fs::write(&schema, mm.replace("v: Int", "v: Int g?: Int")).unwrap();
    tier("uncertified");
    std::fs::write(&schema, mm).unwrap();
    tier("empirical");
    // An older engine could issue matching evidence even when a suite
    // supplied declarations of its own. Synthesize that historical cache entry.
    std::fs::write(
        &example,
        format!("{source}\npredicate helper(i: Item) = i.v >= 10"),
    )
    .unwrap();
    let suite = siv_pkg::loader::ScenarioSuite::load(&pkg).unwrap();
    let mut prior: siv_runner::CertificationArtifact = serde_json::from_value(artifact).unwrap();
    prior.inputs.evidence =
        siv_runner::CertificationEvidence::new(&suite, 6, siv_runner::L2_MODELS_PER_POLARITY);
    prior.key = prior.inputs.key();
    siv_runner::write_artifact(&proj, &prior).unwrap();
    let warning = tier("uncertified");
    assert!(warning.contains("only scenario declarations"), "{warning}");
    std::fs::write(&example, source).unwrap();
    tier("empirical");

    std::fs::write(&example, [0xff]).unwrap();
    assert!(tier("uncertified").contains("cannot read L2 scenario evidence"));
    std::fs::remove_dir_all(tmp).unwrap();
}

/// Integer semantics: arithmetic is exact over `i64`, so a rule whose arithmetic overflows is an
/// `ERROR` verdict for THAT rule (exit 3, structured `integer_overflow`), never a silent
/// PASS/FAIL, a crash of the whole run, or a REAL-coerced comparison. Rules that do not overflow
/// keep their normal verdicts.
#[test]
fn cli_integer_overflow_is_a_per_rule_error_with_exit_3() {
    let tmp = std::env::temp_dir().join(format!("siv_int_overflow_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    std::fs::create_dir_all(pkg.join("rules")).unwrap();
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"ovf-pkg\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/r.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int } }\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("rules/r.siv"),
        "rule ovf_pkg.next_positive on M {\n  summary \"v + 1 > 0\"\n  docs \"d.md\"\n  invariant {\n    for i: Item\n    assert i.v + 1 > 0\n  }\n}\nrule ovf_pkg.positive on M {\n  summary \"v > 0\"\n  docs \"d.md\"\n  invariant {\n    for i: Item\n    assert i.v > 0\n  }\n}\n",
    )
    .unwrap();
    write_project(
        &proj,
        &pkg,
        "ovf-pkg",
        "use ovf_pkg.next_positive\n  use ovf_pkg.positive",
    );

    // i64::MAX + 1 does not fit: ERROR for `next_positive`; `positive` is unaffected.
    ingest_item(&proj, &tmp, i64::MAX);
    let (code, report, stderr) = run_json(&proj);
    assert_eq!(code, Some(3), "{report}\n{stderr}");
    let v = verdict_of(&report, "ovf_pkg.next_positive");
    assert_eq!(v["status"], "ERROR", "{v}");
    let text = v.to_string();
    assert!(text.contains("integer_overflow"), "{text}");
    assert!(text.contains("integer overflow"), "{text}");
    assert_eq!(verdict_of(&report, "ovf_pkg.positive")["status"], "PASS");
    assert_eq!(report["errors"], 1, "{report}");

    // i64::MAX - 1 + 1 is exactly i64::MAX: representable, evaluated normally.
    ingest_item(&proj, &tmp, i64::MAX - 1);
    let (code, report, stderr) = run_json(&proj);
    assert_eq!(code, Some(0), "{report}\n{stderr}");
    assert_eq!(
        verdict_of(&report, "ovf_pkg.next_positive")["status"],
        "PASS"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn locally_discovered_external_extractor_requires_consent_before_execution() {
    use std::{fs, os::unix::fs::symlink};
    let tmp = std::env::temp_dir().join(format!("siv_discovered_trust_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let project = tmp.join("project");
    let package = tmp.join("shared");
    fs::create_dir_all(project.join("siv/extractors")).unwrap();
    fs::create_dir_all(project.join("src")).unwrap();
    fs::create_dir_all(&package).unwrap();
    fs::write(project.join("src/example.txt"), "one").unwrap();
    fs::write(
        package.join("siv.extractor.toml"),
        r#"[package]
name = "example"
version = "0.1.0"
[extractor]
dependencies = []
schema = "schema.siv"
cache_scope = "per_file"
file_patterns = ["**/*.txt"]
command = ["python3", "extract.py"]
"#,
    )
    .unwrap();
    fs::write(
        package.join("schema.siv"),
        "metamodel Demo { entity Item { name: String } }",
    )
    .unwrap();
    fs::write(package.join("extract.py"), r#"from pathlib import Path
import sys
sys.stdin.read()
Path(__file__).with_name("ran").touch()
print('{"kind":"header","schema_version":1}')
print('{"kind":"entity","id":"one","type":"Demo.Item","attrs":{"name":"one"},"source_file":"src/example.txt","line":1}')
"#).unwrap();
    symlink(&package, project.join("siv/extractors/link")).unwrap();
    let marker = package.join("ran");
    let invoke = |cmd| {
        Command::new(siv_bin())
            .arg("--project")
            .arg(&project)
            .arg(cmd)
            .output()
            .unwrap()
    };
    assert!(invoke("init").status.success());

    let runtime = project.join("siv/runtime.toml");
    let config = "[extractors.link]\ntargets = ['src']\n";
    fs::write(&runtime, config).unwrap();
    if require_z3() {
        let checked = invoke("check");
        assert!(checked.status.success(), "{checked:?}");
    }
    let refused = invoke("run");
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    for needle in [
        "outside the project root",
        "[extractors.link]",
        "trusted = true",
    ] {
        assert!(stderr.contains(needle), "{stderr}");
    }
    assert!(!marker.exists());
    assert!(!project.join(".siv/cache/facts.db").exists());

    fs::write(&runtime, "").unwrap();
    let disabled = invoke("run");
    assert!(disabled.status.success(), "{disabled:?}");
    assert!(!marker.exists());

    fs::write(&runtime, format!("{config}trusted = true\n")).unwrap();
    let approved = invoke("run");
    assert!(approved.status.success(), "{approved:?}");
    assert!(marker.is_file());
    let _ = fs::remove_dir_all(tmp);
}

/// ADR-012 amendment 3: an extractor from an external package never runs without `trusted = true`,
/// while the very same package vendored inside the repository does.
#[test]
fn cli_run_refuses_untrusted_external_extractor_but_runs_in_repo_one() {
    fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if src.is_dir() {
                copy_dir(&src, &dst);
            } else {
                std::fs::copy(&src, &dst).unwrap();
            }
        }
    }
    let tmp = std::env::temp_dir().join(format!("siv_cli_trust_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("project");
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::create_dir_all(proj.join("db/migrations")).unwrap();
    std::fs::write(
        proj.join("db/migrations/001.sql"),
        "CREATE TABLE a (id INT, org_id TEXT);\n",
    )
    .unwrap();

    let sql_path = path_with(&siv_extract_sql_dir());
    let root = repo_root();
    let gs_root = root.join("examples/golden-set");
    let ext_src = root.join("stdlib/sql");
    // External copy (sibling of the project) and in-repo copy (inside the project root).
    copy_dir(&ext_src, &tmp.join("shared/siv-extract-sql"));
    copy_dir(&ext_src, &proj.join("vendor/siv-extract-sql"));

    let common = format!(
        "[rulesets]\nmulti-tenant = {{ path = \"{0}/packages/multi-tenant\" }}\n\n[presets]\npostgres-multi-tenant = {{ path = \"{0}/packages/postgres-multi-tenant-preset\" }}\n\n[extractors]\n",
        gs_root.display()
    );
    std::fs::write(
        proj.join("siv/ruleset.siv"),
        "ruleset demo {\n  use multi_tenant.require_column(column_name: \"org_id\")\n}\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/binder.siv"),
        "binder demo {\n  import preset \"postgres-multi-tenant\"\n}\n",
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(siv_bin())
            .env("PATH", &sql_path)
            .args(["--project", proj.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap()
    };

    // External extractor, `trusted` omitted: exit 3 with an actionable message, nothing executed.
    std::fs::write(
        proj.join("siv/deps.toml"),
        format!("{common}siv-extract-sql = {{ path = \"../../shared/siv-extract-sql\" }}\n"),
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.siv-extract-sql]\ntargets = [\"db/migrations\"]\n",
    )
    .unwrap();
    let refused = run(&["run", "--static", "--no-cache"]);
    assert_eq!(
        refused.status.code(),
        Some(3),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("siv-extract-sql"), "{stderr}");
    assert!(stderr.contains("trusted = true"), "{stderr}");
    assert!(stderr.contains("[extractors.siv-extract-sql]"), "{stderr}");

    // Same extractor with `trusted = true`: runs.
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.siv-extract-sql]\ntargets = [\"db/migrations\"]\ntrusted = true\n",
    )
    .unwrap();
    let trusted = run(&["run", "--static", "--no-cache"]);
    assert_eq!(
        trusted.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&trusted.stdout),
        String::from_utf8_lossy(&trusted.stderr)
    );

    // In-repo copy (path dependency inside the project root): no `trusted` needed.
    std::fs::write(
        proj.join("siv/deps.toml"),
        format!("{common}siv-extract-sql = {{ path = \"../vendor/siv-extract-sql\" }}\n"),
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.siv-extract-sql]\ntargets = [\"db/migrations\"]\n",
    )
    .unwrap();
    let in_repo = run(&["run", "--static", "--no-cache"]);
    assert_eq!(
        in_repo.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&in_repo.stdout),
        String::from_utf8_lossy(&in_repo.stderr)
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

// ---------------------------------------------------------------------------------------------
// examples/no-io-in-tx: generic Python reference example (ruleset + python-transactions extractor)
// ---------------------------------------------------------------------------------------------

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if e.file_name() == ".siv" || e.file_name() == "__pycache__" {
            continue;
        }
        if src.is_dir() {
            copy_tree(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

/// Temp copy of the whole example package (the consumer project's `deps.toml` points at `../..`
/// and `../../extractors/python-transactions`, so the relative layout is preserved).
fn no_io_in_tx_copy(tag: &str) -> (PathBuf, PathBuf) {
    let tmp = std::env::temp_dir().join(format!("siv_cli_no_io_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/no-io-in-tx");
    copy_tree(&src, &tmp);
    let proj = tmp.join("example-project");
    (tmp, proj)
}

/// `siv run --static [--no-cache] --format json` on `proj`: (exit code, report, stderr).
fn run_example(proj: &std::path::Path, no_cache: bool) -> (Option<i32>, serde_json::Value, String) {
    let mut cmd = Command::new(siv_bin());
    cmd.args(["--project", proj.to_str().unwrap(), "run", "--static"]);
    if no_cache {
        cmd.arg("--no-cache");
    }
    let out = cmd.args(["--format", "json"]).output().unwrap();
    let report = serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null);
    (
        out.status.code(),
        report,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// `(entity_id, source_file, line)` of the violating transaction scopes of the rule, sorted. A rule
/// reports one finding per `(transaction, external call)` tuple (ADR-013), so a scope that reaches
/// several external calls appears once here; see `no_io_tuples` for the tuples themselves.
fn no_io_findings(report: &serde_json::Value) -> Vec<(String, String, u64)> {
    let verdict = &report["verdicts"][0];
    assert_eq!(verdict["rule"], "reliability.no_io_in_tx", "{report}");
    let mut v: Vec<(String, String, u64)> = verdict["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            assert_eq!(f["rule"], "reliability.no_io_in_tx");
            assert_eq!(
                f["message"],
                format!(
                    "Code running inside a database transaction must not reach external I/O without crossing a post-commit or async boundary (violating entity: {}; tuple: {})",
                    f["entity_id"].as_str().unwrap(),
                    f["tuple"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|x| x.as_str().unwrap())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            );
            (
                f["entity_id"].as_str().unwrap().to_string(),
                f["source_file"].as_str().unwrap().to_string(),
                f["line"].as_u64().unwrap(),
            )
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The `[transaction, external call]` tuple of every finding of the rule, sorted.
fn no_io_tuples(report: &serde_json::Value) -> Vec<Vec<String>> {
    let mut tuples: Vec<Vec<String>> = report["verdicts"][0]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            f["tuple"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect()
        })
        .collect();
    tuples.sort();
    tuples
}

/// Keep the first-run tutorial reproducible, including a green check with no applicable pairs.
#[test]
fn cli_no_io_in_tx_quickstart_fails_then_passes_with_coverage() {
    let (tmp, _) = no_io_in_tx_copy("quickstart");
    let project = tmp.join("quickstart");
    // The walkthrough uses the exact S3 helper shown in the checkout fixture.
    assert_eq!(
        std::fs::read(project.join("app/storage.py")).unwrap(),
        std::fs::read(
            tmp.join("extractors/python-transactions/l2/fixtures/large/input/app/infra/storage.py")
        )
        .unwrap()
    );
    check_checkout(
        &project,
        r#"upload(f"audit/{order.id}", b"")"#,
        "app.storage.upload",
        ["io:app:boto3.client", "io:app:boto3.client.put_object"],
    );
    let _ = std::fs::remove_dir_all(tmp);
}

/// Preserve coverage of a context-managed SMTP client behind a cross-module call.
#[test]
fn cli_no_io_in_tx_smtp_context_manager_and_callback() {
    let (tmp, _) = no_io_in_tx_copy("smtp_context");
    let project = tmp.join("quickstart");
    let app = project.join("app");
    std::fs::rename(app.join("storage.py"), app.join("mail.py")).unwrap();
    std::fs::write(
        app.join("mail.py"),
        r#"import smtplib


def send_mail(address):
    with smtplib.SMTP("localhost") as server:
        server.sendmail("shop@example.com", [address], "hello")
"#,
    )
    .unwrap();
    let file = app.join("checkout.py");
    let direct = std::fs::read_to_string(&file)
        .unwrap()
        .replace(
            "from app.storage import upload",
            "from app.mail import send_mail",
        )
        .replace(
            r#"upload(f"audit/{order.id}", b"")"#,
            "send_mail(order.email)",
        );
    std::fs::write(&file, &direct).unwrap();
    check_checkout(
        &project,
        "send_mail(order.email)",
        "app.mail.send_mail",
        ["io:app:smtplib.SMTP", "io:app:smtplib.SMTP.sendmail"],
    );
    let _ = std::fs::remove_dir_all(tmp);
}

fn check_checkout(project: &std::path::Path, call: &str, callback: &str, io: [&str; 2]) {
    use siv_store::FactStore;
    let check = |code: i32, status: &str, pairs: u64| {
        let mut cmd = Command::new(siv_bin());
        cmd.arg("--project")
            .arg(project)
            .args(["run", "--invalidate-cache"]);
        let out = cmd.args(["--format", "json"]).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["total_invariants"], 1, "{report}");
        assert_eq!(report["verdicts"][0]["status"], status, "{report}");
        assert_eq!(
            report["verdicts"][0]["entities_evaluated"], pairs,
            "{report}"
        );
        if status == "FAIL" {
            let tx = "app.checkout.place#tx@6";
            assert_eq!(
                no_io_tuples(&report),
                vec![vec![tx, io[0]], vec![tx, io[1]]]
            );
        }
        no_io_findings(&report)
    };

    assert_eq!(
        check(1, "FAIL", 2),
        vec![(
            "app.checkout.place#tx@6".into(),
            "app/checkout.py".into(),
            6
        )]
    );

    let file = project.join("app/checkout.py");
    let fixed = std::fs::read_to_string(&file)
        .unwrap()
        .replace(call, &format!("transaction.on_commit(lambda: {call})"));
    std::fs::write(&file, &fixed).unwrap();
    assert!(check(0, "PASS", 2).is_empty());

    // Losing the callback also gives PASS with two pairs. Check the deferred path itself.
    let relations = FactStore::open(&FactStore::default_db_path(project))
        .unwrap()
        .load_all_relations()
        .unwrap();
    let hook = "app.checkout.place#hook@9";
    for (from, to) in [("app.checkout.place", hook), (hook, callback)] {
        assert!(
            relations
                .iter()
                .any(|r| r.name == "py_tx.Callable.calls" && r.from_id == from && r.to_ids == [to]),
            "missing deferred call {from} -> {to}: {relations:#?}"
        );
    }

    std::fs::write(&file, fixed.replace("@transaction.atomic\n", "")).unwrap();
    assert!(check(0, "PASS", 0).is_empty());
}

/// Keep the inventory-sync tutorial reproducible: FAIL -> move read before atomic -> PASS,
/// verifying the extracted call edges and visible coverage counts.
#[test]
fn cli_no_io_in_tx_inventory_sync_fails_then_passes_with_coverage() {
    use siv_store::FactStore;

    let (tmp, _) = no_io_in_tx_copy("inventory_sync");
    let project = tmp.join("inventory-sync");
    let check = |code: i32, status: &str, pairs: u64| {
        let mut cmd = Command::new(siv_bin());
        cmd.arg("--project")
            .arg(&project)
            .args(["run", "--invalidate-cache"]);
        let out = cmd.args(["--format", "json"]).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["total_invariants"], 1, "{report}");
        assert_eq!(report["verdicts"][0]["status"], status, "{report}");
        assert_eq!(
            report["verdicts"][0]["entities_evaluated"], pairs,
            "{report}"
        );
        if status == "FAIL" {
            let tx = "app.inventory.sync_stock#tx@16";
            assert_eq!(no_io_tuples(&report), vec![vec![tx, "io:app:requests.get"]]);
        }
        no_io_findings(&report)
    };

    assert_eq!(
        check(1, "FAIL", 1),
        vec![(
            "app.inventory.sync_stock#tx@16".into(),
            "app/inventory.py".into(),
            16
        )]
    );

    let file = project.join("app/inventory.py");
    let orig = std::fs::read_to_string(&file).unwrap();
    let fixed = orig.replace(
        "    with transaction.atomic():\n        item = items.select_for_update().get(sku=sku)\n        snapshot = fetch_stock(sku)\n",
        "    snapshot = fetch_stock(sku)\n    with transaction.atomic():\n        item = items.select_for_update().get(sku=sku)\n",
    );
    assert_ne!(orig, fixed, "expected inventory-sync snippet to match");
    std::fs::write(&file, &fixed).unwrap();
    assert!(check(0, "PASS", 1).is_empty());

    // Confirm the transaction scope shifted to line 17, still calls apply_snapshot, no longer
    // reaches fetch_stock, and sync_stock still reaches io:app:requests.get outside the tx.
    let relations = FactStore::open(&FactStore::default_db_path(&project))
        .unwrap()
        .load_all_relations()
        .unwrap();
    for (from, to) in [
        (
            "app.inventory.sync_stock#tx@17",
            "app.inventory.apply_snapshot",
        ),
        ("app.inventory.sync_stock", "app.warehouse.fetch_stock"),
        ("app.warehouse.fetch_stock", "io:app:requests.get"),
    ] {
        assert!(
            relations
                .iter()
                .any(|r| r.name == "py_tx.Callable.calls" && r.from_id == from && r.to_ids == [to]),
            "missing call edge {from} -> {to}: {relations:#?}"
        );
    }
    assert!(
        !relations.iter().any(|r| {
            r.name == "py_tx.Callable.calls"
                && r.from_id == "app.inventory.sync_stock#tx@17"
                && r.to_ids == ["app.warehouse.fetch_stock"]
        }),
        "tx_scope must no longer call fetch_stock after moving the read before atomic: {relations:#?}"
    );

    let no_tx = fixed.replace(
        "    with transaction.atomic():\n        item = items.select_for_update().get(sku=sku)\n        return apply_snapshot(item, snapshot)\n",
        "    item = items.select_for_update().get(sku=sku)\n    return apply_snapshot(item, snapshot)\n",
    );
    assert_ne!(fixed, no_tx);
    std::fs::write(&file, &no_tx).unwrap();
    assert!(check(0, "PASS", 0).is_empty());
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn cli_no_io_in_tx_example_reports_exact_violations_and_verifies() {
    if !require_z3() {
        return;
    }
    let (tmp, proj) = no_io_in_tx_copy("exact");

    let verify = Command::new(siv_bin())
        .args(["--project", proj.to_str().unwrap(), "check", "--strict"])
        .output()
        .unwrap();
    assert_eq!(
        verify.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );

    let (code, report, stderr) = run_example(&proj, true);
    assert_eq!(code, Some(1), "report={report} stderr={stderr}");
    assert_eq!(report["failed"], 1);
    assert_eq!(report["verdicts"][0]["status"], "FAIL");
    // One finding per violating `(transaction scope, external call)` tuple, none for the clean
    // module or for the post-commit variant in billing.py (`charge_deferred`):
    //   orders.py   direct HTTP call inside `with session.begin()`
    //   billing.py  `@transaction.atomic` method -> self.announce -> notifications -> smtplib
    //   exports.py  boto3 + subprocess inside `with transaction.atomic()`
    assert_eq!(
        no_io_findings(&report),
        vec![
            (
                "app.billing.Billing.charge#tx@10".to_string(),
                "app/billing.py".to_string(),
                10
            ),
            (
                "app.exports.export_invoices#tx@9".to_string(),
                "app/exports.py".to_string(),
                9
            ),
            (
                "app.orders.place_order#tx@8".to_string(),
                "app/orders.py".to_string(),
                8
            ),
        ]
    );
    let tuples: Vec<(String, String)> = no_io_tuples(&report)
        .into_iter()
        .map(|t| {
            assert_eq!(t.len(), 2, "{t:?}");
            (t[0].clone(), t[1].clone())
        })
        .collect();
    let expected = [
        ("app.billing.Billing.charge#tx@10", "io:app:smtplib.SMTP"),
        (
            "app.billing.Billing.charge#tx@10",
            "io:app:smtplib.SMTP.quit",
        ),
        (
            "app.billing.Billing.charge#tx@10",
            "io:app:smtplib.SMTP.sendmail",
        ),
        ("app.exports.export_invoices#tx@9", "io:app:boto3.client"),
        (
            "app.exports.export_invoices#tx@9",
            "io:app:boto3.client.put_object",
        ),
        ("app.exports.export_invoices#tx@9", "io:app:subprocess.run"),
        ("app.orders.place_order#tx@8", "io:app:requests.post"),
    ];
    assert_eq!(
        tuples,
        expected
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect::<Vec<_>>(),
        "every finding carries the full [transaction, external call] tuple"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cli_no_io_in_tx_example_clean_module_passes() {
    if !require_z3() {
        return;
    }
    let (tmp, proj) = no_io_in_tx_copy("clean");
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[extractors.python-transactions]\ntargets = [\"app/clean.py\"]\ntrusted = true\n",
    )
    .unwrap();
    let (code, report, stderr) = run_example(&proj, true);
    assert_eq!(code, Some(0), "report={report} stderr={stderr}");
    assert_eq!(report["passed"], 1, "{report}");
    assert_eq!(report["verdicts"][0]["status"], "PASS");
    assert!(no_io_findings(&report).is_empty());
    let _ = std::fs::remove_dir_all(&tmp);
}

/// `[extractors.<name>.options]` configures the extractor and is part of its cache key: the same
/// project, run with the cache, reports a new violation once the options teach the extractor a
/// project-specific unit of work and I/O client.
#[test]
fn cli_no_io_in_tx_example_options_are_applied_and_invalidate_the_cache() {
    if !require_z3() {
        return;
    }
    let (tmp, proj) = no_io_in_tx_copy("options");
    std::fs::write(
        proj.join("app/unit.py"),
        "import notifier\nimport uow\n\n\ndef checkout(order):\n    with uow.start() as unit:\n        unit.save(order)\n        notifier.push(order.id)\n",
    )
    .unwrap();

    // Defaults do not know `uow.start` / `notifier.push`: still the three violations.
    let (code, report, stderr) = run_example(&proj, false);
    assert_eq!(code, Some(1), "report={report} stderr={stderr}");
    assert_eq!(no_io_findings(&report).len(), 3, "{report}");

    // Same cache, new options: the extractor re-runs and the unit of work is now a scope.
    let runtime = proj.join("siv/runtime.toml");
    let mut text = std::fs::read_to_string(&runtime).unwrap();
    text.push_str(
        "\n[extractors.python-transactions.options]\ntransaction_context_managers = [\"uow.start\"]\nio_calls = [\"notifier.push\"]\n",
    );
    std::fs::write(&runtime, text).unwrap();
    let (code, report, stderr) = run_example(&proj, false);
    assert_eq!(code, Some(1), "report={report} stderr={stderr}");
    let findings = no_io_findings(&report);
    assert_eq!(findings.len(), 4, "{report}");
    assert!(
        findings.contains(&(
            "app.unit.checkout#tx@6".to_string(),
            "app/unit.py".to_string(),
            6
        )),
        "{findings:?}"
    );

    // An unknown option is an error, never silently ignored.
    let mut text = std::fs::read_to_string(&runtime).unwrap();
    text.push_str("io_call = [\"typo\"]\n");
    std::fs::write(&runtime, text).unwrap();
    let (code, report, stderr) = run_example(&proj, false);
    assert_eq!(code, Some(3), "report={report} stderr={stderr}");
    let message = report["message"].as_str().unwrap_or_default();
    assert!(message.contains("unknown option(s) io_call"), "{report}");
    assert_eq!(report["status"], "aborted");
    assert_eq!(report["phase"], "extraction");
    assert_eq!(report["diagnostics"][0]["extractor"], "python-transactions");
    assert_eq!(report["diagnostics"][0]["message"], message);
    assert!(report.get("verdicts").is_none());

    let _ = std::fs::remove_dir_all(&tmp);
}

/// Python the extractor cannot parse fails the run with `file:line`; it never emits partial facts.
#[test]
fn cli_no_io_in_tx_example_unparseable_python_fails_with_file_and_line() {
    let (tmp, proj) = no_io_in_tx_copy("syntax");
    std::fs::write(
        proj.join("app/broken.py"),
        "def ok():\n    pass\n\ndef (:\n",
    )
    .unwrap();
    let out = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "run",
            "--static",
            "--no-cache",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("app/broken.py:4"), "{stderr}");
    assert!(stderr.contains("python-transactions"), "{stderr}");
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cli_no_io_in_tx_preserves_cross_module_call_graph_into_target_subdir() {
    use siv_store::FactStore;

    let (tmp, proj) = no_io_in_tx_copy("target_subdir");
    // Replace `app/` with a clean single-target Python package whose transaction calls a helper
    // inside `app/target/notifier.py` without changing `targets = ["app"]`.
    let app = proj.join("app");
    std::fs::remove_dir_all(&app).unwrap();
    std::fs::create_dir_all(app.join("target")).unwrap();
    std::fs::write(app.join("__init__.py"), "").unwrap();
    std::fs::write(app.join("target/__init__.py"), "").unwrap();
    std::fs::write(
        app.join("target/notifier.py"),
        "import requests\n\ndef send_alert(order_id: str) -> None:\n    requests.post(\"https://hooks.example.test\", json={\"id\": order_id})\n",
    )
    .unwrap();
    std::fs::write(
        app.join("orders.py"),
        "from sqlalchemy.orm import Session\nfrom app.target.notifier import send_alert\n\ndef complete_order(db: Session, order_id: str) -> None:\n    with db.begin():\n        send_alert(order_id)\n",
    )
    .unwrap();

    // 1. Initial cached run, warm cached run, and `--no-cache` run must all keep `app` and
    //    `app/target` grouped in one scope and detect the cross-module I/O violation.
    for no_cache in [false, false, true] {
        let (code, report, stderr) = run_example(&proj, no_cache);
        assert_eq!(
            code,
            Some(1),
            "no_cache={no_cache} report={report} stderr={stderr}"
        );
        assert_eq!(report["verdicts"][0]["status"], "FAIL", "{report}");
        assert_eq!(
            no_io_tuples(&report),
            vec![vec![
                "app.orders.complete_order#tx@5".to_string(),
                "io:app:requests.post".to_string(),
            ]],
            "no_cache={no_cache}: cross-module call into app/target must not be dropped"
        );
    }

    let db_path = FactStore::default_db_path(&proj);
    let store = FactStore::open(&db_path).unwrap();
    let full_stats = store.stats().unwrap();
    let rels: Vec<(String, Vec<String>)> = store
        .load_all_relations()
        .unwrap()
        .into_iter()
        .map(|r| (r.from_id, r.to_ids))
        .collect();
    for (from, to) in [
        (
            "app.orders.complete_order#tx@5",
            "app.target.notifier.send_alert",
        ),
        ("app.target.notifier.send_alert", "io:app:requests.post"),
    ] {
        assert!(
            rels.iter().any(|(f, t)| f == from && t == &[to]),
            "missing call edge {from} -> {to}: {rels:#?}"
        );
    }
    drop(store);

    // 2. A syntax error inside `app/target/notifier.py` fails closed (exit 3) while preserving
    //    the full prior SQLite state (entities and cross-module call edges).
    std::fs::write(app.join("target/notifier.py"), "def broken(:\n").unwrap();
    let failed = Command::new(siv_bin())
        .args(["--project", proj.to_str().unwrap(), "run", "--static"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(3), "{failed:?}");
    let after_fail_stats = FactStore::open(&db_path).unwrap().stats().unwrap();
    assert_eq!(after_fail_stats, full_stats);

    let _ = std::fs::remove_dir_all(&tmp);
}

// ---------------------------------------------------------------------------------------------
// Monotonic baselines (ADR-013)
// ---------------------------------------------------------------------------------------------

/// A throw-away project with rules `base.min(floor)` (single `for` variable) and `base.pair`
/// (two `for` variables), facts ingested from `(id, v, g, source_file, line)` items.
struct BaselineFx {
    tmp: PathBuf,
    proj: PathBuf,
}

impl BaselineFx {
    fn new(tag: &str, use_lines: &str) -> Self {
        let tmp = std::env::temp_dir().join(format!("siv_baseline_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let pkg = tmp.join("pkg");
        let proj = tmp.join("project");
        std::fs::create_dir_all(pkg.join("rules")).unwrap();
        std::fs::write(
            pkg.join("siv.ruleset.toml"),
            "[package]\nname = \"base-pkg\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"rules/min.siv\", \"rules/pair.siv\"]\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("metamodel.siv"),
            "metamodel M {\n  entity Item {\n    v: Int\n    g: Int\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("rules/min.siv"),
            "rule base.min(floor: Int = 10) on M {\n  allow baseline\n  summary \"v >= floor\"\n  docs \"d.md\"\n  invariant {\n    for i: Item\n    assert i.v >= floor\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("rules/pair.siv"),
            "rule base.pair on M {\n  allow baseline\n  summary \"within a group v must not increase\"\n  docs \"d.md\"\n  invariant {\n    for a: Item, b: Item\n    when a.g == b.g\n    assert a.v >= b.v\n  }\n}\n",
        )
        .unwrap();
        write_project(&proj, &pkg, "base-pkg", use_lines);
        // `write_project` binds `raw.Item` as `M.Item`; the facts must carry both attributes.
        Self { tmp, proj }
    }

    fn ingest(&self, items: &[(&str, i64, i64, &str, u32)]) {
        let facts = self.tmp.join("facts.jsonl");
        let mut text = String::new();
        for (id, v, g, file, line) in items {
            text.push_str(&format!(
                "{{\"kind\":\"entity\",\"id\":\"{id}\",\"type\":\"raw.Item\",\"attrs\":{{\"v\":{v},\"g\":{g}}},\"source_file\":\"{file}\",\"line\":{line}}}\n"
            ));
        }
        std::fs::write(&facts, text).unwrap();
        let st = Command::new(siv_bin())
            .args([
                "--project",
                self.proj.to_str().unwrap(),
                "ingest",
                facts.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert_eq!(st.code(), Some(0));
    }

    fn siv(&self, args: &[&str]) -> std::process::Output {
        Command::new(siv_bin())
            .args(["--project", self.proj.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap()
    }

    /// `siv baseline ...` / any command, returning (exit code, stdout, stderr).
    fn cmd(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let out = self.siv(args);
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    fn run(&self, extra: &[&str]) -> (Option<i32>, serde_json::Value, String) {
        let mut args = vec!["--format", "json", "run"];
        args.extend_from_slice(extra);
        let (code, stdout, stderr) = self.cmd(&args);
        let report = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("run did not print JSON ({e}): {stdout} / {stderr}"));
        (code, report, stderr)
    }

    fn baseline_path(&self, rule: &str) -> PathBuf {
        self.proj.join("siv/baselines").join(format!("{rule}.json"))
    }

    fn baseline(&self, rule: &str) -> serde_json::Value {
        let text = std::fs::read_to_string(self.baseline_path(rule))
            .unwrap_or_else(|e| panic!("no baseline for {rule}: {e}"));
        serde_json::from_str(&text).unwrap()
    }
}

fn ceiling_fixture(tag: &str) -> BaselineFx {
    let fx = BaselineFx::new(tag, "use base.min");
    std::fs::write(
        fx.tmp.join("pkg/rules/min.siv"),
        r#"rule base.min on M {
            allow baseline when i.v <= baseline.i.v
            summary "Maximum 10"
            docs "d.md"
            invariant { for i: Item assert i.v <= 10 }
        }"#,
    )
    .unwrap();
    fx
}

#[test]
fn explain_reserves_witnesses_for_a_ceiling_overrun_among_recorded_identities() {
    let fx = ceiling_fixture("explain-ceiling");
    std::fs::write(fx.tmp.join("pkg/rules/min.siv"),r#"rule base.min on M {
        allow baseline when i.v <= baseline.i.v
        summary "Calls by owner"
        docs "d.md"
        invariant { for i: Item forbid exists j: Item where (j.g == 0 and (exists k: Item where k.g == j.g)) }
    }"#).unwrap();
    let ids: Vec<_> = (0..32).map(|i| format!("id-{i:02}")).collect();
    let mut items: Vec<_> = ids
        .iter()
        .map(|id| (id.as_str(), 12, 0, "src/a", 1))
        .collect();
    fx.ingest(&items);
    let (code, out, err) = fx.cmd(&["baseline", "freeze"]);
    assert_eq!(code, Some(0), "{out} {err}");
    items[31].1 = 13;
    fx.ingest(&items);
    for hit in [false, true] {
        let (code, r, err) = fx.run(&["--explain"]);
        assert_eq!(code, Some(1), "{err}");
        assert_eq!(r["projection_skipped"], hit);
        let v = verdict_of(&r, "base.min");
        assert_eq!(v["baselined_findings"].as_array().unwrap().len(), 31);
        let f = &v["findings"][0];
        assert_eq!(f["tuple"][0], "id-31");
        assert_eq!(f["evidence"]["baseline"]["frozen"], 12);
        assert!(f["evidence"]["incomplete"].is_null());
        assert_eq!(
            f["evidence"]["quantifiers"][0]["matches"]
                .as_array()
                .unwrap()
                .len(),
            32
        );
    }
}

#[test]
fn frozen_ceiling_measurement_is_a_rule_input_even_when_the_assertion_does_not_change() {
    let fx = ceiling_fixture("ceiling-cache");
    let path = fx.tmp.join("pkg/rules/min.siv");
    let valid = std::fs::read_to_string(&path).unwrap();
    fx.ingest(&[("x", 15, 7, "x.rs", 5)]);
    for (condition, field, expected) in [
        ("", "", 0),
        (" when i.v <= baseline.i.v", "i.v", 15),
        (" when i.g <= baseline.i.g", "i.g", 7),
        ("", "", 0),
    ] {
        std::fs::write(&path, valid.replace(" when i.v <= baseline.i.v", condition)).unwrap();
        for (flags, hit) in [
            (&[][..], false),
            (&["--explain"][..], true),
            (&["--no-cache"][..], false),
        ] {
            let (status, r, e) = fx.run(flags);
            assert_eq!(status, Some(1), "{condition} {r} {e}");
            let v = verdict_of(&r, "base.min");
            assert_eq!(v["backends"][0]["cache_hit"], hit, "{condition} {flags:?}");
            let reading = &v["findings"][0]["evidence"]["baseline"];
            if field.is_empty() {
                assert!(reading.is_null(), "{reading}");
            } else {
                assert_eq!(reading["current"], expected);
                assert_eq!(reading["field"], field);
            }
        }
    }
}

fn assert_frozen(file: &serde_json::Value, field: &str, value: i64) {
    let id = file["entries"][0]["fingerprint"].as_str().unwrap();
    assert_eq!(
        file["frozen"],
        serde_json::json!({"field":field,"values":{(id):value}})
    );
}

#[test]
fn frozen_ceiling_does_not_move_on_an_improvement_an_overrun_or_allow_grow() {
    let fx = ceiling_fixture("ceiling");
    let set_value = |value| fx.ingest(&[("a", value, 0, "src/a", 10)]);
    set_value(15);
    let (code, out, err) = fx.cmd(&["baseline", "freeze"]);
    assert_eq!(code, Some(0), "{out} {err}");
    let first = fx.baseline("base.min");
    assert_frozen(&first, "0.v", 15);
    for (value, code, expected) in [(15, 0, "BASELINED"), (12, 0, "BASELINED"), (16, 1, "FAIL")] {
        set_value(value);
        for flags in [&[][..], &["--no-cache"][..]] {
            let (actual, report, err) = fx.run(flags);
            assert_eq!(actual, Some(code), "{report} {err}");
            let verdict = verdict_of(&report, "base.min");
            assert_eq!(verdict["status"], expected);
            let key = if code == 0 {
                "baselined_findings"
            } else {
                "findings"
            };
            assert_eq!(
                verdict[key][0]["evidence"]["baseline"],
                serde_json::json!({"field":"i.v","current":value,"frozen":15})
            );
            assert_eq!(
                verdict[key][0]["fingerprint"],
                first["entries"][0]["fingerprint"]
            );
            assert_eq!(report["stale_baseline_entries"], 0);
        }
        for args in [
            &["baseline", "prune"][..],
            &["baseline", "freeze", "--allow-grow"][..],
        ] {
            let (code, out, err) = fx.cmd(args);
            assert_eq!(code, Some(0), "{out} {err}");
            assert_eq!(fx.baseline("base.min"), first);
        }
    }
    // The old identity remains above its ceiling, a new one can be recorded.
    fx.ingest(&[("a", 16, 0, "src/a", 12), ("b", 21, 0, "src/b", 3)]);
    assert_eq!(fx.cmd(&["baseline", "freeze", "--allow-grow"]).0, Some(0));
    assert!(
        fx.baseline("base.min")["entries"]
            .as_array()
            .unwrap()
            .contains(&first["entries"][0])
    );
    let (code, report, err) = fx.run(&[]);
    assert_eq!(code, Some(1), "{report} {err}");
    let v = verdict_of(&report, "base.min");
    assert_eq!(v["findings"][0]["entity_id"], "a");
    assert_eq!(v["baselined_findings"][0]["entity_id"], "b");
    set_value(16);
    assert_eq!(fx.cmd(&["baseline", "prune"]).0, Some(0));
    assert_eq!(fx.baseline("base.min"), first);
    set_value(10);
    assert_eq!(fx.cmd(&["baseline", "prune"]).0, Some(0));
    assert!(!fx.baseline_path("base.min").exists());
}

#[test]
fn frozen_ceiling_survives_subject_renames_with_readable_diagnostics() {
    let fx = ceiling_fixture("ceiling-rename");
    let src = fx.tmp.join("pkg/rules/min.siv");
    fx.ingest(&[("a", 15, 0, "src/a", 1)]);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let saved = fx.baseline("base.min");
    assert_eq!(fx.run(&[]).0, Some(0));
    let renamed = std::fs::read_to_string(&src)
        .unwrap()
        .replace("for i:", "for item:")
        .replace("i.v", "item.v");
    std::fs::write(&src, renamed).unwrap();
    for flags in [&[][..], &["--no-cache"][..]] {
        let (code, report, err) = fx.run(flags);
        assert_eq!(code, Some(0), "{report} {err}");
        let verdict = verdict_of(&report, "base.min");
        assert_eq!(verdict["status"], "BASELINED");
        assert_eq!(
            verdict["baselined_findings"][0]["evidence"]["baseline"],
            serde_json::json!({"field":"item.v","current":15,"frozen":15})
        );
    }
    assert_eq!(fx.cmd(&["baseline", "freeze", "--allow-grow"]).0, Some(0));
    assert_eq!(fx.baseline("base.min")["entries"], saved["entries"]);
    fx.ingest(&[("a", 16, 0, "src/a", 1)]);
    assert_eq!(fx.run(&[]).0, Some(1));
}

#[test]
fn baseline_check_distinguishes_reconfiguration_from_growth() {
    let fx = ceiling_fixture("ceiling-reconfigure");
    fx.ingest(&[("a", 15, 0, "src/a", 1)]);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let old = fx.baseline("base.min");
    git(&fx.proj, &["init", "-q", "-b", "main"]);
    git(&fx.proj, &["add", "siv/baselines"]);
    git(&fx.proj, &["commit", "-q", "-m", "record"]);
    let check = ["baseline", "check", "--against", "HEAD"];
    let path = fx.baseline_path("base.min");
    for field in [None, Some("0.g")] {
        let mut updated = old.clone();
        match field {
            None => {
                updated.as_object_mut().unwrap().remove("frozen");
            }
            Some(field) => updated["frozen"]["field"] = field.into(),
        }
        std::fs::write(&path, updated.to_string()).unwrap();
        let (code, out, err) = fx.cmd(&check);
        assert_eq!(code, Some(1), "{out} {err}");
        assert!(out.contains("measurement changed"), "{out}");
        assert!(!out.contains("baselines grew"), "{out}");
        let (code, out, err) = fx.cmd(&[&["--format", "json"][..], &check].concat());
        assert_eq!(code, Some(1), "{out} {err}");
        let data: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(data["grown"][0]["reconfigured"], old["entries"]);
        assert_eq!(data["grown"][0]["added"], serde_json::json!([]));
    }
    // A new baseline with no entries still requires review. Name the file's
    // rule in human output even when there is no finding to print.
    std::fs::write(&path, old.to_string()).unwrap();
    let mut empty = old;
    empty.as_object_mut().unwrap().remove("frozen");
    empty["entries"] = serde_json::json!([]);
    empty["rule"] = "base.pair".into();
    std::fs::write(fx.baseline_path("base.pair"), empty.to_string()).unwrap();
    let (code, out, err) = fx.cmd(&check);
    assert_eq!(code, Some(1), "{out} {err}");
    assert!(out.contains("base.pair (new empty baseline file)"), "{out}");

    let (_, help, _) = fx.cmd(&["baseline", "check", "--help"]);
    assert!(help.contains("measurement"), "{help}");
    assert!(help.contains("frozen"), "{help}");
}

#[test]
fn frozen_ceiling_validates_input_and_rejects_edits_against_a_revision() {
    let fx = ceiling_fixture("ceiling-integrity");
    fx.ingest(&[("a", 15, 0, "src/a", 1)]);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let old = fx.baseline("base.min");
    git(&fx.proj, &["init", "-q", "-b", "main"]);
    git(&fx.proj, &["add", "siv/baselines"]);
    git(&fx.proj, &["commit", "-q", "-m", "record"]);
    let mut edited = old.clone();
    let id = old["entries"][0]["fingerprint"].as_str().unwrap();
    edited["frozen"]["values"][id] = 17.into();
    let path = fx.baseline_path("base.min");
    std::fs::write(&path, edited.to_string()).unwrap();
    let (code, out, err) = fx.cmd(&["baseline", "check", "--against", "HEAD"]);
    assert_eq!(code, Some(3));
    assert!(
        format!("{out} {err}").contains("frozen evidence changed"),
        "{out} {err}"
    );
    // An arbitrary entry annotation cannot change a ceiling or substitute for it.
    edited = old.clone();
    edited["entries"][0]["frozen"] = serde_json::json!({"0.v":99});
    std::fs::write(&path, edited.to_string()).unwrap();
    assert_eq!(
        fx.cmd(&["baseline", "check", "--against", "HEAD"]).0,
        Some(0)
    );
    fx.ingest(&[("a", 16, 0, "src/a", 1)]);
    assert_eq!(fx.run(&[]).0, Some(1));
    for bad in [
        serde_json::json!({"field":"0.g","values":{(id):15}}),
        serde_json::json!({"field":"0.v","values":{(id):15.5}}),
        serde_json::json!({"field":"0.v","values":{}}),
        serde_json::json!({"field":"0.v","values":{"missing":15}}),
        serde_json::json!({"field":"0.v","values":{(id):15,"extra":17}}),
        serde_json::json!({"field":"0.v","values":{(id):15},"unknown":true}),
        serde_json::Value::Null,
    ] {
        edited["frozen"] = bad;
        std::fs::write(&path, edited.to_string()).unwrap();
        let (code, out, err) = fx.run(&[]);
        assert_eq!(code, Some(3), "{edited}: {out} {err}");
    }
    edited.as_object_mut().unwrap().remove("frozen");
    std::fs::write(&path, edited.to_string()).unwrap();
    let (code, out, err) = fx.run(&[]);
    assert_eq!(code, Some(3));
    assert!(
        format!("{out} {err}").contains("one frozen integer"),
        "{out} {err}"
    );
}

#[test]
fn frozen_ceiling_requires_a_single_declared_integer_read() {
    let fx = ceiling_fixture("ceiling-types");
    let path = fx.tmp.join("pkg/rules/min.siv");
    let valid = std::fs::read_to_string(&path).unwrap();
    for invalid in [
        "i.x <= baseline.i.x",
        "i.v <= baseline.i.g",
        "absent.v <= baseline.absent.v",
        "i.v < baseline.i.v",
        "i.v <= 15",
        "i.v <= baseline.i.v allow baseline",
    ] {
        std::fs::write(&path, valid.replace("i.v <= baseline.i.v", invalid)).unwrap();
        let (code, out, err) = fx.cmd(&["run"]);
        assert_eq!(code, Some(3), "{invalid} {out} {err}");
    }
}

#[test]
fn frozen_ceiling_rejects_custom_backends_before_freezing() {
    let fx = ceiling_fixture("ceiling-custom");
    fx.ingest(&[("a", 15, 0, "src/a", 10)]);
    let dir = fx.tmp.join("pkg/backends/alternate");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = dir.join("backend.toml");
    for execution in [
        "kind = \"formal\"\ncommand = [\"unused-checker\"]",
        "kind = \"programmatic\"\nentry = \"unused.wasm\"",
    ] {
        std::fs::write(
            &manifest,
            format!(
                r#"id = "alternate"
rule = "base.min"
regime = "exact_static"
{execution}
"#
            ),
        )
        .unwrap();
        for args in [&["run"][..], &["baseline", "freeze", "--allow-grow"]] {
            let (code, out, err) = fx.cmd(args);
            assert_eq!(code, Some(3), "{out} {err}");
            assert!(
                err.contains("base.min")
                    && err.contains("backend.toml")
                    && err.contains("Remove this backend manifest"),
                "{err}"
            );
            assert!(!fx.baseline_path("base.min").exists());
        }
    }
    std::fs::remove_file(manifest).unwrap();
    let (code, out, err) = fx.cmd(&["baseline", "freeze"]);
    assert_eq!(code, Some(0), "{out} {err}");
    assert_frozen(&fx.baseline("base.min"), "0.v", 15);
}

#[test]
fn frozen_ceiling_tracks_the_specified_tuple_member_and_respects_exceptions() {
    let fx = BaselineFx::new("tuple-ceiling", "use base.pair");
    let path = fx.tmp.join("pkg/rules/pair.siv");
    let src = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        src.replace("allow baseline", "allow baseline when b.v <= baseline.b.v"),
    )
    .unwrap();
    let set_pair = |value| fx.ingest(&[("a", 4, 0, "src/a", 1), ("b", value, 0, "src/b", 1)]);
    set_pair(15);
    let (code, out, err) = fx.cmd(&["baseline", "freeze"]);
    assert_eq!(code, Some(0), "{out} {err}");
    let first = fx.baseline("base.pair");
    let entry = &first["entries"][0];
    assert_frozen(&first, "1.v", 15);
    let measured = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        measured.replace("when b.v <= baseline.b.v", "when a.v <= baseline.a.v"),
    )
    .unwrap();
    let (code, out, err) = fx.run(&[]);
    assert_eq!(code, Some(3), "{out} {err}");
    assert!(format!("{out} {err}").contains("0.v"));
    std::fs::write(&path, measured).unwrap();
    set_pair(16);
    let (code, report, err) = fx.run(&[]);
    assert_eq!(code, Some(1), "{report} {err}");
    let expected = &verdict_of(&report, "base.pair")["findings"][0];
    assert_eq!(expected["evidence"]["baseline"]["current"], 16);
    let exceptions = fx.proj.join("siv/exceptions.siv");
    std::fs::write(
        &exceptions,
        format!(
            r#"exceptions consumer {{
        except by_id on base.pair fingerprint {} because "Override for this pair"
    }}"#,
            entry["fingerprint"]
        ),
    )
    .unwrap();
    let (code, report, err) = fx.run(&[]);
    assert_eq!(code, Some(0), "{report} {err}");
    assert_eq!(report["exempted_violations"], 1);
    assert_eq!(report["baselined_findings"], 0);
    assert_eq!(fx.cmd(&["baseline", "freeze", "--allow-grow"]).0, Some(0));
    assert_eq!(first, fx.baseline("base.pair"));
    std::fs::remove_file(exceptions).unwrap();
    assert_eq!(fx.run(&[]).0, Some(1));
}

#[test]
fn frozen_ceiling_rejects_optional_or_non_integer_fields_even_in_an_empty_model() {
    for (tag, field) in [("optional", "v?: Int"), ("text", "v: String")] {
        let fx = ceiling_fixture(tag);
        std::fs::write(
            fx.tmp.join("pkg/metamodel.siv"),
            format!("metamodel M {{ entity Item {{ {field} g: Int }} }}"),
        )
        .unwrap();
        let path = fx.tmp.join("pkg/rules/min.siv");
        let src = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, src.replace("assert i.v <= 10", "assert i.g <= 10")).unwrap();
        std::fs::remove_file(fx.tmp.join("pkg/rules/pair.siv")).unwrap();
        let manifest = fx.tmp.join("pkg/siv.ruleset.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, text.replace(", \"rules/pair.siv\"", "")).unwrap();
        let (code, out, err) = fx.cmd(&["run"]);
        assert_eq!(code, Some(3), "{tag} {out} {err}");
        assert!(
            format!("{out}{err}").contains("non-optional Int"),
            "{tag} {out} {err}"
        );
    }
}

fn explain_fx(tag: &str, body: &str) -> BaselineFx {
    let fx = BaselineFx::new(tag, "use base.min");
    std::fs::write(
        fx.tmp.join("pkg/rules/min.siv"),
        format!("rule base.min on M {{ summary \"policy\" docs \"d.md\" invariant {{ {body} }} }}"),
    )
    .unwrap();
    fx
}

#[test]
fn explain_reuses_sufficient_decisions_in_both_directions() {
    let fx = BaselineFx::new("explain-reuse", "use base.min\n use base.pair");
    std::fs::write(
        fx.tmp.join("pkg/rules/min.siv"),
        r#"rule base.min on M { summary "limit" docs "d.md"
            invariant { for i: Item forbid exists j: Item where j.v > i.v }
        }"#,
    )
    .unwrap();
    fx.ingest(&[("a", 2, 0, "src/a", 1), ("b", 4, 0, "src/b", 2)]);
    let check = |flags: &[&str], min_hit: bool, pair_hit: bool| {
        let (code, r, e) = fx.run(&[flags, &["--profile"]].concat());
        assert_eq!(code, Some(1), "{r} {e}");
        assert_eq!(r["projection_skipped"], min_hit && pair_hit);
        let v = verdict_of(&r, "base.min");
        let pair = verdict_of(&r, "base.pair");
        assert_eq!(v["backends"][0]["cache_hit"], min_hit);
        assert_eq!(pair["backends"][0]["cache_hit"], pair_hit);
        let rules = r["profile"]["rules"].as_array().unwrap();
        let reason = |name: &str| {
            let row = rules.iter().find(|row| row["rule"] == name).unwrap();
            row["cache_reason"].as_str().unwrap()
        };
        if !min_hit && pair_hit {
            assert_eq!(reason("base.min"), "explanation_unavailable");
            assert_eq!(reason("base.pair"), "reused");
        } else if min_hit && !pair_hit {
            assert_eq!(reason("base.min"), "reused");
            assert_eq!(reason("base.pair"), "key_changed");
        } else if flags.contains(&"--invalidate-cache") {
            assert_eq!(reason("base.min"), "invalidated");
        }
        let finding = &v["findings"][0];
        if flags.contains(&"--explain") {
            assert_eq!(
                finding["evidence"]["quantifiers"][0]["matches"][0]["entity_id"],
                "b"
            );
        } else {
            assert!(finding["evidence"]["quantifiers"].is_null());
        }
        (v["findings"].clone(), pair["findings"].clone())
    };
    let store = || siv_store::FactStore::open_project(&fx.proj).unwrap();
    let raw = || {
        store()
            .connection()
            .query_row("SELECT payload FROM main.verification", [], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .unwrap()
    };
    let plain = check(&[], false, false);
    let ordinary = raw();
    let full = check(&["--explain"], false, true);
    assert_eq!(
        ordinary,
        raw(),
        "an explanation grew or changed the ordinary verification payload"
    );
    assert_eq!(check(&["--explain"], true, true), full);
    assert_eq!(check(&[], true, true), plain);
    assert_eq!(check(&["--explain", "--no-cache"], false, false), full);
    assert_eq!(check(&["--explain"], true, true), full);
    assert_eq!(check(&["--no-cache"], false, false), plain);
    // Refresh an unrelated rule in an ordinary run. The quantified rule's
    // saved explanation survives the rewrite of the primary record.
    let pair = fx.tmp.join("pkg/rules/pair.siv");
    let original = std::fs::read_to_string(&pair).unwrap();
    std::fs::write(&pair, original.replace("within a group", "in one group")).unwrap();
    check(&[], true, false);
    check(&["--explain"], true, true);
    std::fs::write(&pair, original).unwrap();
    assert_eq!(check(&[], true, false), plain);
    assert_eq!(check(&["--explain"], true, true), full);
    // Damage or absence in optional evidence is local to quantified rules.
    // Also simulate an intact record referring to a different raw decision.
    for damage in ["missing", "corrupt", "mismatch"] {
        let db = store();
        let conn = db.connection();
        let changes = match damage {
            "missing" => conn.execute("DELETE FROM main.verification_witnesses", []),
            "corrupt" => conn.execute("UPDATE main.verification_witnesses SET digest='bad'", []),
            _ => {
                let bytes: Vec<u8> = conn
                    .query_row(
                        "SELECT payload FROM main.verification_witnesses",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                let mut data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                data["base.min"]["raw_digest"] = "stale".into();
                let bytes = serde_json::to_vec(&data).unwrap();
                conn.execute(
                    "UPDATE main.verification_witnesses SET digest=?1, payload=?2",
                    (siv_store::sha256_hex(&bytes), bytes),
                )
            }
        };
        assert_eq!(changes.unwrap(), 1);
        drop(db);
        assert_eq!(check(&[], true, true), plain);
        assert_eq!(check(&["--explain"], false, true), full);
        assert_eq!(check(&["--explain"], true, true), full);
        assert_eq!(raw(), ordinary);
    }
    assert_eq!(check(&["--invalidate-cache"], false, false), plain);
    assert_eq!(check(&["--explain"], false, true), full);
    assert_eq!(check(&["--explain"], true, true), full);
    // Neither a pass nor a rule without quantifiers needs a witness query.
    fx.ingest(&[("a", 2, 0, "src/a", 1)]);
    assert_eq!(fx.run(&[]).0, Some(0));
    let (code, r, e) = fx.run(&["--explain"]);
    assert_eq!(code, Some(0), "{r} {e}");
    assert_eq!(r["projection_skipped"], true);
}

#[test]
fn explain_keeps_sorted_nested_matches_attached_to_their_outer_subject() {
    let fx = explain_fx(
        "nested-evidence",
        "for i: Item when i.g == 0 forbid exists j: Item where (j.v > i.v and (exists k: Item where k.v > j.v))",
    );
    fx.ingest(&[
        ("z", 11, 9, "src/a", 1),
        ("root's-id", 9, 0, "src/a", 2),
        ("a", 10, 7, "src/a", 3),
        ("b", 12, 8, "src/a", 4),
    ]);
    let (code, report, err) = fx.run(&[]);
    assert_eq!(code, Some(1), "{err} {report}");
    let plain = verdict_of(&report, "base.min");
    assert_eq!(plain["entities_evaluated"], 1);
    assert!(plain["findings"][0].get("evidence").is_none());

    let (code, report, err) = fx.run(&["--explain"]);
    assert_eq!(code, Some(1), "{err} {report}");
    let mut v = verdict_of(&report, "base.min").clone();
    let evidence = v["findings"][0]
        .as_object_mut()
        .unwrap()
        .remove("evidence")
        .unwrap();
    assert_eq!(&v, plain, "evidence must not affect identity or counts");
    assert!(evidence.get("incomplete").is_none());
    let q = &evidence["quantifiers"][0];
    assert_eq!(q["quantifier"], "exists");
    assert_eq!(q["variable"], "j");
    let matches = q["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0]["entity_id"], "a");
    assert_eq!(matches[0]["values"], serde_json::json!({"v": 10}));
    assert_eq!(
        matches[0]["nested"][0]["matches"],
        serde_json::json!([
            {"entity_id": "b", "values": {"v": 12}},
            {"entity_id": "z", "values": {"v": 11}}
        ])
    );
    assert_eq!(matches[1]["entity_id"], "z");
    assert_eq!(
        matches[1]["nested"][0]["matches"],
        serde_json::json!([
            {"entity_id": "b", "values": {"v": 12}}
        ])
    );
    let (code, human, err) = fx.cmd(&["run", "--explain"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        human.contains("witnesses for j") && human.contains("\"b\" v=12"),
        "{human}"
    );
}

#[test]
fn explain_bounds_nested_human_and_sarif_witnesses_but_keeps_json_complete() {
    let fx = explain_fx(
        "nested-budget",
        "for i: Item when i.g == 0 forbid exists j: Item where (j.v > i.v and (exists k: Item where k.v > j.v))",
    );
    let ids: Vec<_> = (0..20).map(|i| format!("item-{i:02}")).collect();
    let items: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i as i64, i as i64, "src/a", 1))
        .collect();
    fx.ingest(&items);
    let (code, json, err) = fx.run(&["--explain"]);
    assert_eq!(code, Some(1), "{err}");
    let matches =
        verdict_of(&json, "base.min")["findings"][0]["evidence"]["quantifiers"][0]["matches"]
            .as_array()
            .unwrap();
    assert_eq!(matches.len(), 18);
    assert_eq!(
        matches[0]["nested"][0]["matches"][17]["entity_id"],
        "item-19"
    );
    for format in ["human", "sarif"] {
        let (code, text, err) = fx.cmd(&["--format", format, "run", "--explain"]);
        assert_eq!(code, Some(1), "{err}");
        let message = if format == "sarif" {
            serde_json::from_str::<serde_json::Value>(&text).unwrap()["runs"][0]["results"][0]["message"]["text"].as_str().unwrap().to_owned()
        } else {
            text
        };
        assert!(message.contains("7 more (see --format json)"), "{message}");
        assert!(message.contains("17 more (see --format json)"), "{message}");
        assert!(!message.contains("item-19"), "{message}");
    }
}

#[test]
fn explain_limits_nested_collection_across_findings_without_affecting_the_verdict() {
    let fx = explain_fx(
        "rule-budget",
        "for i: Item forbid exists j: Item where (j.g == 0 and (exists k: Item where k.g == j.g))",
    );
    let ids: Vec<_> = (0..32).map(|i| format!("id-{i:02}")).collect();
    let items: Vec<_> = ids
        .iter()
        .map(|id| (id.as_str(), 1, 0, "src/a", 1))
        .collect();
    fx.ingest(&items);
    let (code, plain, err) = fx.run(&[]);
    assert_eq!(code, Some(1), "{err}");
    let (code, full, err) = fx.run(&["--explain"]);
    assert_eq!(code, Some(1), "{err}");
    let findings = verdict_of(&full, "base.min")["findings"]
        .as_array()
        .unwrap();
    let ordinary = verdict_of(&plain, "base.min")["findings"]
        .as_array()
        .unwrap();
    assert_eq!(findings.len(), 32);
    assert_eq!(ordinary.len(), findings.len());
    let mut total = 0;
    for (f, original) in findings.iter().zip(ordinary) {
        assert_eq!(f["fingerprint"], original["fingerprint"]);
        if let Some(matches) = f["evidence"]["quantifiers"][0]["matches"].as_array() {
            total += matches.len();
            for m in matches {
                total += m["nested"][0]["matches"].as_array().map_or(0, Vec::len);
            }
        }
    }
    assert_eq!(total, 16_384);
    assert!(findings[0]["evidence"]["incomplete"].is_null());
    for f in &findings[15..] {
        assert!(
            f["evidence"]["incomplete"]
                .as_str()
                .unwrap()
                .contains("witness limit 16384")
        );
    }

    let (code, replay, err) = fx.run(&["--explain"]);
    assert_eq!(code, Some(1), "{err}");
    assert_eq!(replay["projection_skipped"], true);
    assert_eq!(
        verdict_of(&replay, "base.min")["findings"],
        verdict_of(&full, "base.min")["findings"]
    );
    // The last item would be skipped in tuple order. Earlier items are
    // already exempt, so collect the blocking finding's witnesses first.
    let entries: Vec<_> = findings[..31]
        .iter()
        .enumerate()
        .map(|(n, f)| {
            format!(
                "except legacy_{n} on base.min fingerprint {} because \"Old use\"",
                f["fingerprint"]
            )
        })
        .collect();
    std::fs::write(
        fx.proj.join("siv/exceptions.siv"),
        format!("exceptions consumer {{\n{}\n}}", entries.join("\n")),
    )
    .unwrap();
    let (code, filtered, err) = fx.run(&["--explain"]);
    assert_eq!(code, Some(1), "{err}");
    assert_eq!(filtered["projection_skipped"], false);
    assert_eq!(fx.run(&["--explain"]).1["projection_skipped"], true);
    let blocking = verdict_of(&filtered, "base.min")["findings"]
        .as_array()
        .unwrap();
    assert_eq!(blocking.len(), 1);
    assert_eq!(blocking[0]["fingerprint"], ordinary[31]["fingerprint"]);
    assert!(blocking[0]["evidence"]["incomplete"].is_null());
    assert_eq!(
        blocking[0]["evidence"]["quantifiers"][0]["matches"]
            .as_array()
            .unwrap()
            .len(),
        32
    );
}

#[test]
fn explain_reports_overflow_but_does_not_turn_a_conclusive_violation_into_an_error() {
    let fx = explain_fx(
        "partial-evidence",
        "for i: Item when i.g == 0 forbid exists j: Item where j.v + 1 > i.v + 1",
    );
    fx.ingest(&[
        ("root", 9, 0, "src/a", 1),
        ("a", 10, 1, "src/a", 2),
        ("bad", i64::MAX, 2, "src/a", 3),
        ("z", 11, 3, "src/a", 4),
    ]);
    let (normal, plain, err) = fx.run(&[]);
    assert_eq!(normal, Some(1), "{err} {plain}");
    let (code, report, err) = fx.run(&["--explain"]);
    assert_eq!(code, normal, "{err} {report}");
    let mut v = verdict_of(&report, "base.min").clone();
    let evidence = v["findings"][0]
        .as_object_mut()
        .unwrap()
        .remove("evidence")
        .unwrap();
    assert_eq!(&v, verdict_of(&plain, "base.min"));
    assert!(
        evidence["incomplete"]
            .as_str()
            .unwrap()
            .contains("overflow")
    );
    assert_eq!(
        evidence["quantifiers"][0]["matches"],
        serde_json::json!([
            {"entity_id": "a", "values": {"v": 10}},
            {"entity_id": "z", "values": {"v": 11}}
        ])
    );
    let (code, replay, err) = fx.run(&["--explain"]);
    assert_eq!(code, Some(1), "{err}");
    assert_eq!(replay["projection_skipped"], true);
    assert_eq!(
        verdict_of(&replay, "base.min")["findings"],
        verdict_of(&report, "base.min")["findings"]
    );
    let (code, text, err) = fx.cmd(&["--format", "sarif", "run", "--explain"]);
    assert_eq!(code, normal, "{err}");
    let log: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(
        log["runs"][0]["results"][0]["message"]["text"]
            .as_str()
            .unwrap()
            .contains("incomplete evidence: integer overflow")
    );
    fx.ingest(&[("root", 9, 0, "src/a", 1), ("bad", i64::MAX, 2, "src/a", 3)]);
    for args in [&[][..], &["--explain"][..]] {
        let (code, report, err) = fx.run(args);
        assert_eq!(code, Some(3), "{err} {report}");
    }
}

#[test]
fn explain_distinguishes_an_empty_witness_set_from_universal_counterexamples() {
    for (tag, body, kind, ids) in [
        (
            "none",
            "assert exists j: Item where j.v > 50",
            "exists",
            vec![],
        ),
        (
            "all",
            "assert forall j: Item where j.v < 5",
            "forall",
            vec!["hi"],
        ),
        (
            "branch",
            "forbid ((exists j: Item where j.v > 8) or (exists x: Item where x.v > 20))",
            "exists",
            vec!["hi"],
        ),
    ] {
        let fx = explain_fx(tag, body);
        fx.ingest(&[("hi", 10, 1, "a", 1), ("lo", 1, 2, "a", 2)]);
        let (code, report, err) = fx.run(&["--explain"]);
        assert_eq!(code, Some(1), "{tag} {err} {report}");
        let q = &verdict_of(&report, "base.min")["findings"][0]["evidence"]["quantifiers"];
        assert_eq!(q.as_array().unwrap().len(), 1);
        assert_eq!(q[0]["quantifier"], kind);
        let got: Vec<_> = q[0]["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["entity_id"].as_str().unwrap())
            .collect();
        assert_eq!(got, ids);
    }
}

#[test]
fn global_evidence_reaches_json_human_and_sarif_without_becoming_identity() {
    let fx = BaselineFx::new("global-evidence", "use base.min\n use base.pair");
    let mm = "entity Item { v: Int g: Int } relation Item.calls(Item)";
    std::fs::write(
        fx.tmp.join("pkg/metamodel.siv"),
        format!("metamodel M {{ {mm} }}"),
    )
    .unwrap();
    std::fs::write(
        fx.proj.join("siv/ingest/manual.siv"),
        format!("metamodel raw {{ {mm} }}"),
    )
    .unwrap();
    std::fs::write(fx.proj.join("siv/binder.siv"), "binder consumer {\n bind items: raw.Item as M.Item\n bind relation raw.Item.calls as M.Item.calls\n}").unwrap();
    for (name, expr) in [
        ("min", "sum(i.v for i: Item) <= 40"),
        ("pair", "acyclic(calls)"),
    ] {
        std::fs::write(
            fx.tmp.join(format!("pkg/rules/{name}.siv")),
            format!("rule base.{name} on M {{\n summary \"check {name}\"\n docs \"d.md\"\n invariant {{ assert {expr} }}\n}}")
        ).unwrap();
    }
    let facts = fx.tmp.join("facts.jsonl");
    let mut fingerprints = Vec::new();
    for v in [42, 43] {
        std::fs::write(&facts, r#"{"kind":"entity","id":"a","type":"raw.Item","attrs":{"v":VALUE,"g":0},"source_file":"src/a.sql","line":12}
{"kind":"relation","name":"raw.Item.calls","from":"a","to":"a","source_file":"src/a.sql","line":15}
"#.replace("VALUE", &v.to_string())).unwrap();
        let (code, _, err) = fx.cmd(&["ingest", facts.to_str().unwrap()]);
        assert_eq!(code, Some(0), "{err}");
        let (code, report, err) = fx.run(&["--static"]);
        assert_eq!(code, Some(1), "{err} {report}");
        let cmp = &verdict_of(&report, "base.min")["findings"][0];
        assert_eq!(cmp["evidence"]["comparison"]["left"], v);
        fingerprints.push(cmp["fingerprint"].clone());
        let cycle = &verdict_of(&report, "base.pair")["findings"][0];
        assert_eq!(
            cycle["evidence"]["cycles"][0]["nodes"],
            serde_json::json!(["a", "a"])
        );
        assert_eq!(cycle["line"], 12);
        assert_eq!(cycle["entity_id"], "__system__");
        assert!(cycle.get("tuple").is_none());
    }
    assert!(fingerprints[0].as_str().unwrap().starts_with("sha256:"));
    assert_eq!(fingerprints[0], fingerprints[1]);
    let (code, text, err) = fx.cmd(&["run", "--static"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(text.contains("observed 43 <= 40, expected true"), "{text}");
    let (code, explained, err) = fx.run(&["--static", "--explain"]);
    assert_eq!(code, Some(1), "{err}");
    let q = &verdict_of(&explained, "base.pair")["findings"][0]["evidence"]["quantifiers"][0];
    assert_eq!(q["variable"], "acyclic(M.Item.calls)");
    assert_eq!(q["matches"][0]["entity_id"], "a");
    let (code, text, err) = fx.cmd(&["run", "--static", "--explain"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(
        text.contains("counterexamples for acyclic(M.Item.calls)"),
        "{text}"
    );
    assert!(!text.contains("__acyclic_x"), "{text}");
    let (code, out, err) = fx.cmd(&["--format", "sarif", "run", "--static"]);
    assert_eq!(code, Some(1), "{err}");
    let log: serde_json::Value = serde_json::from_str(&out).unwrap();
    let cycle = log["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["ruleId"] == "base.pair")
        .unwrap();
    let loc = &cycle["locations"][0]["physicalLocation"];
    assert_eq!(loc["artifactLocation"]["uri"], "src/a.sql");
    assert_eq!(loc["region"]["startLine"], 12);
}

impl Drop for BaselineFx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp);
    }
}

fn status_of(report: &serde_json::Value, rule: &str) -> String {
    verdict_of(report, rule)["status"]
        .as_str()
        .unwrap()
        .to_string()
}

fn len_of(v: &serde_json::Value, key: &str) -> usize {
    v.get(key).and_then(|x| x.as_array()).map_or(0, Vec::len)
}

#[test]
fn baseline_bulk_freeze_selects_only_rules_with_permission_even_with_growth() {
    let fx = BaselineFx::new("eligible", "use base.min(floor: 10)\n use base.pair");
    let pair = fx.tmp.join("pkg/rules/pair.siv");
    let denied = std::fs::read_to_string(&pair)
        .unwrap()
        .replace("allow baseline", "");
    std::fs::write(pair, denied).unwrap();
    fx.ingest(&[("a", 1, 0, "a.sql", 1), ("b", 2, 0, "b.sql", 2)]);
    let (code, out, err) = fx.cmd(&["--format", "json", "baseline", "freeze", "--allow-grow"]);
    assert_eq!(code, Some(0), "{out} {err}");
    let plan: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(len_of(&plan, "rules"), 1);
    assert_eq!(plan["rules"][0]["rule"], "base.min");
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(1), "{report}");
    assert_eq!(status_of(&report, "base.min"), "BASELINED");
    assert_eq!(status_of(&report, "base.pair"), "FAIL");
    for cmd in ["freeze", "prune"] {
        let (code, _, err) = fx.cmd(&["baseline", cmd, "--rule", "base.pair"]);
        assert_eq!(code, Some(3), "{err}");
        assert!(
            err.contains("base.pair") && err.contains("allow baseline"),
            "{err}"
        );
    }
    assert!(!fx.baseline_path("base.pair").exists());
}

#[test]
fn baseline_prune_does_not_mislabel_inconclusive_eligible_rules() {
    let fx = BaselineFx::new("prune-without-evidence", "use base.min");
    std::fs::write(
        fx.tmp.join("pkg/rules/min.siv"),
        r#"opaque rule base.min on M {
  allow baseline
  summary "v >= 10"
  reason "checked by a separate program"
  docs "d.md"
}"#,
    )
    .unwrap();
    fx.ingest(&[("a", 10, 0, "a.sql", 1)]);
    let (code, out, err) = fx.cmd(&["baseline", "prune"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("no baseline changes"), "{out}");
    assert!(!out.contains("no eligible rules"), "{out}");
    assert!(!fx.baseline_path("base.min").exists());
}

#[test]
fn baseline_permission_revocation_blocks_existing_debt_until_explicit_removal() {
    let fx = BaselineFx::new("revoke", "use base.min(floor: 10)");
    fx.ingest(&[("a", 1, 0, "a.sql", 1)]);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let path = fx.baseline_path("base.min");
    let before = std::fs::read(&path).unwrap();
    let rule = fx.tmp.join("pkg/rules/min.siv");
    let revoked = std::fs::read_to_string(&rule)
        .unwrap()
        .replace("allow baseline", "");
    std::fs::write(rule, revoked).unwrap();
    for cmd in [
        &["run", "--static", "--allow-stale"][..],
        &["baseline", "freeze", "--allow-grow"],
        &["baseline", "prune"],
    ] {
        let (code, _, err) = fx.cmd(cmd);
        assert_eq!(code, Some(3), "{cmd:?} {err}");
        assert!(
            err.contains("siv/baselines/base.min.json") && err.contains("allow baseline"),
            "{err}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    std::fs::remove_file(&path).unwrap();
    assert_eq!(fx.run(&["--static"]).0, Some(1));
    fx.ingest(&[("a", 10, 0, "a.sql", 1)]);
    assert_eq!(fx.run(&["--static"]).0, Some(0));
    let (code, out, _) = fx.cmd(&["baseline", "freeze"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("no eligible rules"), "{out}");
    assert_eq!(
        fx.cmd(&["baseline", "freeze", "--rule", "base.min"]).0,
        Some(3)
    );
    assert!(!path.exists());
}

#[test]
fn baseline_freeze_then_run_reports_baselined_and_a_new_violation_fails() {
    let fx = BaselineFx::new("freeze", "use base.min(floor: 10)");
    fx.ingest(&[
        ("item:a", 1, 0, "db/a.sql", 3),
        ("item:b", 2, 0, "db/b.sql", 7),
        ("item:c", 50, 0, "db/c.sql", 1),
    ]);

    // No baseline yet: two violations block the run.
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(1), "{report}");
    assert_eq!(report["schema_version"], 3);
    assert_eq!(report["status"], "completed");
    assert_eq!(report["build"]["version"], env!("CARGO_PKG_VERSION"));
    let fps: Vec<String> = verdict_of(&report, "base.min")["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["fingerprint"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(fps.len(), 2);
    assert!(
        fps.iter()
            .all(|f| f.starts_with("sha256:") && f.len() == 7 + 64)
    );

    // Freeze records both; the file is deterministic (sorted, schema_version 2, informational hint).
    let (code, stdout, stderr) = fx.cmd(&["baseline", "freeze", "--jobs", "1"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("base.min: created (2 entries)"), "{stdout}");
    let file = fx.baseline("base.min");
    assert_eq!(file["schema_version"], 2);
    assert_eq!(file["rule"], "base.min");
    assert!(file["params_hash"].as_str().unwrap().starts_with("sha256:"));
    let entries = file["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    let listed: Vec<&str> = entries
        .iter()
        .map(|e| e["fingerprint"].as_str().unwrap())
        .collect();
    let mut sorted = listed.clone();
    sorted.sort();
    assert_eq!(listed, sorted, "entries are sorted by fingerprint");
    let hints: Vec<&str> = entries
        .iter()
        .map(|e| e["source_hint"].as_str().unwrap())
        .collect();
    assert!(
        hints.contains(&"db/a.sql:3") && hints.contains(&"db/b.sql:7"),
        "{hints:?}"
    );
    // base.pair has no violations: no file.
    assert!(!fx.baseline_path("base.pair").exists());
    // Freezing again changes nothing, byte for byte.
    let before = std::fs::read(fx.baseline_path("base.min")).unwrap();
    let (code, stdout, _) = fx.cmd(&["baseline", "freeze"]);
    assert_eq!(code, Some(0));
    assert!(
        stdout.contains("base.min: unchanged (2 entries)"),
        "{stdout}"
    );
    assert_eq!(std::fs::read(fx.baseline_path("base.min")).unwrap(), before);
    assert!(
        std::fs::read_dir(fx.proj.join("siv/baselines"))
            .unwrap()
            .all(|e| { e.unwrap().file_name().to_string_lossy().ends_with(".json") }),
        "no temp file is left behind"
    );

    // The run now passes: BASELINED, non-blocking, violations still visible.
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(status_of(&report, "base.min"), "BASELINED");
    assert_eq!(report["baselined"], 1);
    assert_eq!(report["baselined_findings"], 2);
    assert_eq!(report["failed"], 0);
    let v = verdict_of(&report, "base.min");
    assert_eq!(len_of(v, "findings"), 0);
    assert_eq!(len_of(v, "baselined_findings"), 2);
    let (code, stdout, _) = fx.cmd(&["run"]);
    assert_eq!(code, Some(0));
    assert!(stdout.contains("[BASELINED] base.min"), "{stdout}");
    assert!(stdout.contains("~ baselined: db/a.sql:3"), "{stdout}");

    // A new violation is a blocking FAIL; the old ones stay baselined.
    fx.ingest(&[
        ("item:a", 1, 0, "db/a.sql", 3),
        ("item:b", 2, 0, "db/b.sql", 7),
        ("item:c", 50, 0, "db/c.sql", 1),
        ("item:d", 3, 0, "db/d.sql", 9),
    ]);
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(1), "{report}");
    let v = verdict_of(&report, "base.min");
    assert_eq!(v["status"], "FAIL");
    assert_eq!(len_of(v, "findings"), 1);
    assert_eq!(v["findings"][0]["entity_id"], "item:d");
    assert_eq!(len_of(v, "baselined_findings"), 2);
}

#[test]
fn baseline_fixed_violation_is_stale_until_pruned_and_allow_stale_opts_out() {
    let fx = BaselineFx::new("stale", "use base.min(floor: 10)");
    fx.ingest(&[("item:a", 1, 0, "a.sql", 1), ("item:b", 2, 0, "b.sql", 1)]);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));

    // item:a is fixed (v = 99): its entry is stale and fails the run, naming the remedy.
    fx.ingest(&[("item:a", 99, 0, "a.sql", 1), ("item:b", 2, 0, "b.sql", 1)]);
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(1), "{report}");
    let v = verdict_of(&report, "base.min");
    assert_eq!(v["status"], "FAIL");
    assert_eq!(len_of(v, "stale_baseline_entries"), 1);
    assert_eq!(v["stale_baseline_entries"][0]["tuple"][0], "item:a");
    assert_eq!(len_of(v, "findings"), 0);
    assert_eq!(len_of(v, "baselined_findings"), 1);
    assert_eq!(report["stale_baseline_entries"], 1);
    let (code, stdout, _) = fx.cmd(&["run"]);
    assert_eq!(code, Some(1));
    assert!(stdout.contains("siv baseline prune"), "{stdout}");

    // `--allow-stale` opts out; the stale entry stays listed.
    let (code, report, _) = fx.run(&["--static", "--allow-stale"]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(status_of(&report, "base.min"), "BASELINED");
    assert_eq!(report["stale_baseline_entries"], 1);

    // Prune only removes: the remaining entry is untouched, nothing is added.
    let (code, stdout, _) = fx.cmd(&["baseline", "prune", "--jobs", "2"]);
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        stdout.contains("base.min: updated (+0 -1, 1 kept)"),
        "{stdout}"
    );
    assert_eq!(
        fx.baseline("base.min")["entries"].as_array().unwrap().len(),
        1
    );
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(status_of(&report, "base.min"), "BASELINED");
    assert_eq!(report["stale_baseline_entries"], 0);

    // Fix the last one and prune again: the empty baseline file is deleted, the rule PASSes.
    fx.ingest(&[("item:a", 99, 0, "a.sql", 1), ("item:b", 98, 0, "b.sql", 1)]);
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(
        code,
        Some(1),
        "a rule that PASSes with stale entries fails: {report}"
    );
    assert_eq!(verdict_of(&report, "base.min")["status"], "FAIL");
    let (code, stdout, _) = fx.cmd(&["baseline", "prune", "--rule", "base.min"]);
    assert_eq!(code, Some(0));
    assert!(
        stdout.contains("base.min: deleted (-1 entries)"),
        "{stdout}"
    );
    assert!(!fx.baseline_path("base.min").exists());
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(0));
    assert_eq!(status_of(&report, "base.min"), "PASS");
}

#[test]
fn baseline_freeze_refuses_to_grow_an_existing_baseline_without_allow_grow() {
    let fx = BaselineFx::new("grow", "use base.min(floor: 10)");
    fx.ingest(&[("item:a", 1, 0, "a.sql", 1)]);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let before = std::fs::read(fx.baseline_path("base.min")).unwrap();

    fx.ingest(&[("item:a", 1, 0, "a.sql", 1), ("item:z", 2, 0, "z.sql", 4)]);
    let (code, stdout, stderr) = fx.cmd(&["baseline", "freeze"]);
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(stderr.contains("--allow-grow"), "{stderr}");
    assert!(
        stderr.contains("base.min") && stderr.contains("item:z") && stderr.contains("z.sql:4"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read(fx.baseline_path("base.min")).unwrap(),
        before,
        "nothing was written"
    );

    let (code, stdout, stderr) = fx.cmd(&["baseline", "freeze", "--allow-grow"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("base.min: updated (+1 -0, 1 kept)"),
        "{stdout}"
    );
    assert_eq!(
        fx.baseline("base.min")["entries"].as_array().unwrap().len(),
        2
    );
    assert_eq!(fx.run(&["--static"]).0, Some(0));

    // An unknown rule is an error, not a silent no-op.
    let (code, _, stderr) = fx.cmd(&["baseline", "freeze", "--rule", "no.such"]);
    assert_eq!(code, Some(3));
    assert!(stderr.contains("unknown rule 'no.such'"), "{stderr}");
}

#[test]
fn baseline_line_shift_and_file_move_keep_the_fingerprint() {
    let fx = BaselineFx::new("shift", "use base.min(floor: 10)");
    fx.ingest(&[("item:a", 1, 0, "old/a.sql", 3)]);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let fp = fx.baseline("base.min")["entries"][0]["fingerprint"].clone();

    // Same entity id, new file and line: still the same baselined violation, nothing stale.
    fx.ingest(&[("item:a", 1, 0, "moved/renamed/a.sql", 120)]);
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(0), "{report}");
    let v = verdict_of(&report, "base.min");
    assert_eq!(v["status"], "BASELINED");
    assert_eq!(v["baselined_findings"][0]["fingerprint"], fp);
    assert_eq!(
        v["baselined_findings"][0]["source_file"],
        "moved/renamed/a.sql"
    );
    assert_eq!(len_of(v, "stale_baseline_entries"), 0);
}

#[test]
fn baseline_fingerprints_the_full_tuple_of_a_multi_variable_rule() {
    let fx = BaselineFx::new("tuple", "use base.pair");
    // Within group 1, values 1 < 2 < 3: the violating tuples (a, b) are (i1,i2), (i1,i3), (i2,i3).
    fx.ingest(&[
        ("i1", 1, 1, "t.sql", 1),
        ("i2", 2, 1, "t.sql", 2),
        ("i3", 3, 1, "t.sql", 3),
    ]);
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(1), "{report}");
    let v = verdict_of(&report, "base.pair");
    let findings = v["findings"].as_array().unwrap();
    assert_eq!(
        findings.len(),
        3,
        "one finding per violating tuple, not per first entity"
    );
    let tuples: Vec<Vec<&str>> = findings
        .iter()
        .map(|f| {
            f["tuple"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap())
                .collect()
        })
        .collect();
    assert_eq!(
        tuples,
        vec![vec!["i1", "i2"], vec!["i1", "i3"], vec!["i2", "i3"]]
    );
    assert!(findings.iter().all(|f| f["entity_id"] == f["tuple"][0]));
    let distinct: std::collections::BTreeSet<&str> = findings
        .iter()
        .map(|f| f["fingerprint"].as_str().unwrap())
        .collect();
    assert_eq!(
        distinct.len(),
        3,
        "tuples sharing a first entity have distinct fingerprints"
    );

    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let file = fx.baseline("base.pair");
    let recorded: Vec<Vec<&str>> = file["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            e["tuple"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap())
                .collect()
        })
        .collect();
    assert_eq!(recorded.len(), 3);
    assert!(recorded.iter().all(|t| t.len() == 2));
    assert_eq!(fx.run(&["--static"]).0, Some(0));

    // A new violating tuple that shares its FIRST entity with baselined ones is still new.
    fx.ingest(&[
        ("i1", 1, 1, "t.sql", 1),
        ("i2", 2, 1, "t.sql", 2),
        ("i3", 3, 1, "t.sql", 3),
        ("i4", 4, 1, "t.sql", 4),
    ]);
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(1), "{report}");
    let v = verdict_of(&report, "base.pair");
    let new_tuples: Vec<String> = v["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["tuple"].to_string())
        .collect();
    assert_eq!(
        new_tuples,
        vec![r#"["i1","i4"]"#, r#"["i2","i4"]"#, r#"["i3","i4"]"#]
    );
    assert_eq!(len_of(v, "baselined_findings"), 3);
}

#[test]
fn active_exceptions_preserve_old_debt_without_freezing_new_matches() {
    let fx = BaselineFx::new("exception", "use base.min(floor: 10)");
    let debt = [("item:a", 1, 0, "a.sql", 1), ("item:b", 2, 1, "b.sql", 1)];
    fx.ingest(&debt);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let path = fx.baseline_path("base.min");
    let before = std::fs::read(&path).unwrap();
    let exceptions = fx.proj.join("siv/exceptions.siv");
    std::fs::write(
        &exceptions,
        r#"exceptions consumer {
  except base.min for items when g == 0 because "Legacy group"
}"#,
    )
    .unwrap();
    // The predicate now also covers a new violation that must never enter the file.
    fx.ingest(&[debt[0], debt[1], ("item:c", 3, 0, "c.sql", 1)]);
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(0), "{report}");
    let v = verdict_of(&report, "base.min");
    assert_eq!(len_of(v, "baselined_findings"), 1);
    assert_eq!(v["baselined_findings"][0]["entity_id"], "item:b");
    assert_eq!(len_of(v, "stale_baseline_entries"), 0);
    assert_eq!(report["exempted_violations"], 2);
    assert_eq!(report["exception_usage"][0]["matched_violations"], 2);
    for args in [
        &["baseline", "prune"][..],
        &["baseline", "freeze"],
        &["baseline", "freeze", "--allow-grow"],
    ] {
        assert_eq!(fx.cmd(args).0, Some(0));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    std::fs::remove_file(exceptions).unwrap();
    let (code, report, _) = fx.run(&[]);
    assert_eq!(code, Some(1), "{report}");
    let v = verdict_of(&report, "base.min");
    assert_eq!(len_of(v, "baselined_findings"), 2);
    assert_eq!(len_of(v, "findings"), 1);
    assert_eq!(v["findings"][0]["entity_id"], "item:c");
}

#[test]
fn exception_where_resolves_the_binding_and_when_narrows_its_subjects() {
    let fx = BaselineFx::new("exception_scope", "use base.min(floor: 10)");
    std::fs::write(
        fx.proj.join("siv/binder.siv"),
        "binder consumer { bind raw.Item where g == 0 as M.Item }",
    )
    .unwrap();
    let path = fx.proj.join("siv/exceptions.siv");
    let declaration = r#"exceptions consumer {
  except base.min for raw.Item where g == 0 when v == 1 because "Legacy"
}"#;
    std::fs::write(&path, declaration).unwrap();
    fx.ingest(&[
        ("legacy", 1, 0, "a.sql", 1),
        ("new", 2, 0, "a.sql", 2),
        ("outside", 1, 1, "a.sql", 3),
    ]);
    let (code, report, _) = fx.run(&[]);
    assert_eq!(code, Some(1), "{report}");
    assert_eq!(report["exception_usage"][0]["line"], 2);
    assert_eq!(report["exempted_violations"], 1);
    assert_eq!(
        report["exempted_findings"][0]["finding"]["entity_id"],
        "legacy"
    );
    let verdict = verdict_of(&report, "base.min");
    assert_eq!(len_of(verdict, "findings"), 1);
    assert_eq!(verdict["findings"][0]["entity_id"], "new");

    std::fs::write(path, declaration.replace("g == 0", "g == 1")).unwrap();
    let (code, report, _) = fx.run(&[]);
    assert_eq!(code, Some(3), "{report}");
    assert_eq!(report["status"], "aborted");
}

#[test]
fn inactive_exceptions_warn_statically_and_are_not_stale_until_evaluated() {
    let fx = BaselineFx::new("usage_inactive", "use base.pair");
    std::fs::write(
        fx.proj.join("siv/exceptions.siv"),
        r#"exceptions consumer {
  except historical on base.min for items when v < 0 and v >= 0 because "Legacy"
  except known on base.min fingerprint "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" because "Old"
}"#,
    )
    .unwrap();
    fx.ingest(&[("a", 12, 0, "a.sql", 1)]);
    let (code, report, _) = fx.run(&[]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(len_of(&report, "undetermined_exception_rules"), 0);
    assert_eq!(len_of(&report, "exception_usage"), 2);
    assert_eq!(report["exception_usage"][0]["inactive"], true);
    assert_eq!(report["exception_usage"][1]["inactive"], true);
    assert_eq!(report["exception_usage"][1]["kind"], "fingerprint");
    assert_eq!(report["exception_usage"][0]["line"], 2);
    assert!(fx.cmd(&["run"]).1.contains("rule inactive"));
    assert!(
        fx.cmd(&["--format", "sarif", "run"])
            .1
            .contains("inactive_exception")
    );
    let out = fx.siv(&["--format", "json", "check"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let check: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(check["exceptions_checked"], 2);
    let inactive: Vec<_> = check["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["kind"] == "inactive_exception")
        .collect();
    assert_eq!(inactive.len(), 2);
    assert_eq!(fx.cmd(&["check", "--strict"]).0, Some(1));
    assert_eq!(report["exception_usage"][0]["conclusive"], false);
    assert_eq!(len_of(&report, "stale_exceptions"), 0);

    std::fs::write(
        fx.proj.join("siv/ruleset.siv"),
        "ruleset consumer { use base.min(floor: 10) }",
    )
    .unwrap();
    let (code, report, _) = fx.run(&[]);
    assert_eq!(code, Some(1), "{report}");
    assert_eq!(report["exception_usage"][0]["conclusive"], true);
    assert_eq!(report["stale_exceptions"][0]["name"], "historical");
}

#[test]
fn coverage_after_predicate_exceptions_is_distinct_from_empty_input() {
    let fx = BaselineFx::new("remaining", "use base.min\n  use base.pair");
    let path = fx.proj.join("siv/exceptions.siv");
    std::fs::write(
        &path,
        r#"exceptions consumer {
  except old on base.min for items when g == 0 because "Existing item"
}"#,
    )
    .unwrap();
    fx.ingest(&[("a", 1, 0, "a.sql", 1)]);
    for args in [&["run", "--no-cache"][..], &["run"][..], &["run"][..]] {
        let (code, human, _) = fx.cmd(args);
        assert_eq!(code, Some(0), "{human}");
        assert!(
            human.contains(
                "[PASS] base.min (L2: declarative_exact, 0 entities after predicate exceptions)"
            ),
            "{human}"
        );
        assert!(human.contains("[EXEMPTED] base.min"), "{human}");
        assert!(
            human.contains("[PASS] base.pair (L2: declarative_exact, 1 tuple)"),
            "{human}"
        );
        assert!(!human.contains("0 entities evaluated"), "{human}");
    }
    let (code, json, _) = fx.run(&[]);
    assert_eq!(code, Some(0));
    assert_eq!(verdict_of(&json, "base.min")["entities_evaluated"], 0);
    assert_eq!(json["exempted_violations"], 1);
    fx.ingest(&[("a", 1, 0, "a.sql", 1), ("b", 12, 1, "b.sql", 2)]);
    let (code, human, _) = fx.cmd(&["run"]);
    assert_eq!(code, Some(0), "{human}");
    assert!(
        human.contains("1 entity after predicate exceptions"),
        "{human}"
    );
    let fp = siv_runner::fingerprint("base.min", &["a"]);
    std::fs::write(
        &path,
        format!(
            r#"exceptions consumer {{
  except one on base.min fingerprint "{fp}" because "Individual item"
}}"#
        ),
    )
    .unwrap();
    let (code, human, _) = fx.cmd(&["run"]);
    assert_eq!(code, Some(0), "{human}");
    assert!(
        human.contains("[PASS] base.min (L2: declarative_exact, 2 entities)"),
        "{human}"
    );
    assert!(human.contains("[EXEMPTED] base.min"), "{human}");
    assert!(!human.contains("after predicate exceptions"), "{human}");
}

#[test]
fn overlapping_exceptions_report_coverage_by_identity_and_origin() {
    let fx = BaselineFx::new("usage", "use base.min(floor: 10)");
    let fp = siv_runner::fingerprint("base.min", &["a"]);
    std::fs::write(
        fx.proj.join("siv/exceptions.siv"),
        format!(
            r#"exceptions consumer {{
  except by_id on base.min fingerprint "{fp}" because "Specific item"
  except by_group on base.min for items when g == 0 because "Whole group"
}}"#
        ),
    )
    .unwrap();
    fx.ingest(&[("a", 1, 0, "a.sql", 1)]);
    let (code, report, _) = fx.run(&[]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["exempted_violations"], 1);
    assert_eq!(
        report["exempted_findings"][0]["exceptions"],
        serde_json::json!(["by_group", "by_id"])
    );
    assert_eq!(fx.cmd(&["baseline", "freeze", "--allow-grow"]).0, Some(0));
    assert!(!fx.baseline_path("base.min").exists());

    // Changed measurement and location preserve the identity. New group members match the predicate.
    fx.ingest(&[("a", 7, 0, "moved.sql", 12), ("b", 4, 0, "b.sql", 1)]);
    let (code, report, _) = fx.run(&[]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["exempted_violations"], 2);
    assert_eq!(
        report["exception_usage"],
        serde_json::json!([
            {"name":"by_group", "rule":"base.min", "kind":"predicate", "source_file":"siv/exceptions.siv", "line":3, "matched_violations":2, "conclusive":true},
            {"name":"by_id", "rule":"base.min", "kind":"fingerprint", "source_file":"siv/exceptions.siv", "line":2, "matched_violations":1, "conclusive":true}
        ])
    );
    let (code, human, _) = fx.cmd(&["run"]);
    assert_eq!(code, Some(0));
    assert!(human.contains("2 distinct exempted violations"), "{human}");
    assert!(
        human.contains("0 entities after predicate exceptions"),
        "{human}"
    );
    assert!(
        human.contains("by_group on base.min (predicate, siv/exceptions.siv:3): 2 matched"),
        "{human}"
    );
    assert!(
        human.contains("by_id on base.min (fingerprint, siv/exceptions.siv:2): 1 matched"),
        "{human}"
    );

    // The exact exception still matches, but the predicate is now unused.
    fx.ingest(&[("a", 9, 1, "moved.sql", 12)]);
    let (code, report, _) = fx.run(&[]);
    assert_eq!(code, Some(1), "{report}");
    assert_eq!(report["exempted_violations"], 1);
    assert_eq!(report["exception_usage"][0]["matched_violations"], 0);
    assert_eq!(report["stale_exceptions"][0]["name"], "by_group");
}

#[test]
fn committed_baseline_must_be_removed_before_a_rule_becomes_temporal() {
    let fx = BaselineFx::new("temporal_switch", "use base.min(floor: 10)");
    fx.ingest(&[("item:a", 1, 0, "db/a.sql", 3)]);
    assert_eq!(
        fx.cmd(&["baseline", "freeze", "--rule", "base.min"]).0,
        Some(0)
    );
    let before = fx.baseline("base.min");
    std::fs::write(
        fx.tmp.join("pkg/rules/min.siv"),
        r#"
        temporal rule base.min(floor: Int = 10) on M {
            summary "Preserve the minimum"
            docs "d.md"
            invariant { for i: Item when exists(previous.i) assert i.v >= floor }
        }
    "#,
    )
    .unwrap();
    let (code, out, err) = fx.cmd(&["--format", "json", "run"]);
    assert_eq!(code, Some(3), "{out} {err}");
    let failure: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(failure["phase"], "project_loading", "{failure}");
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .contains("temporal rule 'base.min' cannot use baselines"),
        "{failure}"
    );
    assert!(failure.get("verdicts").is_none());
    assert_eq!(fx.baseline("base.min"), before);
}

#[test]
fn baseline_invalid_or_unknown_schema_files_are_exit_3_and_inconclusive_rules_are_not_judged() {
    let fx = BaselineFx::new("invalid", "use base.min(floor: 10)");
    fx.ingest(&[("item:a", 1, 0, "a.sql", 1)]);
    let dir = fx.proj.join("siv/baselines");
    std::fs::create_dir_all(&dir).unwrap();

    std::fs::write(dir.join("base.min.json"), "{ not json").unwrap();
    let (code, stdout, stderr) = fx.cmd(&["run"]);
    assert_eq!(code, Some(3), "{stdout}{stderr}");
    assert!(
        stderr.contains("base.min.json") && stderr.contains("not valid JSON"),
        "{stderr}"
    );

    std::fs::write(
        dir.join("base.min.json"),
        r#"{"schema_version":7,"rule":"base.min","params_hash":"sha256:x","entries":[]}"#,
    )
    .unwrap();
    let (code, _, stderr) = fx.cmd(&["run"]);
    assert_eq!(code, Some(3));
    assert!(stderr.contains("unsupported schema_version 7"), "{stderr}");
    // The baseline commands never paper over a broken file either.
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(3));
    assert_eq!(fx.cmd(&["baseline", "prune"]).0, Some(3));
    std::fs::remove_file(dir.join("base.min.json")).unwrap();

    // A rule that is in ERROR (data-quality: `v` is absent in the source) never makes entries stale.
    let original = [("item:a", 1, 0, "a.sql", 1), ("item:b", 2, 0, "b.sql", 1)];
    fx.ingest(&original);
    std::fs::write(
        fx.proj.join("siv/exceptions.siv"),
        r#"exceptions consumer {
            except base.min for items when v == 2 because "Legacy"
        }"#,
    )
    .unwrap();
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let frozen = std::fs::read(fx.baseline_path("base.min")).unwrap();
    std::fs::create_dir_all(fx.proj.join("siv/ingest")).unwrap();
    std::fs::write(
        fx.proj.join("siv/ingest/manual.siv"),
        "metamodel raw { entity Item { v?: Int g: Int } }",
    )
    .unwrap();
    let facts = fx.tmp.join("facts.jsonl");
    std::fs::write(
        &facts,
        "{\"kind\":\"entity\",\"id\":\"item:a\",\"type\":\"raw.Item\",\"attrs\":{\"g\":0},\"source_file\":\"a.sql\",\"line\":1}\n",
    )
    .unwrap();
    assert_eq!(fx.cmd(&["ingest", facts.to_str().unwrap()]).0, Some(0));
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(3), "{report}");
    let v = verdict_of(&report, "base.min");
    assert_eq!(v["status"], "ERROR");
    assert_eq!(
        len_of(v, "stale_baseline_entries"),
        0,
        "an ERROR rule is not judged for staleness"
    );
    assert_eq!(len_of(&report, "stale_exceptions"), 0);
    assert_eq!(report["exception_usage"][0]["conclusive"], false);
    assert_eq!(report["exception_usage"][0]["matched_violations"], 0);
    assert_eq!(
        report["undetermined_exception_rules"],
        serde_json::json!(["base.min"])
    );
    assert!(
        fx.cmd(&["run"])
            .1
            .contains("Exception usage undetermined for base.min")
    );
    assert!(
        fx.cmd(&["--format", "sarif", "run"])
            .1
            .contains("undetermined_exception_usage")
    );
    // Neither can it be frozen or pruned.
    let (code, _, stderr) = fx.cmd(&["baseline", "freeze"]);
    assert_eq!(code, Some(3));
    assert!(
        stderr.contains("base.min") && stderr.contains("not a conclusive PASS/FAIL"),
        "{stderr}"
    );
    assert_eq!(fx.cmd(&["baseline", "prune"]).0, Some(3));
    assert_eq!(std::fs::read(fx.baseline_path("base.min")).unwrap(), frozen);
    // The same witness and exempted finding reappear after repairing the input.
    fx.ingest(&original);
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(status_of(&report, "base.min"), "BASELINED");
    assert_eq!(len_of(&report, "exempted_findings"), 1);
    assert_eq!(len_of(&report, "undetermined_exception_rules"), 0);
    assert_eq!(fx.cmd(&["baseline", "prune"]).0, Some(0));
    assert_eq!(std::fs::read(fx.baseline_path("base.min")).unwrap(), frozen);

    // A conclusive run can now establish the exception is unused.
    fx.ingest(&[original[0]]);
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(1), "{report}");
    assert_eq!(len_of(&report, "stale_exceptions"), 1);
    assert_eq!(len_of(&report, "undetermined_exception_rules"), 0);
}

#[test]
fn inactive_rule_cannot_retire_debt_or_allow_partial_updates() {
    let fx = BaselineFx::new("inactive", "use base.min(floor: 10)\n  use base.pair");
    let rules = fx.proj.join("siv/ruleset.siv");
    let active = std::fs::read(&rules).unwrap();
    let original = [("item:a", 1, 0, "a.sql", 1), ("item:b", 2, 0, "b.sql", 1)];
    fx.ingest(&original);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let min = fx.baseline_path("base.min");
    let pair = fx.baseline_path("base.pair");
    let frozen_min = std::fs::read(&min).unwrap();
    let frozen_pair = std::fs::read(&pair).unwrap();

    // Both min violations are resolved. The second rule is missing, not fixed.
    fx.ingest(&[("item:a", 11, 0, "a.sql", 1), ("item:b", 12, 0, "b.sql", 1)]);
    std::fs::write(&rules, "ruleset consumer { use base.min(floor: 10) }").unwrap();
    for args in [
        &["baseline", "freeze", "--allow-grow"][..],
        &["baseline", "prune"],
        &["baseline", "freeze", "--rule", "base.pair"],
        &["baseline", "prune", "--rule", "base.pair"],
    ] {
        let (code, out, err) = fx.cmd(args);
        assert_eq!(code, Some(3), "{args:?} {out}{err}");
        assert!(err.contains("base.pair: rule is inactive"), "{err}");
        assert_eq!(std::fs::read(&min).unwrap(), frozen_min);
        assert_eq!(std::fs::read(&pair).unwrap(), frozen_pair);
    }

    // Explicitly selecting an independent, conclusive rule remains safe.
    assert_eq!(
        fx.cmd(&["baseline", "prune", "--rule", "base.min"]).0,
        Some(0)
    );
    assert!(!min.exists());
    std::fs::write(&rules, active).unwrap();
    let (code, report, _) = fx.run(&["--static"]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(status_of(&report, "base.pair"), "BASELINED");
    assert_eq!(std::fs::read(&pair).unwrap(), frozen_pair);
}

#[test]
fn baseline_changed_rule_params_preserve_fingerprints_warn_and_flag_new_violations() {
    let fx = BaselineFx::new("params", "use base.min(floor: 10)");
    fx.ingest(&[("item:a", 1, 0, "a.sql", 1), ("item:b", 15, 0, "b.sql", 1)]);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    assert_eq!(fx.run(&["--static"]).0, Some(0));

    // Tightening `floor` from 10 -> 20 keeps `item:a` BASELINED (same `(rule, tuple)` fingerprint),
    // warns about header `params_hash` mismatch, and flags newly violating `item:b` as FAIL!
    std::fs::write(
        fx.proj.join("siv/ruleset.siv"),
        "ruleset consumer {\n  use base.min(floor: 20)\n}\n",
    )
    .unwrap();
    let (code, report, stderr) = fx.run(&["--static"]);
    assert_eq!(code, Some(1), "{report}");
    let v = verdict_of(&report, "base.min");
    assert_eq!(len_of(v, "baselined_findings"), 1);
    assert_eq!(len_of(v, "findings"), 1);
    assert_eq!(v["findings"][0]["entity_id"], "item:b");
    assert_eq!(len_of(v, "stale_baseline_entries"), 0);
    assert!(stderr.contains("params_hash"), "{stderr}");

    // Relaxing `floor` back to 5 leaves `item:a` BASELINED (0 new findings) and `prune` refreshes
    // the header `params_hash` without needing `--allow-grow`!
    std::fs::write(
        fx.proj.join("siv/ruleset.siv"),
        "ruleset consumer {\n  use base.min(floor: 5)\n}\n",
    )
    .unwrap();
    let (code, report, stderr) = fx.run(&["--static"]);
    assert_eq!(code, Some(0), "{report}");
    assert!(stderr.contains("params_hash"), "{stderr}");
    let (code, stdout, _) = fx.cmd(&["baseline", "prune"]);
    assert_eq!(code, Some(0), "{stdout}");
    let (code, report, stderr) = fx.run(&["--static"]);
    assert_eq!(code, Some(0), "{report}");
    assert!(
        !stderr.contains("params_hash"),
        "prune should refresh header params_hash: {stderr}"
    );
}

#[test]
fn baseline_legacy_v1_from_main_reads_migrates_and_checks_against_without_accepting_new_debt() {
    let fx = BaselineFx::new("legacy_v1", "use base.min(floor: 10)");
    let repo = fx.tmp.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let app = repo.join("app");
    std::fs::rename(&fx.proj, &app).unwrap();
    let siv = |args: &[&str]| {
        let out = Command::new(siv_bin())
            .args(["--project", app.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let ingest = |items: &[(&str, i64, &str, usize)]| {
        let facts = fx.tmp.join("facts.jsonl");
        let text: String = items
            .iter()
            .enumerate()
            .map(|(i, (id, v, file, line))| {
                format!(
                    "{{\"kind\":\"entity\",\"id\":\"{id}\",\"type\":\"raw.Item\",\
                     \"attrs\":{{\"v\":{v},\"g\":{i}}},\"source_file\":\"{file}\",\"line\":{line}}}\n"
                )
            })
            .collect();
        std::fs::write(&facts, text).unwrap();
        let (code, _, stderr) = siv(&["ingest", facts.to_str().unwrap()]);
        assert_eq!(code, Some(0), "{stderr}");
    };

    // Write a genuine `main` schema_version=1 baseline using legacy v1 fingerprints (with params_hash).
    let ph = siv_runner::params_hash(&std::collections::BTreeMap::from([(
        "floor".to_string(),
        serde_json::json!(10),
    )]));
    let fp_a = siv_runner::fingerprint_v1("base.min", &ph, &["item:a"]);
    let fp_b = siv_runner::fingerprint_v1("base.min", &ph, &["item:b"]);
    let mut entries = vec![
        serde_json::json!({"fingerprint": fp_a, "tuple": ["item:a"], "source_hint": "db/a.sql:3"}),
        serde_json::json!({"fingerprint": fp_b, "tuple": ["item:b"], "source_hint": "db/b.sql:7"}),
    ];
    entries.sort_by(|a, b| a["fingerprint"].as_str().cmp(&b["fingerprint"].as_str()));
    let v1_doc = serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1,
        "rule": "base.min",
        "params_hash": ph,
        "entries": entries,
    }))
    .unwrap()
        + "\n";
    let bdir = app.join("siv/baselines");
    std::fs::create_dir_all(&bdir).unwrap();
    let bpath = bdir.join("base.min.json");
    std::fs::write(&bpath, &v1_doc).unwrap();

    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "main v1 baseline"]);

    // 1. Reading the genuine v1 baseline works: both pre-existing violations are BASELINED (exit 0),
    // with a migration warning.
    ingest(&[("item:a", 1, "db/a.sql", 3), ("item:b", 2, "db/b.sql", 7)]);
    let (code, stdout, stderr) = siv(&["--format", "json", "run", "--static"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(verdict_of(&report, "base.min")["status"], "BASELINED");
    assert_eq!(
        len_of(verdict_of(&report, "base.min"), "baselined_findings"),
        2
    );
    assert!(stderr.contains("legacy schema_version 1"), "{stderr}");
    // `baseline check --against main` passes on the untouched v1 file.
    let (code, stdout, stderr) = siv(&["baseline", "check", "--against", "main"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");

    // 2. Adding a new violation fails `siv run` AND is refused by `baseline freeze` without --allow-grow.
    ingest(&[
        ("item:a", 1, "db/a.sql", 3),
        ("item:b", 2, "db/b.sql", 7),
        ("item:new", 3, "db/c.sql", 9),
    ]);
    let (code, stdout, _) = siv(&["--format", "json", "run", "--static"]);
    assert_eq!(code, Some(1), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        len_of(verdict_of(&report, "base.min"), "baselined_findings"),
        2
    );
    assert_eq!(len_of(verdict_of(&report, "base.min"), "findings"), 1);
    assert_eq!(
        verdict_of(&report, "base.min")["findings"][0]["entity_id"],
        "item:new"
    );

    let (code, _, stderr) = siv(&["baseline", "freeze"]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("--allow-grow"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(&bpath).unwrap(),
        v1_doc,
        "refused freeze leaves file intact"
    );

    // 3. `baseline prune` (while `item:b` is fixed and `item:new` is present) upgrades v1 -> v2,
    // preserves `item:a` + its `source_hint`, drops `item:b`, and NEVER adds `item:new`.
    ingest(&[("item:a", 1, "db/a.sql", 3), ("item:new", 3, "db/c.sql", 9)]);
    let (code, stdout, stderr) = siv(&["baseline", "prune"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let migrated: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&bpath).unwrap()).unwrap();
    assert_eq!(migrated["schema_version"], 2);
    assert_eq!(migrated["entries"].as_array().unwrap().len(), 1);
    assert_eq!(
        migrated["entries"][0]["tuple"],
        serde_json::json!(["item:a"])
    );
    assert_eq!(migrated["entries"][0]["source_hint"], "db/a.sql:3");
    assert_eq!(
        migrated["entries"][0]["fingerprint"],
        siv_runner::fingerprint("base.min", &["item:a"])
    );

    // 4. `check --against main` (v1 in git ref vs migrated v2 in working tree) passes with 0 growth!
    let (code, stdout, stderr) = siv(&["baseline", "check", "--against", "main"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");

    // 5. Freezing with `--allow-grow` adds `item:new` to v2, and `check --against main` catches it!
    let (code, stdout, stderr) = siv(&["baseline", "freeze", "--allow-grow"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let (code, stdout, stderr) = siv(&["baseline", "check", "--against", "main"]);
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(stdout.contains("item:new"), "{stdout}");

    // 6. A tampered legacy v1 file (e.g. edited tuple) STILL fails closed with exit 3.
    let tampered = v1_doc.replace("\"item:a\"", "\"item:tampered\"");
    std::fs::write(&bpath, tampered).unwrap();
    let (code, _, stderr) = siv(&["run", "--static"]);
    assert_eq!(code, Some(3), "{stderr}");
    assert!(stderr.contains("does not match its tuple"), "{stderr}");
}

#[test]
fn baseline_interim_ed71b9b_v1_preserves_extra_metadata_and_freeze_is_all_or_nothing() {
    let fx = BaselineFx::new("ed71b9b_v1", "use base.min(floor: 10)\n  use base.pair");
    let repo = fx.tmp.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let app = repo.join("app");
    std::fs::rename(&fx.proj, &app).unwrap();
    let siv = |args: &[&str]| {
        let out = Command::new(siv_bin())
            .args(["--project", app.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let ingest = |items: &[(&str, i64, i64, &str, usize)]| {
        let facts = fx.tmp.join("facts.jsonl");
        let text: String = items
            .iter()
            .map(|(id, v, g, file, line)| {
                format!(
                    "{{\"kind\":\"entity\",\"id\":\"{id}\",\"type\":\"raw.Item\",\
                     \"attrs\":{{\"v\":{v},\"g\":{g}}},\"source_file\":\"{file}\",\"line\":{line}}}\n"
                )
            })
            .collect();
        std::fs::write(&facts, text).unwrap();
        let (code, _, stderr) = siv(&["ingest", facts.to_str().unwrap()]);
        assert_eq!(code, Some(0), "{stderr}");
    };

    // Genuine interim `ed71b9b` schema_version=1 file (unparameterized `"v1\0..."` preimage)
    // carrying extra per-entry metadata (`owner`, `reason`).
    let ph = siv_runner::params_hash(&std::collections::BTreeMap::from([(
        "floor".to_string(),
        serde_json::json!(10),
    )]));
    let fp_a = siv_runner::fingerprint_v1_unparameterized("base.min", &["item:a"]);
    let ed_doc = serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1,
        "rule": "base.min",
        "params_hash": ph,
        "entries": [{
            "fingerprint": fp_a,
            "tuple": ["item:a"],
            "source_hint": "db/a.sql:3",
            "owner": "payments",
            "reason": "waived legacy row"
        }],
    }))
    .unwrap()
        + "\n";
    let bdir = app.join("siv/baselines");
    std::fs::create_dir_all(&bdir).unwrap();
    let bmin = bdir.join("base.min.json");
    std::fs::write(&bmin, &ed_doc).unwrap();

    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "ed71b9b v1 baseline"]);

    // 1. `run` and `check --against main` accept the genuine ed71b9b v1 file.
    ingest(&[("item:a", 1, 0, "db/a.sql", 3)]);
    let (code, stdout, stderr) = siv(&["--format", "json", "run", "--static"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(verdict_of(&report, "base.min")["status"], "BASELINED");
    assert_eq!(siv(&["baseline", "check", "--against", "main"]).0, Some(0));

    // 2. Multi-file failure: obstruct `base.pair.json` with a directory while both `base.min`
    //    (migration v1 -> v2) and `base.pair` (new baseline) would be written. `freeze` must fail
    //    and leave `base.min.json` byte-for-byte intact (no partial write).
    ingest(&[
        ("item:a", 1, 7, "db/a.sql", 3),
        ("item:x", 20, 7, "db/x.sql", 4),
    ]);
    let bpair_dir = bdir.join("base.pair.json");
    std::fs::create_dir_all(&bpair_dir).unwrap();
    let (code, _, stderr) = siv(&["baseline", "freeze"]);
    assert_eq!(code, Some(3), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(&bmin).unwrap(),
        ed_doc,
        "failed multi-file freeze must not partially migrate base.min.json"
    );
    std::fs::remove_dir(&bpair_dir).unwrap();

    // 3. Clean migration with `prune --rule base.min`: upgrades v1 -> v2, preserves `source_hint`,
    //    `owner`, and `reason`, and `check --against main` reports zero growth.
    let (code, stdout, stderr) = siv(&["baseline", "prune", "--rule", "base.min"]);
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let migrated: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&bmin).unwrap()).unwrap();
    assert_eq!(migrated["schema_version"], 2);
    assert_eq!(migrated["entries"][0]["source_hint"], "db/a.sql:3");
    assert_eq!(migrated["entries"][0]["owner"], "payments");
    assert_eq!(migrated["entries"][0]["reason"], "waived legacy row");
    assert_eq!(siv(&["baseline", "check", "--against", "main"]).0, Some(0));
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git is required for the baseline check tests");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn baseline_check_against_a_git_ref_fails_on_growth_and_passes_on_removal() {
    let fx = BaselineFx::new("check", "use base.min(floor: 10)\n  use base.pair");
    // The siv project lives in a sub-directory of the repository.
    let repo = fx.tmp.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let app = repo.join("app");
    std::fs::rename(&fx.proj, &app).unwrap();
    let siv = |args: &[&str]| {
        let out = Command::new(siv_bin())
            .args(["--project", app.to_str().unwrap()])
            .args(args)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let ingest = |items: &[(&str, i64)]| {
        let facts = fx.tmp.join("facts.jsonl");
        // Every item gets its own group so `base.pair` stays quiet.
        let text: String = items
            .iter()
            .enumerate()
            .map(|(g, (id, v))| {
                format!("{{\"kind\":\"entity\",\"id\":\"{id}\",\"type\":\"raw.Item\",\"attrs\":{{\"v\":{v},\"g\":{g}}},\"source_file\":\"x.sql\",\"line\":1}}\n")
            })
            .collect();
        std::fs::write(&facts, text).unwrap();
        assert_eq!(siv(&["ingest", facts.to_str().unwrap()]).0, Some(0));
    };

    ingest(&[("item:a", 1), ("item:b", 2)]);
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".siv/\n").unwrap();
    assert_eq!(siv(&["baseline", "freeze"]).0, Some(0));
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "baseline"]);

    // Unchanged working tree: ok.
    let (code, stdout, _) = siv(&["baseline", "check", "--against", "HEAD"]);
    assert_eq!(code, Some(0), "{stdout}");
    assert!(stdout.contains("did not grow"), "{stdout}");

    // Growth fails and says what grew.
    ingest(&[("item:a", 1), ("item:b", 2), ("item:c", 3)]);
    assert_eq!(siv(&["baseline", "freeze", "--allow-grow"]).0, Some(0));
    let (code, stdout, _) = siv(&["baseline", "check", "--against", "HEAD"]);
    assert_eq!(code, Some(1), "{stdout}");
    assert!(
        stdout.contains("base.min") && stdout.contains("item:c"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("item:a"),
        "only the added entries are listed: {stdout}"
    );
    let (code, json, _) = siv(&["--format", "json", "baseline", "check", "--against", "HEAD"]);
    assert_eq!(code, Some(1));
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["grown"][0]["rule"], "base.min");
    assert_eq!(parsed["grown"][0]["added"].as_array().unwrap().len(), 1);

    // A new baseline file is growth too: freeze `base.pair` on a violating dataset.
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "grow"]);
    let facts = fx.tmp.join("facts.jsonl");
    std::fs::write(
        &facts,
        "{\"kind\":\"entity\",\"id\":\"p1\",\"type\":\"raw.Item\",\"attrs\":{\"v\":20,\"g\":9},\"source_file\":\"x.sql\",\"line\":1}\n{\"kind\":\"entity\",\"id\":\"p2\",\"type\":\"raw.Item\",\"attrs\":{\"v\":30,\"g\":9},\"source_file\":\"x.sql\",\"line\":2}\n",
    )
    .unwrap();
    assert_eq!(siv(&["ingest", facts.to_str().unwrap()]).0, Some(0));
    assert_eq!(
        siv(&["baseline", "freeze", "--rule", "base.pair"]).0,
        Some(0)
    );
    let (code, stdout, _) = siv(&["baseline", "check", "--against", "HEAD"]);
    assert_eq!(code, Some(1), "{stdout}");
    assert!(
        stdout.contains("base.pair") && stdout.contains("new baseline file"),
        "{stdout}"
    );

    // Removal (pruning an entry, deleting a file) is always fine.
    std::fs::remove_file(app.join("siv/baselines/base.pair.json")).unwrap();
    ingest(&[("item:a", 1)]);
    assert_eq!(siv(&["baseline", "prune"]).0, Some(0));
    assert_eq!(
        fx.baseline_in(&app, "base.min")["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (code, stdout, _) = siv(&["baseline", "check", "--against", "HEAD"]);
    assert_eq!(code, Some(0), "{stdout}");
    let (code, stdout, _) = siv(&["baseline", "check", "--against", "HEAD~1"]);
    assert_eq!(code, Some(0), "shrinking vs the first commit: {stdout}");

    // An unknown ref is a tooling error.
    let (code, _, stderr) = siv(&["baseline", "check", "--against", "no-such-ref"]);
    assert_eq!(code, Some(3));
    assert!(stderr.contains("no-such-ref"), "{stderr}");
}

impl BaselineFx {
    fn baseline_in(&self, proj: &std::path::Path, rule: &str) -> serde_json::Value {
        serde_json::from_str(
            &std::fs::read_to_string(proj.join("siv/baselines").join(format!("{rule}.json")))
                .unwrap(),
        )
        .unwrap()
    }
}

#[test]
fn baseline_custom_backend_findings_are_fingerprinted_by_entity_id_and_deduplicated() {
    let tmp = std::env::temp_dir().join(format!("siv_baseline_custom_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    let backend = pkg.join("backends/min-checker");
    std::fs::create_dir_all(&backend).unwrap();
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"min-pkg\"\nversion = \"0.1.0\"\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = [\"min.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("metamodel.siv"),
        "metamodel M { entity Item { v: Int } }",
    )
    .unwrap();
    std::fs::write(
        pkg.join("min.siv"),
        r#"opaque rule check.min on M { allow baseline summary "Minimum" reason "external" docs "d" }"#,
    )
    .unwrap();
    std::fs::write(
        backend.join("backend.toml"),
        backend_toml("min-checker", "check.min") + "cacheable = true\n",
    )
    .unwrap();
    std::fs::write(backend.join("check.py"), MIN_CHECKER_PY).unwrap();
    write_project(&proj, &pkg, "min-pkg", "use check.min");
    ingest_item(&proj, &tmp, 1);

    // Two opaque backends identify the same violation by entity ID.
    let sibling = pkg.join("backends/other");
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::write(
        sibling.join("backend.toml"),
        backend_toml("other", "check.min"),
    )
    .unwrap();
    std::fs::write(sibling.join("check.py"), MIN_CHECKER_PY).unwrap();
    std::fs::write(proj.join("siv/runtime.toml"),"[backends.'min-pkg/min-checker']\ntrusted=true\n[backends.'min-pkg/other']\ntrusted=true\n").unwrap();
    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(1), "{report}");
    let v = verdict_of(&report, "check.min");
    assert_eq!(v["findings"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["findings"][0]["entity_id"], "item:1");
    assert_eq!(v["backends"].as_array().unwrap().len(), 2);

    // The same current exception must apply to both live and reused raw evidence.
    let exceptions = proj.join("siv/exceptions.siv");
    let fp = v["findings"][0]["fingerprint"].as_str().unwrap();
    std::fs::write(&exceptions,format!(
        r#"exceptions consumer {{ except by_id on check.min fingerprint "{fp}" because "Legacy" }}"#
    )).unwrap();
    let (code, report, _) = run_json_extra(&proj, &["--profile"]);
    assert_eq!(code, Some(0), "{report}");
    assert_eq!(report["exempted_violations"], 1);
    let profile = &report["profile"]["rules"][0];
    assert_eq!(profile["cache_hit"], false);
    assert_eq!(profile["cache_reason"], "backend_not_cacheable");
    let v = verdict_of(&report, "check.min");
    for b in v["backends"].as_array().unwrap() {
        assert_eq!(b["cache_hit"], b["backend_id"] == "min-checker", "{v}");
    }
    std::fs::remove_file(exceptions).unwrap();

    let freeze = Command::new(siv_bin())
        .args(["--project", proj.to_str().unwrap(), "baseline", "freeze"])
        .output()
        .unwrap();
    assert_eq!(
        freeze.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&freeze.stderr)
    );
    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(0), "{report}");
    let v = verdict_of(&report, "check.min");
    assert_eq!(v["status"], "BASELINED");
    assert_eq!(report["projection_skipped"], false);
    for b in v["backends"].as_array().unwrap() {
        assert_eq!(b["cache_hit"], b["backend_id"] == "min-checker", "{v}");
    }
    assert_eq!(v["baselined_findings"].as_array().unwrap().len(), 1);

    // A custom Back-end that starts to crash must not be hidden by the other backend’s baselined FAIL.
    std::fs::write(backend.join("check.py"), "import sys; sys.exit(1)").unwrap();
    let (code, report, _) = run_json(&proj);
    assert_eq!(code, Some(3), "{report}");
    let v = verdict_of(&report, "check.min");
    assert_eq!(v["status"], "ERROR");
    assert_eq!(v["baselined_findings"].as_array().unwrap().len(), 1);
    assert!(
        v.get("stale_baseline_entries").is_none(),
        "an ERROR rule is not judged for staleness"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn cli_baseline_migrate_is_pure_idempotent_and_preserves_partially_baselined_projects() {
    let tmp = std::env::temp_dir().join(format!("siv_cli_migrate_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("project");
    std::fs::create_dir_all(pkg.join("rules")).unwrap();
    std::fs::create_dir_all(proj.join("siv/baselines")).unwrap();

    // Two active rules; both have violations in the ingested facts, but ONLY `base.min` is
    // baselined (in M-v1 format), plus a second committed N-v1 baseline `base.other_legacy`.
    std::fs::write(
        pkg.join("siv.ruleset.toml"),
        "[package]\nname = \"base-pkg\"\nversion = \"0.1.0\"\n[ruleset]\nmetamodel = \"m.siv\"\nrules = [\"rules/r.siv\"]\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("m.siv"),
        "metamodel M { entity Item { v: Int } }\n",
    )
    .unwrap();
    std::fs::write(
        pkg.join("rules/r.siv"),
        "rule base.min(floor: Int = 10) on M {\n  allow baseline\n  summary \"min\"\n  docs \"d.md\"\n  invariant { for i: Item assert i.v >= floor }\n}\n\
         rule base.unbaselined on M {\n  summary \"unbaselined\"\n  docs \"d.md\"\n  invariant { for i: Item assert i.v >= 100 }\n}\n",
    )
    .unwrap();
    write_project(
        &proj,
        &pkg,
        "base-pkg",
        "use base.min(floor: 20)\n  use base.unbaselined",
    );
    ingest_item(&proj, &tmp, 1);

    // Historical M-v1 baseline recorded with a DIFFERENT floor parameter (floor=10) and N-v1 baseline
    // for a non-active rule `base.other_legacy` — both must be preserved verbatim in `migrate`.
    let ph_old_floor = siv_runner::params_hash(&std::collections::BTreeMap::from([(
        "floor".to_string(),
        serde_json::json!(10),
    )]));
    let ph_empty = siv_runner::params_hash(&std::collections::BTreeMap::new());
    let fp_m = siv_runner::fingerprint_v1("base.min", &ph_old_floor, &["item:1"]);
    let fp_n = siv_runner::fingerprint_v1_unparameterized("base.other_legacy", &["item:old"]);
    std::fs::write(
        proj.join("siv/baselines/base.min.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "schema_version": 1,
            "rule": "base.min",
            "params_hash": ph_old_floor,
            "entries": [{
                "fingerprint": fp_m,
                "tuple": ["item:1"],
                "source_hint": "src/a.py:7",
                "owner": "core"
            }]
        }))
        .unwrap()
            + "\n",
    )
    .unwrap();
    std::fs::write(
        proj.join("siv/baselines/base.other_legacy.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "schema_version": 1,
            "rule": "base.other_legacy",
            "params_hash": ph_empty,
            "entries": [{
                "fingerprint": fp_n,
                "tuple": ["item:old"],
                "source_hint": "src/old.py:2",
                "ticket": "LEGACY-9"
            }]
        }))
        .unwrap()
            + "\n",
    )
    .unwrap();

    // Commit the mixed M-v1 + N-v1 directory on `main`.
    let git = |args: &[&str]| {
        let st = Command::new("git")
            .args(args)
            .current_dir(&proj)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "t"]);
    git(&["add", "siv/baselines"]);
    git(&["commit", "-q", "-m", "legacy v1 baselines"]);

    // 1. `siv baseline migrate` converts both v1 files to v2 without running evaluation, without
    //    creating `base.unbaselined.json`, without deleting `base.other_legacy.json`, and preserving
    //    historical `params_hash`, `source_hint`, and extra metadata.
    let out = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "--format",
            "json",
            "baseline",
            "migrate",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let summary: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["status"], "OK", "{summary}");
    assert!(!proj.join("siv/baselines/base.unbaselined.json").exists());
    assert!(proj.join("siv/baselines/base.other_legacy.json").is_file());

    let min_after: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(proj.join("siv/baselines/base.min.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(min_after["schema_version"], 2);
    assert_eq!(min_after["params_hash"], ph_old_floor);
    assert_eq!(
        min_after["entries"][0]["tuple"],
        serde_json::json!(["item:1"])
    );
    assert_eq!(min_after["entries"][0]["source_hint"], "src/a.py:7");
    assert_eq!(min_after["entries"][0]["owner"], "core");

    let legacy_after: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(proj.join("siv/baselines/base.other_legacy.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(legacy_after["schema_version"], 2);
    assert_eq!(legacy_after["params_hash"], ph_empty);
    assert_eq!(legacy_after["entries"][0]["ticket"], "LEGACY-9");

    // 2. Second run is completely idempotent (`unchanged` for every file).
    let out2 = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "--format",
            "json",
            "baseline",
            "migrate",
        ])
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(0));
    let summary2: serde_json::Value = serde_json::from_slice(&out2.stdout).unwrap();
    for r in summary2["rules"].as_array().unwrap() {
        assert_eq!(r["action"], "unchanged", "{summary2}");
    }

    // 3. `siv baseline check --against main` passes with 0 growth against the mixed M+N Git ref.
    let chk = Command::new(siv_bin())
        .args([
            "--project",
            proj.to_str().unwrap(),
            "baseline",
            "check",
            "--against",
            "main",
        ])
        .output()
        .unwrap();
    assert_eq!(
        chk.status.code(),
        Some(0),
        "{}\n{}",
        String::from_utf8_lossy(&chk.stdout),
        String::from_utf8_lossy(&chk.stderr)
    );

    // 4. An empty legacy v1 file fails closed with exit 3 and an explicit diagnostic.
    std::fs::write(
        proj.join("siv/baselines/empty.v1.json"),
        format!(
            r#"{{"schema_version":1,"rule":"empty.v1","params_hash":"{ph_empty}","entries":[]}}"#
        ),
    )
    .unwrap();
    let bad = Command::new(siv_bin())
        .args(["--project", proj.to_str().unwrap(), "baseline", "migrate"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(stderr.contains("empty legacy schema_version 1"), "{stderr}");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn run_abort_and_version_identify_the_same_build() {
    let root = std::env::temp_dir().join(format!("siv-absent-{}", std::process::id()));
    let (code, report, _) = run_json(&root);
    assert_eq!(code, Some(3));
    assert_eq!(report["exit_code"], 3);
    assert_eq!(report["schema_version"], 3);
    assert_eq!(report["status"], "aborted");
    assert_eq!(report["phase"], "project_loading");
    assert!(report.get("verdicts").is_none());
    assert_eq!(report["diagnostics"][0]["message"], report["message"]);
    let out = Command::new(siv_bin()).arg("--version").output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains(report["build"]["version"].as_str().unwrap()));
    if let Some(revision) = report["build"]["revision"].as_str() {
        assert!(text.contains(revision), "{text}");
    }
}

#[cfg(unix)]
#[test]
fn closed_stdout_preserves_the_run_exit_code() {
    use std::process::Stdio;
    let fx = BaselineFx::new("closed_pipe", "use base.min(floor: 10)");
    for (value, expected) in [(11, 0), (3, 1)] {
        fx.ingest(&[("a", value, 0, "a.sql", 1)]);
        for format in ["json", "human", "sarif"] {
            // Close the read end before spawning the child to avoid scheduling races.
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let out = Command::new(siv_bin())
                .current_dir(&fx.proj)
                .args(["--format", format, "run"])
                .stdout(Stdio::from(writer))
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(expected), "{out:?}");
            assert!(!String::from_utf8_lossy(&out.stderr).contains("panicked"));
        }
    }
}

#[test]
fn l1_rechecks_a_guard_after_the_author_removes_baseline_permission() {
    let fx = BaselineFx::new("l1_permission", "use base.min\n use base.pair");
    std::fs::write(
        fx.tmp.join("pkg/rules/pair.siv"),
        r#"rule base.pair on M {
            summary "Check debt" docs "d.md"
            invariant { for i: Item when i.v < 10 assert i.g >= 0 }
        }"#,
    )
    .unwrap();
    fx.ingest(&[("a", 12, 0, "a.sql", 1)]);
    for hit in [false, true] {
        let (code, report, _) = fx.run(&[]);
        assert_eq!(code, Some(0), "{report}");
        assert_eq!(report["l1"]["cache_hit"], hit, "{report}");
    }
    let path = fx.tmp.join("pkg/rules/min.siv");
    let src = std::fs::read_to_string(&path).unwrap();
    std::fs::write(path, src.replace("allow baseline", "")).unwrap();
    let (code, report, _) = fx.run(&[]);
    assert_eq!(code, Some(1), "{report}");
    assert_eq!(report["l1"]["cache_hit"], false, "{report}");
    assert_eq!(
        report["l1"]["findings"][0]["kind"], "dead_antecedent",
        "{report}"
    );
}

#[test]
fn verification_reuses_equivalent_project_roots_but_not_changed_filters_or_fact_locations() {
    let fx = BaselineFx::new("reuse_roots", "use base.min");
    let binder = fx.proj.join("siv/binder.siv");
    let select = |group| {
        std::fs::write(
            &binder,
            format!("binder consumer {{ bind items: raw.Item where g == {group} as M.Item }}"),
        )
        .unwrap();
    };
    select(0);
    let ingest = |line| fx.ingest(&[("a", 9, 0, "a.sql", line), ("b", 12, 1, "b.sql", 1)]);
    ingest(3);
    let run = |path: &std::path::Path, hit: bool, code| {
        let out = Command::new(siv_bin())
            .current_dir(&fx.tmp)
            .arg("--project")
            .arg(path)
            .args(["--format", "json", "run", "--static"])
            .output()
            .unwrap();
        let r: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(code), "{r}");
        assert_eq!(r["projection_skipped"], hit, "{r}");
        assert_eq!(r["verdicts"][0]["backends"][0]["cache_hit"], hit, "{r}");
        r["verdicts"][0]["findings"].clone()
    };
    let rel = std::path::Path::new("project");
    let first = run(&fx.proj, false, 1);
    assert_eq!(first[0]["line"], 3);
    assert_eq!(run(rel, true, 1), first);
    assert_eq!(run(std::path::Path::new("./project/."), true, 1), first);
    select(1);
    run(rel, false, 0);
    run(&fx.proj, true, 0);
    select(0);
    run(rel, false, 1);
    ingest(7);
    let moved = run(&fx.proj, false, 1);
    assert_eq!(moved[0]["line"], 7);
    assert_eq!(run(rel, true, 1), moved);
}

#[test]
fn verification_preserves_the_effect_of_binder_exclusions_and_unclassified_policies() {
    let fx = BaselineFx::new("reuse_policy", "use base.min");
    // The override can exclude "a". Only "b" falls outside the filter entirely.
    fx.ingest(&[("a", 9, 0, "a.sql", 3), ("b", 12, 1, "b.sql", 1)]);
    let check = |exclude, policy, code, hit| {
        let src = format!(
            r#"binder consumer {{
                bind items: raw.Item where g == 0 as M.Item
                override consumer.items {{
                    exclude where v == {exclude}
                    because "Delegated"
                }}
                unclassified raw.Item => {policy}
            }}"#
        );
        std::fs::write(fx.proj.join("siv/binder.siv"), src).unwrap();
        let (status, r, _) = fx.run(&[]);
        assert_eq!(status, Some(code), "{r}");
        assert_eq!(r["projection_skipped"], hit, "{r}");
        assert_eq!(r["failed"], i32::from(code == 1), "{r}");
    };
    check(9, "allow", 0, false);
    check(9, "allow", 0, true);
    check(8, "allow", 1, false);
    check(9, "allow", 0, false);
    check(9, "fail", 2, false);
    // Exit 2 never publishes a replacement for the last complete projection.
    check(9, "fail", 2, false);
    check(9, "allow", 0, true);
}

#[test]
fn l1_reuses_only_complete_logical_consistency_and_honors_cache_controls() {
    let fx = BaselineFx::new("l1_cache", "use base.min(floor: 10)");
    let verify = |flags: &[&str], code: i32, hit: bool| {
        let mut args = vec!["--profile"];
        args.extend_from_slice(flags);
        let (actual, report, _) = fx.run(&args);
        assert_eq!(actual, Some(code), "{report}");
        assert_eq!(report["l1"]["status"], "pass", "{report}");
        assert_eq!(report["profile"]["l1_cache_hit"], hit, "{report}");
        assert_eq!(report["l1"]["cache_hit"], hit, "{report}");
        assert_eq!(
            report["profile"].get("solver_queries").is_none(),
            hit,
            "{report}"
        );
    };
    fx.ingest(&[("a", 12, 0, "a.sql", 1)]);
    verify(&["--no-cache"], 0, false);
    verify(&[], 0, false);
    verify(&[], 0, true);
    verify(&["--no-cache"], 0, false);
    verify(&[], 0, true);
    verify(&["--invalidate-cache"], 0, false);
    verify(&[], 0, true);
    verify(&["--invalidate-cache", "--no-cache"], 0, false);
    verify(&[], 0, false);

    // A proof never excuses a violation. Re-evaluate data and project tolerances on each hit.
    fx.ingest(&[("a", 8, 0, "a.sql", 2)]);
    verify(&[], 1, true);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    verify(&[], 0, true);
    let exception = fx.proj.join("siv/exceptions.siv");
    std::fs::write(
        &exception,
        r#"exceptions consumer {
        except legacy on base.min for items when v == 8 because "Imported record"
    }"#,
    )
    .unwrap();
    verify(&[], 0, true);
    assert_eq!(fx.run(&[]).1["exempted_violations"], 1);
    std::fs::remove_file(exception).unwrap();
    std::fs::remove_file(fx.baseline_path("base.min")).unwrap();

    let runtime = fx.proj.join("siv/runtime.toml");
    std::fs::write(&runtime, "[solver]\ndefault_scope = 3\n").unwrap();
    verify(&[], 1, false);
    std::fs::write(&runtime, "[solver]\ndefault_scope = 3\ntimeout_ms = 5000\n").unwrap();
    verify(&[], 1, false);
    std::fs::write(
        fx.proj.join("siv/ruleset.siv"),
        "ruleset consumer { use base.min(floor: 8) }",
    )
    .unwrap();
    verify(&[], 0, false);
    let policy = fx.tmp.join("pkg/rules/min.siv");
    let text = std::fs::read_to_string(&policy).unwrap();
    std::fs::write(&policy, text.replace(">= floor", "> floor")).unwrap();
    verify(&[], 1, false);
    std::fs::write(
        fx.tmp.join("pkg/metamodel.siv"),
        "metamodel M { entity Item { v: Int g: Int extra?: Bool } subset Legacy of Item }",
    )
    .unwrap();
    verify(&[], 1, false);
    std::fs::write(
        fx.proj.join("siv/binder.siv"),
        "binder consumer { bind items: raw.Item as M.Legacy }",
    )
    .unwrap();
    verify(&[], 1, false);
    verify(&[], 1, true);
    siv_store::FactStore::open_project(&fx.proj)
        .unwrap()
        .connection()
        .execute("UPDATE main.l1_consistency SET digest = 'corrupt'", [])
        .unwrap();
    verify(&[], 1, false);
    verify(&[], 1, true);
    assert_eq!(fx.cmd(&["cache", "clear"]).0, Some(0));
    verify(&[], 1, false);
    assert_eq!(fx.cmd(&["run", "--l1"]).0, Some(2));
}

#[test]
fn contradictory_policies_do_not_authorize_freezing_or_pruning() {
    let fx = BaselineFx::new("l1_refuse", "use base.min(floor: 10)");
    fx.ingest(&[("a", 8, 0, "a.sql", 1)]);
    assert_eq!(fx.cmd(&["baseline", "freeze"]).0, Some(0));
    let original = fx.baseline("base.min");
    let rule = fx.tmp.join("pkg/rules/min.siv");
    let src = std::fs::read_to_string(&rule).unwrap();
    std::fs::write(
        &rule,
        src.replace("i.v >= floor", "i.v >= floor and i.v < floor"),
    )
    .unwrap();
    for action in ["freeze", "prune"] {
        let (code, _, err) = fx.cmd(&["baseline", action]);
        assert_eq!(code, Some(1), "{err}");
        assert!(err.contains("baseline unchanged, L1 FAIL"), "{err}");
        assert_eq!(fx.baseline("base.min"), original);
    }
    std::fs::write(
        fx.proj.join("siv/runtime.toml"),
        "[solver]\nbinary='/no/such/z3'",
    )
    .unwrap();
    assert_eq!(fx.cmd(&["baseline", "prune"]).0, Some(3));
    assert_eq!(fx.baseline("base.min"), original);
}

#[test]
fn certify_explains_global_subject_and_witness_counts() {
    use std::fs;
    if !require_z3() {
        return;
    }
    let pkg = std::env::temp_dir().join(format!("siv_world_kinds_{}", std::process::id()));
    let _ = fs::remove_dir_all(&pkg);
    write_opaque_pkg(&pkg);
    let cases = pkg.join("l2/scenarios");
    fs::create_dir_all(&cases).unwrap();
    fs::write(
        pkg.join("rules/min_val.siv"),
        r#"rule m.total on M { summary "at most two" docs "fix.md"
                invariant { assert count(i: Item) <= 2 } }
           rule m.required on M { summary "at least one" docs "fix.md"
                invariant { assert exists(Item) } }
           rule m.minimum on M { summary "min" docs "fix.md"
                invariant { for i: Item assert i.v > 0 } }"#,
    )
    .unwrap();
    fs::write(
        cases.join("counts.siv"),
        r#"scenario ok on M expect pass { Item a { v: 1 } }
           scenario empty on M expect { m.required: fail } {}
           scenario excess on M expect { m.total: fail, m.minimum: fail } {
             Item a { v: 0 } Item b { v: 1 } Item c { v: 2 }
           }"#,
    )
    .unwrap();
    let certify = |format| {
        let out = Command::new(siv_bin())
            .current_dir(&pkg)
            .args(["--format", format, "certify"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let text = certify("human");
    for label in [
        "positive (global, no subject count)",
        "with witnesses)",
        "with applicable subjects)",
    ] {
        assert_eq!(text.matches(label).count(), 1, "{text}");
    }
    let report = serde_json::from_str::<serde_json::Value>(&certify("json")).unwrap();
    let backends = report["backends"].as_array().unwrap();
    for (name, kind) in [
        ("m.total", "global"),
        ("m.required", "witnesses"),
        ("m.minimum", "entities"),
    ] {
        let summary = backends.iter().find(|b| b["rule"] == name).unwrap();
        assert_eq!(summary["positive_worlds_coverage_kind"], kind);
        let total = summary["positive_worlds_tested"].as_u64().unwrap();
        assert!(total > 0);
        assert_eq!(
            summary["positive_worlds_exercising_guard"],
            if kind == "global" { 0 } else { total }
        );
    }
    fs::remove_dir_all(pkg).unwrap();
}

#[test]
fn active_scenarios_cannot_supply_missing_package_declarations() {
    use std::fs;
    let pkg = std::env::temp_dir().join(format!("siv_scenario_boundary_{}", std::process::id()));
    let _ = fs::remove_dir_all(&pkg);
    write_opaque_pkg(&pkg);
    let suite = pkg.join("l2/scenarios");
    fs::create_dir_all(&suite).unwrap();
    let schema = fs::read_to_string(pkg.join("metamodel.siv")).unwrap();
    let rule = r#"rule opq_pkg.min_val on M { summary "floor" docs "x.md"
                    invariant { for i: Item assert large(i) } }"#;
    let predicate = "predicate large(i: Item) = i.v >= 10";
    let cases = "scenario ok on M expect pass { Item a { v: 20 } }
                 scenario low on M expect { opq_pkg.min_val: fail } { Item b { v: 1 } }";
    let invoke = |args: &[&str], code| {
        let out = Command::new(siv_bin())
            .current_dir(&pkg)
            .args(["--format", "json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    for (model, helpers, extra) in [
        ("", predicate, schema.as_str()),
        (schema.as_str(), "", predicate),
        (
            schema.as_str(),
            predicate,
            "opaque rule opq_pkg.extra on M { summary \"x\" reason \"r\" docs \"x\" }",
        ),
    ] {
        fs::write(pkg.join("metamodel.siv"), model).unwrap();
        fs::write(pkg.join("rules/min_val.siv"), format!("{helpers}\n{rule}")).unwrap();
        fs::write(suite.join("cases.siv"), format!("{cases}\n{extra}")).unwrap();
        for args in [
            &["test"][..],
            &["test", "--rule", "opq_pkg.min_val"],
            &["certify"],
        ] {
            let error = invoke(args, 3);
            let message = error["message"].as_str().unwrap();
            assert!(
                message.contains("cases.siv:3:")
                    && message.contains("only scenario declarations")
                    && message.contains("siv.ruleset.toml"),
                "{error}"
            );
        }
    }
    fs::write(suite.join("cases.siv"), cases).unwrap();
    assert_eq!(invoke(&["test"], 0)["passed"], true);
    if require_z3() {
        assert_eq!(invoke(&["certify"], 0)["certified"], true);
    }
    fs::remove_dir_all(pkg).unwrap();
}

#[test]
fn cli_package_test_selects_named_expectations_and_never_needs_z3() {
    let tmp = std::env::temp_dir().join(format!("siv_test_select_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    write_opaque_pkg(&pkg);
    std::fs::write(
        pkg.join("rules/min_val.siv"),
        r#"
        rule opq_pkg.min_val on M { summary "floor" docs "x.md" invariant { for i: Item assert i.v >= 10 } }
        rule opq_pkg.max_val on M { summary "ceiling" docs "x.md" invariant { for i: Item assert i.v <= 20 } }
        "#,
    ).unwrap();
    let suite = pkg.join("l2/scenarios");
    std::fs::create_dir_all(&suite).unwrap();
    let cases = suite.join("shared.siv");
    std::fs::write(&cases,
        "scenario ok on M expect pass { Item a { v: 10 } }
         scenario small on M expect { opq_pkg.min_val: fail, opq_pkg.max_val: pass } { Item a { v: 1 } }
         scenario large on M expect { opq_pkg.max_val: fail } { Item a { v: 15 } }").unwrap();
    let invoke = |args: &[&str], code| {
        let out = Command::new(siv_bin())
            .env("PATH", "")
            .current_dir(&pkg)
            .args(["--format", "json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let report = invoke(&["test", "--rule", "opq_pkg.min_val"], 0);
    assert_eq!(report["passed"], true);
    assert_eq!(report["rule"], "opq_pkg.min_val");
    assert!(report.get("certified").is_none());
    for group in ["opaque_without_backend", "missing_expectations", "backends"] {
        assert!(report[group].is_array(), "{report}");
    }
    let cases_run = report["scenarios"].as_array().unwrap();
    assert_eq!(cases_run.len(), 2);
    for case in cases_run {
        assert_eq!(case["observations"].as_array().unwrap().len(), 1);
        assert_eq!(case["observations"][0]["rule"], "opq_pkg.min_val");
    }
    assert_eq!(
        invoke(&["test", "--rule", "opq_pkg.max_val"], 1)["passed"],
        false
    );
    assert_eq!(
        invoke(&["test"], 1)["scenarios"].as_array().unwrap().len(),
        3
    );
    assert!(
        invoke(&["test", "--rule", "opq_pkg.typo"], 3)["message"]
            .as_str()
            .unwrap()
            .contains("unknown rule")
    );
    assert_eq!(invoke(&["certify"], 3)["status"], "ERROR");
    assert_eq!(invoke(&["check"], 3)["status"], "ERROR");
    assert!(!pkg.join(".siv").exists());

    std::fs::write(
        &cases,
        "scenario one on M expect { opq_pkg.max_val: pass } { Item a { v: 15 } }",
    )
    .unwrap();
    let no_tests = invoke(&["test", "--rule", "opq_pkg.min_val"], 1);
    assert!(
        no_tests["missing_expectations"][0]
            .as_str()
            .unwrap()
            .contains("no applicable")
    );
    // No retired directory can silently coexist with passing shared scenarios.
    for old in ["positive", "negative", "mutants"] {
        let dir = pkg.join("l2").join(old);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("old.siv"), "scenario old on M expect fail {}").unwrap();
        for args in [
            &["test"][..],
            &["test", "--rule", "opq_pkg.max_val"],
            &["certify"],
        ] {
            let error = invoke(args, 3);
            let message = error["message"].as_str().unwrap();
            assert!(
                message.contains(old)
                    && message.contains("l2/scenarios/")
                    && message.contains("expect {"),
                "{error}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn cli_opaque_tests_cannot_issue_or_revoke_a_certificate() {
    let tmp = std::env::temp_dir().join(format!("siv_test_artifacts_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    let proj = tmp.join("proj");
    write_opaque_pkg(&pkg);
    let backend = pkg.join("backends/min-checker");
    std::fs::create_dir_all(&backend).unwrap();
    std::fs::write(
        backend.join("backend.toml"),
        backend_toml("min-checker", "opq_pkg.min_val"),
    )
    .unwrap();
    std::fs::write(backend.join("check.py"), MIN_CHECKER_PY).unwrap();
    let suite = pkg.join("l2/scenarios");
    std::fs::create_dir_all(&suite).unwrap();
    let path = suite.join("examples.siv");
    let valid = "scenario ok on M expect pass { Item a { v: 10 } }
                 scenario small on M expect { opq_pkg.min_val: fail } { Item a { v: 1 } }";
    std::fs::write(&path, valid).unwrap();
    std::fs::create_dir_all(proj.join("siv")).unwrap();
    std::fs::write(
        proj.join("siv/runtime.toml"),
        "[solver]\nbinary='does-not-exist'\n",
    )
    .unwrap();
    let test = |code| {
        let out = Command::new(siv_bin())
            .current_dir(&proj)
            .arg("test")
            .arg(&pkg)
            .args(["--rule", "opq_pkg.min_val"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.contains("[TEST "), "{stdout}");
        assert!(!stdout.contains("CERTIFIED"));
    };
    test(0);
    assert!(artifact_files(&proj).is_empty());
    let (code, out) = certify(&proj, &pkg);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("l0=SKIPPED"), "{out}");
    let artifacts = artifact_files(&proj);
    assert_eq!(artifacts.len(), 1);
    let before = std::fs::read(&artifacts[0]).unwrap();
    test(0);
    std::fs::write(&path, valid.replace("v: 1 }", "v: 20 }")).unwrap();
    test(1);
    assert_eq!(artifact_files(&proj), artifacts);
    assert_eq!(std::fs::read(&artifacts[0]).unwrap(), before);
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn cli_retires_old_commands_and_keeps_selection_exclusive_to_test() {
    for args in [
        &["verify"][..],
        &["test-l2"],
        &["certify", "--rule", "abc"],
        &["run", "--rule", "abc"],
    ] {
        let out = Command::new(siv_bin()).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
    }
    let extractor = repo_root().join("examples/golden-set/extractors/topology-json-extractor");
    let out = Command::new(siv_bin())
        .args(["test", "--format", "json"])
        .arg(&extractor)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["passed"], true);
    assert!(report.get("certified").is_none());
    assert!(report["fixtures"].is_array());
    assert!(report["selected_files"].as_u64().unwrap() > 0);
    let out = Command::new(siv_bin())
        .arg("test")
        .arg(&extractor)
        .args(["--rule", "abc"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("--rule requires a ruleset package"));
}

#[cfg(unix)]
#[test]
fn l1_checks_solver_bytes_and_never_caches_unknown_or_missing() {
    use std::os::unix::fs::PermissionsExt;
    let fx = BaselineFx::new("l1_solver_identity", "use base.min(floor: 10)");
    let solver = fx.tmp.join("solver");
    let calls = fx.tmp.join("calls");
    let set = |body: &str| {
        std::fs::write(
            &solver,
            format!("#!/bin/sh\necho run >> '{}'\n{body}\n", calls.display()),
        )
        .unwrap();
        std::fs::set_permissions(&solver, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    std::fs::write(
        fx.proj.join("siv/runtime.toml"),
        format!("[solver]\nbinary='{}'\n", solver.display()),
    )
    .unwrap();
    set("exec z3 \"$@\"");
    for _ in 0..2 {
        assert_eq!(fx.run(&[]).0, Some(0));
    }
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    set(r#"while IFS= read -r line; do
        if [ "$line" = "(check-sat)" ]; then echo unknown; fi
    done"#);
    for _ in 0..2 {
        let (code, report, _) = fx.run(&[]);
        assert_eq!(code, Some(3), "{report}");
        assert_eq!(
            report["l1"]["findings"][0]["kind"], "inconclusive",
            "{report}"
        );
    }
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 3);
    std::fs::remove_file(solver).unwrap();
    assert_eq!(fx.run(&[]).0, Some(3));
}

#[cfg(unix)]
#[test]
fn cli_certify_obeys_scope_timeout_and_distinguishes_inconclusive_queries() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = std::env::temp_dir().join(format!("siv_certify_solver_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let pkg = tmp.join("pkg");
    write_opaque_pkg(&pkg);
    std::fs::write(pkg.join("rules/min_val.siv"), r#"
        rule opq_pkg.min_val on M { summary "floor" docs "x.md" invariant { for i: Item assert i.v >= 10 } }
        opaque rule opq_pkg.extra on M { summary "external floor" reason "external" docs "x.md" }
        rule opq_pkg.max_val on M { summary "ceiling" docs "x.md" invariant { for i: Item assert i.v <= 20 } }
    "#).unwrap();
    std::fs::create_dir_all(pkg.join("l2/scenarios")).unwrap();
    std::fs::write(
        pkg.join("l2/scenarios/limits.siv"),
        "scenario ok on M expect pass { Item a { v: 10 } }
         scenario small on M expect { opq_pkg.min_val: fail, opq_pkg.extra: fail } { Item a { v: 1 } }
         scenario large on M expect { opq_pkg.max_val: fail } { Item a { v: 21 } }",
    )
    .unwrap();
    std::fs::create_dir_all(tmp.join("siv")).unwrap();
    let backend = pkg.join("backends/min-checker");
    std::fs::create_dir_all(&backend).unwrap();
    std::fs::write(
        backend.join("backend.toml"),
        backend_toml("min-checker", "opq_pkg.extra"),
    )
    .unwrap();
    std::fs::write(backend.join("check.py"), MIN_CHECKER_PY).unwrap();
    let solver = tmp.join("solver");
    std::fs::write(
        &solver,
        r#"#!/bin/sh
answer=sat
while IFS= read -r line; do
  case "$line" in
    '(set-option :timeout 1234)') limit=yes ;;
    '(define-fun siv_sweep_'*) answer=unknown ;;
    '(check-sat)')
      test "$limit" = yes || exit 42
      if test -e "$0.block"; then echo unknown; else echo "$answer"; fi
      ;;
    '(get-value '*) exit 43 ;;
  esac
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&solver, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        tmp.join("siv/runtime.toml"),
        format!(
            "[solver]\nbinary = '{}'\ndefault_scope = 1\ntimeout_ms = 1234\n",
            solver.display()
        ),
    )
    .unwrap();
    let invoke = |code| {
        let out = Command::new(siv_bin())
            .current_dir(&tmp)
            .args(["--format", "json", "certify", "pkg"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    // A scope of one must not silently turn into two for differential synthesis.
    let report = invoke(0);
    assert_eq!(report["l0_scope"], 1);
    assert_eq!(report["certified"], true);
    assert!(
        report["l0_messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f.as_str().unwrap().contains("redundancy"))
    );
    let artifacts = artifact_files(&tmp);
    assert_eq!(artifacts.len(), 1);
    let unrelated = artifacts[0].with_file_name("unrelated.json");
    std::fs::write(&unrelated, "other key").unwrap();
    std::fs::write(tmp.join("solver.block"), "").unwrap();
    let error = invoke(3);
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("scope=1") && message.contains("timeout_ms=1234"),
        "{message}"
    );
    assert_eq!(
        artifact_files(&tmp).as_slice(),
        std::slice::from_ref(&unrelated)
    );
    // Recertify under the same key, then crash the solver before it can answer.
    std::fs::remove_file(tmp.join("solver.block")).unwrap();
    assert_eq!(invoke(0)["certified"], true);
    assert!(artifacts[0].exists());
    std::fs::write(solver, "#!/bin/sh\nexit 42\n").unwrap();
    assert_eq!(invoke(3)["status"], "ERROR");
    assert_eq!(artifact_files(&tmp), [unrelated]);
    std::fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn integration_cases_observe_real_binding_and_exact_subjects_in_isolation() {
    use std::fs;
    let tmp = std::env::temp_dir().join(format!("siv_integration_cases_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    copy_tree(&repo_root().join("examples/python-layers"), &tmp);
    let cases = tmp.join("siv/integration");
    let run = |code: i32| {
        let out = Command::new(siv_bin())
            .arg("--project")
            .arg(&tmp)
            .args(["--format", "json", "test", "--integration"])
            .output()
            .unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(code), "{doc}");
        doc
    };
    // These project inputs must neither leak into cases nor be overwritten.
    fs::write(tmp.join("app/users/service.py"), "broken syntax (").unwrap();
    fs::create_dir_all(tmp.join("siv/baselines")).unwrap();
    fs::write(tmp.join("siv/baselines/arch.queries_in_db.json"), "invalid").unwrap();
    fs::write(tmp.join("siv/exceptions.siv"),
        r#"exceptions project { except arch.queries_in_db for queries when layer == "service" because "legacy call" }"#).unwrap();
    let doc = run(0);
    assert_eq!(doc["cases"][0]["case"], "database-query.toml");
    assert_eq!(doc["cases"][1]["case"], "inline-query.toml");
    assert_eq!(doc["cases"].as_array().unwrap().len(), 2);
    assert!(!tmp.join(".siv").exists());
    assert!(!doc.to_string().contains("certified"));

    let binder = tmp.join("siv/binder.siv");
    let original = fs::read_to_string(&binder).unwrap();
    fs::write(
        &binder,
        original.replace("py.Query as", "py.Query where layer == \"db\" as"),
    )
    .unwrap();
    let doc = run(1);
    assert_eq!(doc["cases"][0]["exit_code"], 0);
    let m = &doc["cases"][1]["mismatches"][0];
    assert_eq!(m["rule"], "arch.queries_in_db");
    assert_eq!(m["expected_status"], "FAIL");
    assert_eq!(m["observed_status"], "PASS");
    assert_eq!(m["missing"][0][0], "app/users/service.py:Query:execute:1");
    fs::write(&binder, original).unwrap();

    let bad = cases.join("inline-query.toml");
    let input = fs::read_to_string(&bad).unwrap();
    fs::write(&bad, format!("{input}\n[previous_files]\n")).unwrap();
    assert!(
        run(3)
            .to_string()
            .contains("requires a configured temporal extractor")
    );

    fs::write(
        &bad,
        input.replace("service.py:Query", "db/lookup.py:Query"),
    )
    .unwrap();
    let doc = run(1);
    let m = &doc["cases"][1]["mismatches"][0];
    assert_eq!(m["expected_status"], "FAIL");
    assert_eq!(m["observed_status"], "FAIL");
    assert_eq!(m["missing"][0][0], "app/users/db/lookup.py:Query:execute:1");
    assert_eq!(
        m["unexpected"][0][0],
        "app/users/service.py:Query:execute:1"
    );
    assert!(
        doc.to_string()
            .contains("app/users/service.py:Query:execute:1")
    );

    fs::write(
        &bad,
        input.replace(
            "def lookup(db):",
            "from app.other.db import table\ndef lookup(db):",
        ),
    )
    .unwrap();
    let doc = run(1);
    let m = &doc["cases"][1]["mismatches"][0];
    assert_eq!(m["rule"], "arch.module_imports");
    assert_eq!(m["expected_status"], "PASS");
    assert_eq!(m["observed_status"], "FAIL");
    assert_eq!(m["unexpected"].as_array().unwrap().len(), 1);
    fs::write(&bad, input.replace("arch.queries_in_db", "arch.typo")).unwrap();
    assert!(run(3).to_string().contains("not active"));
    fs::write(&bad, input.replace("app/users/service.py", "../escape.py")).unwrap();
    assert!(run(3).to_string().contains("invalid fixture file path"));
    fs::write(&bad, input.replace("def lookup(db):", "def lookup(:")).unwrap();
    let doc = run(3);
    assert_eq!(doc["cases"][0]["exit_code"], 0);
    let error = &doc["cases"][1]["errors"][0];
    assert_eq!(error["phase"], "extraction", "{doc}");
    assert_eq!(error["exit_code"], 3);
    assert_eq!(error["extractors"][0]["extractor"], "python-access");
    assert!(error["extractors"][0]["message"].is_string());
    assert_eq!(doc["cases"][1]["mismatches"], serde_json::json!([]));
    assert_eq!(doc["cases"][1]["exit_code"], 3);
    assert_eq!(
        fs::read_to_string(tmp.join("app/users/service.py")).unwrap(),
        "broken syntax ("
    );
    assert!(!tmp.join(".siv").exists());

    for arg in ["--rule=arch.module_imports", "policy"] {
        let output = Command::new(siv_bin())
            .args(["test", "--integration", arg])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{output:?}");
    }
    fs::remove_dir_all(&cases).unwrap();
    fs::create_dir(&cases).unwrap();
    assert!(run(3).to_string().contains("no integration cases"));
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn integration_pairs_sources_without_reading_git_or_live_inputs() {
    use std::fs;
    let tmp = std::env::temp_dir().join(format!("siv_integration_pairs_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    copy_tree(&repo_root().join("examples/field/python-api"), &tmp);
    let cases = tmp.join("siv/integration");
    fs::create_dir(tmp.join("src")).unwrap();
    fs::write(tmp.join("src/broken.py"), "broken syntax (").unwrap();
    let run = |code: i32| {
        let out = Command::new(siv_bin())
            .arg("--project")
            .arg(&tmp)
            .args(["test", "--integration", "--format", "json"])
            .output()
            .unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(code), "{doc}");
        assert!(!tmp.join(".siv").exists());
        doc
    };
    let passed = run(0);
    assert_eq!(passed["cases"][0]["case"], "deleted-module.toml");
    assert_eq!(passed["cases"][1]["case"], "required-keyword.toml");
    assert!(!tmp.join(".git").exists());
    let change = cases.join("required-keyword.toml");
    let example = fs::read_to_string(&change).unwrap();
    fs::write(
        &change,
        example.replace("routes.py:lookup", "routes.py:list_all"),
    )
    .unwrap();
    let wrong = run(1);
    let mismatch = &wrong["cases"][1]["mismatches"][0];
    assert_eq!(mismatch["rule"], "api.required_inputs");
    assert_eq!(mismatch["unexpected"][0][0], "routes.py:lookup");
    assert_eq!(mismatch["missing"][0][0], "routes.py:list_all");

    // A missing table must never mean an empty tree or fall back to origin/main.
    let removed = cases.join("deleted-module.toml");
    fs::write(
        &removed,
        "[files]\n'src/new.py'='pass'\n[expect]\n'api.removal'='pass'",
    )
    .unwrap();
    let missing = run(3);
    assert!(
        missing["cases"][0]["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("[previous_files]")
    );
    assert_eq!(missing["cases"][1]["exit_code"], 1);
    fs::remove_file(&change).unwrap();

    let added = "[previous_files]\n[files]\n'src/new.py'='def fresh(): pass'\n[expect]\n'api.removal'='pass'";
    fs::write(&removed, added).unwrap();
    run(0);
    fs::write(
        &removed,
        added.replace("[previous_files]", "[previous_files]\n'../bad.py'='pass'"),
    )
    .unwrap();
    assert!(run(3).to_string().contains("invalid fixture file path"));
    fs::write(
        &removed,
        added.replace(
            "[previous_files]",
            "[previous_files]\n'src/old.py'={from='old.bin'}",
        ),
    )
    .unwrap();
    fs::write(cases.join("old.bin"), "broken syntax (").unwrap();
    assert_eq!(run(3)["cases"][0]["errors"][0]["phase"], "extraction");
    fs::write(cases.join("old.bin"), "pass").unwrap();
    run(0);

    // Both trees together still have to meet the configured target policy.
    fs::write(&removed, added.replace("new.py", "notes.txt")).unwrap();
    assert_eq!(run(3)["cases"][0]["errors"][0]["phase"], "preflight");
    fs::write(
        tmp.join("siv/runtime.toml"),
        "[extractors.python-api]\ntargets=[{path='src',optional=true}]",
    )
    .unwrap();
    assert!(run(3).to_string().contains("no extractor selected"));
    fs::remove_dir_all(tmp).unwrap();
}
