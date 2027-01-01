//! `siv_runner::run_project`: the library entry point behind `siv run`.

use siv_ir::profile::CacheReason;
use siv_ir::verdict::{ExitCode, VerdictStatus};
use siv_runner::{RunOptions, run_project, run_project_profiled};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// Path to the compiled `siv-extract-sql` companion binary matching this test's profile.
fn siv_extract_sql_bin() -> PathBuf {
    let exe = std::env::current_exe().expect("test executable path");
    let target_dir = exe
        .parent()
        .and_then(|p| p.parent())
        .expect("target profile directory");
    let bin = target_dir.join(format!("siv-extract-sql{}", std::env::consts::EXE_SUFFIX));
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
        "siv-extract-sql not found at {}",
        bin.display()
    );
    bin
}

/// A scratch copy of the golden set, so `.siv/cache` never lands in the source tree.
/// Also stages `stdlib/sql` alongside the copy and points its manifest directly at the
/// built `siv-extract-sql` binary so tests stay thread-safe without mutating `PATH`.
fn golden_set_copy(tag: &str) -> PathBuf {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let src = repo_root.join("examples/golden-set");
    let dst = std::env::temp_dir().join(format!("siv_run_project_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dst);
    copy_dir(&src, &dst);
    let sql_dst = dst.join("stdlib/sql");
    copy_dir(&repo_root.join("stdlib/sql"), &sql_dst);
    let sql_bin = siv_extract_sql_bin().canonicalize().unwrap();
    let manifest_path = sql_dst.join("siv.extractor.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    let updated_manifest = manifest.replace(
        "command = [\"siv-extract-sql\"]",
        &format!("command = [\"{}\"]", sql_bin.display()),
    );
    assert_ne!(
        manifest, updated_manifest,
        "expected command line in stdlib/sql/siv.extractor.toml"
    );
    fs::write(&manifest_path, updated_manifest).unwrap();

    let deps_path = dst.join("project/siv/deps.toml");
    let deps = fs::read_to_string(&deps_path).unwrap();
    let updated_deps = deps.replace(
        "siv-extract-sql = { path = \"../../../../stdlib/sql\" }",
        "siv-extract-sql = { path = \"../../stdlib/sql\" }",
    );
    assert_ne!(
        deps, updated_deps,
        "expected siv-extract-sql path in golden-set deps.toml"
    );
    fs::write(&deps_path, updated_deps).unwrap();

    let _ = fs::remove_dir_all(dst.join("project/.siv"));
    dst.join("project")
}

fn assert_same_verdicts(
    mut actual: siv_ir::verdict::GuaranteeReport,
    expected: &siv_ir::verdict::GuaranteeReport,
) {
    let mut reference = expected.clone();
    clear_verification_provenance(&mut actual);
    clear_verification_provenance(&mut reference);
    assert_eq!(actual.verdicts, reference.verdicts);
}

fn clear_verification_provenance(report: &mut siv_ir::verdict::GuaranteeReport) {
    report.projection_skipped = false;
    for backend in report.verdicts.iter_mut().flat_map(|v| &mut v.backends) {
        backend.cache_hit = false;
    }
}

#[test]
fn run_project_returns_the_guarantee_report_cold_and_warm() {
    let root = golden_set_copy("golden");
    let mut opts = RunOptions::new(&root);
    opts.no_cache = true;
    let cold = run_project(&opts).expect("golden set runs");
    assert_eq!(cold.exit_code, ExitCode::Pass);
    assert_eq!(cold.total_invariants, 4);
    assert_eq!(cold.passed, 4);
    assert!(
        cold.verdicts
            .iter()
            .all(|v| v.status == VerdictStatus::Pass)
    );

    // Warm cache: same report (the Fact Store is derived data, never a source of drift)
    opts.no_cache = false;
    let first = run_project(&opts).unwrap();
    let mut warm = run_project(&opts).unwrap();
    assert!(!cold.l1.cache_hit && !first.l1.cache_hit && warm.l1.cache_hit);
    warm.l1.cache_hit = false;
    assert!(warm.projection_skipped);
    assert!(warm.verdicts.iter().all(|v| v.backends[0].cache_hit));
    clear_verification_provenance(&mut warm);
    assert_eq!(
        serde_json::to_value(&cold).unwrap(),
        serde_json::to_value(&first).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&first).unwrap(),
        serde_json::to_value(&warm).unwrap()
    );
}

#[test]
fn run_project_reports_zero_subjects_without_overriding_the_formula() {
    let root = golden_set_copy("empty");
    let report = run_project(&RunOptions::new(&root)).unwrap();
    assert_eq!(report.exit_code, ExitCode::Pass);
    assert!(
        report
            .verdicts
            .iter()
            .any(|v| v.entities_evaluated == Some(0))
    );
    assert_eq!(report.no_evidence, 0);
}

#[test]
fn run_project_on_a_missing_project_is_an_error_never_a_report() {
    let missing =
        std::env::temp_dir().join(format!("siv_run_project_missing_{}", std::process::id()));
    let err = run_project(&RunOptions::new(&missing)).expect_err("no project");
    assert_eq!(err.exit_code, ExitCode::Error);
    assert!(err.message.contains("siv/deps.toml"), "{}", err.message);
}

#[test]
fn run_project_validates_all_extractors_before_mutating_sqlite() {
    use siv_store::FactStore;
    use std::io::Cursor;

    let root = golden_set_copy("multi_ext_prevalidate");
    // 1. Populate SQLite cleanly with both extractors (`siv-extract-sql` and `topology-json-extractor`)
    //    plus a manual `siv ingest` scope.
    let initial = run_project(&RunOptions::new(&root)).expect("initial golden set run");
    assert_eq!(initial.exit_code, ExitCode::Pass);

    let db_path = FactStore::default_db_path(&root);
    {
        let mut store = FactStore::open(&db_path).unwrap();
        siv_store::ingest_jsonl(
            &mut store,
            Cursor::new(
                r#"{"kind":"entity","id":"manual:keep","type":"raw.Note","attrs":{},"source_file":"manual.json","line":1}"#,
            ),
            "manual-ext",
            "manual.json",
        )
        .unwrap();
    }

    let snapshot = || {
        let store = FactStore::open(&db_path).unwrap();
        let mut ents: Vec<(String, String, String)> = store
            .load_all_entities()
            .unwrap()
            .into_iter()
            .map(|e| (e.extractor_id, e.scope_key, e.id))
            .collect();
        ents.sort();
        let mut rels: Vec<(String, String, String, Vec<String>)> = store
            .load_all_relations()
            .unwrap()
            .into_iter()
            .map(|r| (r.extractor_id, r.name, r.from_id, r.to_ids))
            .collect();
        rels.sort();
        (store.stats().unwrap(), ents, rels)
    };
    let before = snapshot();

    // 2. Edit a SQL migration (which would otherwise re-extract and persist a new table), while
    //    breaking the SECOND extractor (`topology-json-extractor`) with a missing target.
    fs::write(
        root.join("db/migrations/099_should_not_persist.sql"),
        "CREATE TABLE should_not_persist (id BIGINT PRIMARY KEY, tenant_id TEXT NOT NULL);\n",
    )
    .unwrap();
    let rt_path = root.join("siv/runtime.toml");
    let orig_rt = fs::read_to_string(&rt_path).unwrap();
    let bad_missing_rt = orig_rt.replace(
        "targets = [\"topology\"]",
        "targets = [\"topology_missing\"]",
    );
    assert_ne!(orig_rt, bad_missing_rt);
    fs::write(&rt_path, &bad_missing_rt).unwrap();

    for no_cache in [false, true] {
        let mut opts = RunOptions::new(&root);
        opts.no_cache = no_cache;
        let err = run_project(&opts).expect_err("second extractor missing target must fail closed");
        assert_eq!(err.exit_code, ExitCode::Error);
        assert!(
            err.message.contains("topology_missing") && err.message.contains("not accessible"),
            "{}",
            err.message
        );
        assert_eq!(
            snapshot(),
            before,
            "no_cache={no_cache}: SQL changes must NOT persist when a later extractor fails target validation"
        );
    }

    // 3. Same global pre-validation for overlapping `per_target` targets on `siv-extract-sql`:
    //    even if `topology` has changes, neither extractor runs and SQLite stays untouched.
    fs::create_dir_all(root.join("db/migrations/sub")).unwrap();
    let bad_overlap_rt = orig_rt.replace(
        "targets = [\"db/migrations\"]",
        "targets = [\"db/migrations\", \"db/migrations/sub\"]",
    );
    assert_ne!(orig_rt, bad_overlap_rt);
    fs::write(&rt_path, &bad_overlap_rt).unwrap();
    let err = run_project(&RunOptions::new(&root))
        .expect_err("overlapping directory targets must fail closed before any extractor runs");
    assert_eq!(err.exit_code, ExitCode::Error);
    assert!(
        err.message.contains("overlapping directory targets"),
        "{}",
        err.message
    );
    assert_eq!(snapshot(), before);

    let _ = fs::remove_dir_all(root.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn per_file_equivalent_and_case_variant_targets_never_omit_violations() {
    use siv_store::FactStore;

    let root = golden_set_copy("pf_equiv_strict");
    // Break timeout ordering in `topology/worker.json` (5000 >= gateway 3000) so `timeout_chain.ordered`
    // MUST FAIL, and add a sibling `a/` directory plus `link -> a/sub` for equivalent-path tests.
    let worker_path = root.join("topology/worker.json");
    let worker = fs::read_to_string(&worker_path).unwrap();
    fs::write(&worker_path, worker.replace("1000", "5000")).unwrap();
    fs::create_dir_all(root.join("a/sub")).unwrap();
    std::os::unix::fs::symlink(root.join("a/sub"), root.join("link")).unwrap();

    let mut opts = RunOptions::new(&root);

    // 1. Canonical target `topology`: catches the violation (FAIL) and populates SQLite entities/relations.
    let initial = run_project(&opts).expect("initial run with violation");
    assert_eq!(initial.exit_code, ExitCode::Fail, "{initial:?}");
    let db_path = FactStore::default_db_path(&root);
    let topo_counts = || {
        let store = FactStore::open(&db_path).unwrap();
        let ents = store
            .load_all_entities()
            .unwrap()
            .into_iter()
            .filter(|e| e.extractor_id == "topology-json-extractor")
            .count();
        let rels = store
            .load_all_relations()
            .unwrap()
            .into_iter()
            .filter(|r| r.extractor_id == "topology-json-extractor")
            .count();
        (ents, rels)
    };
    let expected_counts = topo_counts();
    assert_eq!(
        expected_counts,
        (3, 2),
        "3 topology entities and 2 relations"
    );

    // 2. Equivalent `per_file` targets (`a/../topology`, `link/../../topology`, and case-variant
    //    `TOPOLOGY` on case-insensitive filesystems such as macOS) MUST keep detecting the
    //    violation (never silent PASS 0) and MUST NOT prune entities or relations, cached or uncached.
    let rt_path = root.join("siv/runtime.toml");
    let orig_rt = fs::read_to_string(&rt_path).unwrap();
    let mut equivs = vec![
        "a/../topology".to_string(),
        "link/../../topology".to_string(),
    ];
    if fs::symlink_metadata(root.join("TOPOLOGY")).is_ok() {
        equivs.push("TOPOLOGY".to_string());
    }
    for equiv in equivs {
        let updated = orig_rt.replace(
            "targets = [\"topology\"]",
            &format!("targets = [\"{equiv}\"]"),
        );
        assert_ne!(orig_rt, updated);
        fs::write(&rt_path, &updated).unwrap();
        for no_cache in [false, true] {
            opts.no_cache = no_cache;
            let report = run_project(&opts).unwrap_or_else(|e| {
                panic!("equiv={equiv}/no_cache={no_cache} failed unexpectedly: {e}")
            });
            assert_eq!(
                report.exit_code,
                ExitCode::Fail,
                "equiv={equiv}/no_cache={no_cache}: violation must not turn into silent PASS"
            );
            assert_eq!(
                topo_counts(),
                expected_counts,
                "equiv={equiv}/no_cache={no_cache}: topology entities and relations must not be pruned"
            );
        }
    }

    let _ = fs::remove_dir_all(root.parent().unwrap());
}

// Compare physical rows, including duplicate relations and all provenance columns.
fn stored_rows(db: &Path, extractor: &str) -> [Vec<Vec<rusqlite::types::Value>>; 3] {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .unwrap();
    ["cache_entries", "raw_entities", "raw_relations"].map(|table| {
        let order = if table == "cache_entries" {
            "1,2,3"
        } else {
            "1,2,3,4,5,6,7"
        };
        let mut stmt = conn
            .prepare(&format!(
                "SELECT * FROM {table} WHERE extractor_id = ?1 ORDER BY {order}"
            ))
            .unwrap();
        let n = stmt.column_count();
        stmt.query_map([extractor], |row| (0..n).map(|i| row.get(i)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    })
}

#[test]
fn run_project_prevalidation_preserves_older_schema_db_and_unconfigured_rows_and_contrasts_runtime_errors()
 {
    use siv_store::FactStore;

    // Part A: An older-schema Fact Store (`PRAGMA user_version = 1` with legacy rows) MUST NOT
    // even be opened or rebuilt when a later extractor's target is missing.
    let root_legacy = golden_set_copy("preval_legacy_db");
    let legacy_db_path = FactStore::default_db_path(&root_legacy);
    fs::create_dir_all(legacy_db_path.parent().unwrap()).unwrap();
    {
        let conn = rusqlite::Connection::open(&legacy_db_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE cache_entries (
                extractor_id TEXT NOT NULL,
                extractor_version TEXT NOT NULL,
                scope_key TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                PRIMARY KEY (extractor_id, extractor_version, scope_key)
            );
            CREATE TABLE raw_entities (
                extractor_id TEXT NOT NULL,
                id TEXT NOT NULL,
                fact_type TEXT NOT NULL,
                attrs_json TEXT NOT NULL,
                source_file TEXT NOT NULL,
                line INTEGER NOT NULL,
                PRIMARY KEY (extractor_id, id)
            );
            INSERT INTO cache_entries VALUES ('legacy-ext', '0.1.0', 'old', 'h0');
            INSERT INTO raw_entities VALUES ('legacy-ext', 'legacy:1', 'raw.Old', '{}', 'old.sql', 1);
            PRAGMA user_version = 1;
            "#,
        )
        .unwrap();
    }
    let rt_legacy = root_legacy.join("siv/runtime.toml");
    let orig_rt = fs::read_to_string(&rt_legacy).unwrap();
    fs::write(
        &rt_legacy,
        orig_rt.replace(
            "targets = [\"topology\"]",
            "targets = [\"topology_missing\"]",
        ),
    )
    .unwrap();
    let err = run_project(&RunOptions::new(&root_legacy))
        .expect_err("missing second target must fail before opening legacy DB");
    assert_eq!(err.exit_code, ExitCode::Error);
    assert!(err.message.contains("topology_missing"), "{}", err.message);
    {
        let conn = rusqlite::Connection::open(&legacy_db_path).unwrap();
        let ver: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        let legacy_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM raw_entities", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            ver, 1,
            "older-schema DB must NOT be rebuilt before target validation"
        );
        assert_eq!(legacy_rows, 1, "legacy rows must remain untouched");
    }
    // The reserved version must also be rejected by the global preflight, even
    // with no_cache. Opening this database would irreversibly rebuild it.
    fs::write(&rt_legacy, orig_rt).unwrap();
    let manifest = root_legacy
        .parent()
        .unwrap()
        .join("extractors/topology-json-extractor/siv.extractor.toml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)
            .unwrap()
            .replace("version = \"0.1.0\"", "version = \"manual\""),
    )
    .unwrap();
    let original_db = fs::read(&legacy_db_path).unwrap();
    for no_cache in [false, true] {
        let mut opts = RunOptions::new(&root_legacy);
        opts.no_cache = no_cache;
        let err = run_project(&opts).expect_err("reserved automatic version");
        assert_eq!(err.exit_code, ExitCode::Error);
        assert!(
            err.message.contains("reserved package.version 'manual'"),
            "{}",
            err.message
        );
        assert_eq!(fs::read(&legacy_db_path).unwrap(), original_db);
    }
    let _ = fs::remove_dir_all(root_legacy.parent().unwrap());

    // Part B: With an active v2 DB containing rows from an unconfigured extractor AND a pending
    // SQL edit, a missing second target must prevent BOTH unconfigured-extractor pruning AND the
    // SQL update; by contrast, a RUNTIME error in the second extractor (invalid JSON) keeps the
    // second extractor's cached rows intact while the first extractor's completed commit persists
    // (per-extractor runtime atomicity per ADR-012, not a cross-extractor runtime transaction).
    let root = golden_set_copy("preval_prune_and_runtime");
    assert_eq!(
        run_project(&RunOptions::new(&root)).unwrap().exit_code,
        ExitCode::Pass
    );
    let db_path = FactStore::default_db_path(&root);
    {
        let mut store = FactStore::open(&db_path).unwrap();
        let (recs, _) = siv_store::parse_jsonl(std::io::Cursor::new(concat!(
            r#"{"kind":"entity","id":"stale:1","type":"raw.Stale","attrs":{},"source_file":"stale.sql","line":1}"#,
            "\n",
            r#"{"kind":"relation","name":"raw.Stale.self","from":"stale:1","to":"stale:1","source_file":"stale.sql","line":2}"#,
        )))
        .unwrap();
        store
            .replace_scope_facts("removed-ext", "0.1.0", "stale", "h-stale", &recs)
            .unwrap();
    }

    let topo = "topology-json-extractor";
    let before_topo = stored_rows(&db_path, topo);
    let before_removed = stored_rows(&db_path, "removed-ext");
    assert!(before_removed.iter().all(|rows| rows.len() == 1));
    assert!(before_topo.iter().all(|rows| !rows.is_empty()));

    // 1. Missing target on second extractor: neither `removed-ext` pruning nor SQL edit persists.
    fs::write(
        root.join("db/migrations/099_new_table.sql"),
        "CREATE TABLE new_table (id BIGINT PRIMARY KEY, tenant_id TEXT NOT NULL);\n",
    )
    .unwrap();
    let rt_path = root.join("siv/runtime.toml");
    let rt_orig = fs::read_to_string(&rt_path).unwrap();
    fs::write(
        &rt_path,
        rt_orig.replace(
            "targets = [\"topology\"]",
            "targets = [\"topology_missing\"]",
        ),
    )
    .unwrap();
    let err = run_project(&RunOptions::new(&root)).expect_err("missing target fails closed");
    assert_eq!(err.exit_code, ExitCode::Error);
    {
        let store = FactStore::open(&db_path).unwrap();
        let ids: Vec<String> = store
            .load_all_entities()
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert!(
            ids.iter().any(|id| id == "stale:1"),
            "unconfigured extractor must NOT be pruned when pre-validation fails: {ids:?}"
        );
        assert!(
            !ids.iter().any(|id| id.contains("new_table")),
            "SQL edit must NOT persist when pre-validation fails: {ids:?}"
        );
    }

    // 1b. Preflight inventory/hash error on the second extractor (unreadable file or invalid
    //     `file_patterns` glob): neither `removed-ext` pruning nor SQL edit persists because
    //     `prepare_cli_extractor` completes across all extractors before opening SQLite.
    fs::write(&rt_path, &rt_orig).unwrap();
    let topo_manifest_path = root
        .parent()
        .unwrap()
        .join("extractors/topology-json-extractor/siv.extractor.toml");
    let topo_manifest_orig = fs::read_to_string(&topo_manifest_path).unwrap();
    fs::write(
        &topo_manifest_path,
        topo_manifest_orig.replace("\"**/*.json\"", "\"[unclosed\""),
    )
    .unwrap();
    let err = run_project(&RunOptions::new(&root)).expect_err("invalid glob fails in preflight");
    assert_eq!(err.exit_code, ExitCode::Error);
    assert!(err.message.contains("file_patterns"), "{}", err.message);
    {
        let store = FactStore::open(&db_path).unwrap();
        let ids: Vec<String> = store
            .load_all_entities()
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert!(
            ids.iter().any(|id| id == "stale:1"),
            "unconfigured extractor must NOT be pruned on glob preflight error: {ids:?}"
        );
        assert!(
            !ids.iter().any(|id| id.contains("new_table")),
            "SQL edit must NOT persist on glob preflight error: {ids:?}"
        );
    }
    fs::write(&topo_manifest_path, &topo_manifest_orig).unwrap();

    // 2. Runtime error in second extractor (valid target path, malformed JSON inside `worker.json`):
    //    pre-validation passes, `siv-extract-sql` commits `new_table`, then
    //    `topology-json-extractor` fails at runtime while keeping its own prior 3 entities AND
    //    unconfigured `removed-ext` rows intact (unconfigured extractors are only pruned after all
    //    active extractors succeed).
    fs::write(&rt_path, &rt_orig).unwrap();
    let topo_worker_orig = fs::read_to_string(root.join("topology/worker.json")).unwrap();
    fs::write(root.join("topology/worker.json"), "{ invalid json").unwrap();
    let err = run_project(&RunOptions::new(&root)).expect_err("invalid JSON fails at runtime");
    assert_eq!(err.exit_code, ExitCode::Error);
    assert!(
        err.message.contains("worker.json") && err.message.contains("JSON error:"),
        "{}",
        err.message
    );
    assert_eq!(stored_rows(&db_path, topo), before_topo);
    assert_eq!(stored_rows(&db_path, "removed-ext"), before_removed);
    let committed_sql = stored_rows(&db_path, "siv-extract-sql");
    assert!(
        FactStore::open(&db_path)
            .unwrap()
            .load_all_entities()
            .unwrap()
            .iter()
            .any(|e| e.id.contains("new_table"))
    );

    // Restoring `worker.json` lets all active extractors succeed and then prunes `removed-ext`.
    fs::write(root.join("topology/worker.json"), &topo_worker_orig).unwrap();
    let ok = run_project(&RunOptions::new(&root)).expect("retry succeeds");
    assert_eq!(ok.exit_code, ExitCode::Fail);
    assert_eq!(stored_rows(&db_path, topo), before_topo);
    assert_eq!(stored_rows(&db_path, "siv-extract-sql"), committed_sql);
    assert!(
        stored_rows(&db_path, "removed-ext")
            .iter()
            .all(Vec::is_empty)
    );

    let _ = fs::remove_dir_all(root.parent().unwrap());
}

fn python_upgrade_project(tag: &str) -> (PathBuf, PathBuf) {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let src = repo_root.join("examples/no-io-in-tx");
    let tmp_base = std::env::temp_dir().join(format!("siv_hist_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_base);
    let pkg_copy = tmp_base.join("no-io-in-tx");
    copy_dir(&src, &pkg_copy);
    let root = pkg_copy.join("example-project");

    std::fs::create_dir_all(root.join("siv/ingest")).unwrap();
    std::fs::write(
        root.join("siv/ingest/python-transactions.siv"),
        "metamodel other { entity Note {} }",
    )
    .unwrap();
    // Replace `app/` with a clean transaction at `app/ok.py` plus a violating transaction inside
    // `app/target/bad.py`: if a historical pre-generation cache omitted `app/target/`, the rule
    // would report a FALSE PASS (exit 0) instead of FAIL (exit 1).
    let _ = fs::remove_dir_all(root.join("app"));
    fs::create_dir_all(root.join("app/target")).unwrap();
    fs::write(
        root.join("app/ok.py"),
        "from django.db import transaction\n\ndef tx_clean(order):\n    with transaction.atomic():\n        order.save()\n",
    )
    .unwrap();
    fs::write(
        root.join("app/target/bad.py"),
        "import requests\nfrom django.db import transaction\n\ndef tx_violating(order):\n    with transaction.atomic():\n        order.save()\n        requests.post('https://hooks.example.test/orders', json={'id': order.id})\n",
    )
    .unwrap();

    (tmp_base, root)
}

#[test]
fn mixed_versions_keep_the_violating_hit_and_prune_only_retired_scopes() {
    use siv_store::{FactStore, ingest_jsonl};
    let (tmp, root) = python_upgrade_project("mixed");
    let rt = root.join("siv/runtime.toml");
    let ext = "python-transactions";
    let db = FactStore::default_db_path(&root);
    fs::create_dir(root.join("other")).unwrap();
    fs::write(root.join("other/clean.py"), "def clean():\n    return 0\n").unwrap();
    let mut opts = RunOptions::new(&root);
    let mut store = FactStore::open(&db).unwrap();
    let note = r#"{"kind":"entity","id":"manual:note","type":"other.Note","attrs":{},"source_file":"m","line":1}"#;
    ingest_jsonl(&mut store, std::io::Cursor::new(note), ext, "m").unwrap();

    for targets in [r#""app", "other""#, r#""other", "app""#] {
        fs::write(
            &rt,
            format!("[extractors.{ext}]\ntargets = [{targets}]\ntrusted = true\n"),
        )
        .unwrap();
        let clean = run_project(&opts).unwrap();
        assert_eq!(clean.exit_code, ExitCode::Fail);
        assert_eq!(clean.verdicts[0].findings.len(), 1);
        let expected = stored_rows(&db, ext);
        assert_eq!(expected[0].len(), 2);
        assert_eq!(
            FactStore::open_project(&root)
                .unwrap()
                .manual_scope_keys(ext)
                .unwrap(),
            ["m"]
        );
        // A partial API writer owns only "other". "app" remains a valid hit.
        store
            .replace_scope_facts(ext, "old", "other", "stale", &[])
            .unwrap();
        let prior = stored_rows(&db, ext);
        assert_eq!(prior[0].len(), 2);
        store
            .connection()
            .execute_batch(
                "
            CREATE TRIGGER keep_hit BEFORE DELETE ON cache_entries WHEN OLD.scope_key='app'
            BEGIN SELECT RAISE(ABORT, 'deleted app hit'); END;
            CREATE TRIGGER no_rewrite BEFORE INSERT ON cache_entries WHEN NEW.scope_key='app'
            BEGIN SELECT RAISE(ABORT, 'replaced app hit'); END;
            CREATE TRIGGER abort_refresh BEFORE INSERT ON cache_entries WHEN NEW.scope_key='other'
            BEGIN SELECT RAISE(ABORT, 'test rollback'); END;
        ",
            )
            .unwrap();
        let err = run_project(&opts).unwrap_err();
        assert!(err.message.contains("test rollback"), "{}", err.message);
        assert_eq!(stored_rows(&db, ext), prior);
        store
            .connection()
            .execute_batch("DROP TRIGGER abort_refresh")
            .unwrap();
        assert_same_verdicts(run_project(&opts).unwrap(), &clean);
        assert_eq!(stored_rows(&db, ext), expected);

        store
            .replace_scope_facts(ext, "old", "retired", "obsolete", &[])
            .unwrap();
        assert_same_verdicts(run_project(&opts).unwrap(), &clean);
        assert_eq!(stored_rows(&db, ext), expected);
        store
            .connection()
            .execute_batch("DROP TRIGGER keep_hit; DROP TRIGGER no_rewrite;")
            .unwrap();
        opts.no_cache = true;
        assert_same_verdicts(run_project(&opts).unwrap(), &clean);
        assert_eq!(stored_rows(&db, ext)[1..], expected[1..]);
        opts.no_cache = false;
    }
    drop(store);
    fs::remove_dir_all(tmp).unwrap();
}

// Opt in with the path of an already built 1c4789e CLI. No checkout or build in the test.
#[test]
#[ignore = "requires SIV_TEST_LEGACY_CLI pointing at the 1c4789e binary"]
fn previously_pruned_real_legacy_key_recovers_violation_then_hits() {
    let cli = std::env::var_os("SIV_TEST_LEGACY_CLI").expect("path to 1c4789e siv");
    let (tmp, root) = python_upgrade_project("legacy");
    // Exercise the old CLI with its own protocol, then migrate the complete
    // package to the current manifest and SDK before opening the legacy cache.
    let package = root
        .parent()
        .unwrap()
        .join("extractors/python-transactions");
    let manifest = package.join("siv.extractor.toml");
    let sdk = package.join("src/siv_extractor.py");
    // Baseline opt-in was added after this CLI. The seed must reach
    // extraction instead of failing to parse the updated rule.
    let rule = root.parent().unwrap().join("rules/no_io_in_tx.siv");
    let current_rule = fs::read_to_string(&rule).unwrap();
    fs::write(&rule, current_rule.replace("  allow baseline\n", "\n")).unwrap();
    let current_manifest = fs::read_to_string(&manifest).unwrap();
    let current_sdk = fs::read_to_string(&sdk).unwrap();
    fs::write(
        &manifest,
        current_manifest
            .replace("dependencies = []\n", "")
            .replace("per_target", "directory"),
    )
    .unwrap();
    fs::write(&sdk, current_sdk.replace("per_target", "directory")).unwrap();
    let run_old = |status| {
        let output = Command::new(&cli)
            .arg("--project")
            .arg(&root)
            .args(["--format", "json", "run", "--static"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(status),
            "legacy CLI output: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let db = siv_store::FactStore::default_db_path(&root);
    let rt = root.join("siv/runtime.toml");
    let original = fs::read_to_string(&rt).unwrap();
    fs::write(
        &rt,
        original.replace("[\"app\"]", "[\"app\", \"app/target\"]"),
    )
    .unwrap();
    run_old(1);
    let ext = "python-transactions";
    let seeded = stored_rows(&db, ext);
    assert_eq!(seeded[0].len(), 2);
    fs::write(&rt, original).unwrap();
    run_old(0);
    let pruned = stored_rows(&db, ext);
    assert_eq!(pruned[0], seeded[0][..1]);
    assert_eq!(pruned[1].len(), 1);
    assert!(pruned[2].is_empty());
    run_old(0);
    assert_eq!(stored_rows(&db, ext), pruned);
    fs::write(rule, current_rule).unwrap();
    fs::write(manifest, current_manifest).unwrap();
    fs::write(sdk, current_sdk).unwrap();

    let mut opts = RunOptions::new(&root);
    let upgraded = run_project(&opts).unwrap();
    assert_eq!(upgraded.exit_code, ExitCode::Fail);
    assert_eq!(upgraded.verdicts[0].entities_evaluated, Some(2));
    assert_eq!(upgraded.verdicts[0].findings.len(), 1);
    let refreshed = stored_rows(&db, ext);
    assert_ne!(pruned[0], refreshed[0]);
    // Every replacement writes cache_entries. Reject inserts to verify the hit.
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER forbid_refresh BEFORE INSERT ON cache_entries
        BEGIN SELECT RAISE(ABORT, 'unexpected refresh'); END;",
    )
    .unwrap();
    assert_same_verdicts(run_project(&opts).unwrap(), &upgraded);
    assert_eq!(stored_rows(&db, ext), refreshed);
    conn.execute_batch("DROP TRIGGER forbid_refresh").unwrap();
    drop(conn);
    opts.no_cache = true;
    assert_same_verdicts(run_project(&opts).unwrap(), &upgraded);
    assert_eq!(stored_rows(&db, ext)[1..], refreshed[1..]);
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn historical_upgrade_recovers_verdicts_and_coverage_and_guards_manual_collision_and_removed_extractors()
 {
    use siv_store::{CACHE_SCHEMA_VERSION, FactStore, ingest_jsonl, parse_jsonl};
    use std::io::Cursor;

    let snapshot = |store: &FactStore| {
        let cache = store
            .connection()
            .prepare("SELECT extractor_id, extractor_version, scope_key, content_hash FROM cache_entries ORDER BY 1, 2, 3")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<(String, String, String, String)>>>()
            .unwrap();
        (
            store.load_all_entities().unwrap(),
            store.load_all_relations().unwrap(),
            cache,
        )
    };

    let (tmp_base, root) = python_upgrade_project("verdicts");

    // 1. Force clean extraction and persist the reference rows for comparison.
    let mut cold_opts = RunOptions::new(&root);
    cold_opts.invalidate_cache = true;
    let clean_report = run_project(&cold_opts).expect("clean run");
    assert_eq!(clean_report.exit_code, ExitCode::Fail);
    assert_eq!(clean_report.verdicts.len(), 1);
    assert_eq!(clean_report.verdicts[0].status, VerdictStatus::Fail);
    assert!(
        clean_report.verdicts[0]
            .entities_evaluated
            .is_some_and(|n| n >= 2),
        "expected >= 2 evaluated entities/pairs, got {:?}",
        clean_report.verdicts[0].entities_evaluated
    );

    let db_path = FactStore::default_db_path(&root);
    let (clean_auto_ents, clean_auto_rels) = {
        let store = FactStore::open(&db_path).unwrap();
        (
            store.load_all_entities().unwrap(),
            store.load_all_relations().unwrap(),
        )
    };
    let ok_only_ents: Vec<_> = clean_auto_ents
        .iter()
        .filter(|e| e.source_file == "app/ok.py")
        .collect();
    assert!(!ok_only_ents.is_empty());

    // 2. Simulate the pre-generation `1c4789e`/`main` SQLite cache after `app/target` was already
    //    pruned: only `app/ok.py`'s facts remain under `("python-transactions", "0.3.0", "app")`
    //    with a pre-generation hash, PLUS a removed extractor `"removed-legacy-ext"` AND a manual
    //    scope `("python-transactions", "manual", "manual.jsonl")` on a distinct scope key.
    {
        let mut store = FactStore::open(&db_path).unwrap();
        let ok_only_records: Vec<siv_ir::fact::FactRecord> = ok_only_ents
            .iter()
            .map(|e| siv_ir::fact::FactRecord::Entity {
                id: e.id.clone(),
                fact_type: e.fact_type.clone(),
                attrs: e.attrs.clone(),
                source_file: e.source_file.clone(),
                line: e.line,
            })
            .collect();
        store
            .replace_scope_facts(
                "python-transactions",
                "0.3.0",
                "app",
                "pre-gen-1c4789e-incomplete-hash",
                &ok_only_records,
            )
            .unwrap();
        let (removed_recs, _) = parse_jsonl(Cursor::new(concat!(
            r#"{"kind":"entity","id":"legacy:dead","type":"py.Function","attrs":{},"source_file":"dead.py","line":1}"#,
            "\n",
            r#"{"kind":"relation","name":"py.Function.calls","from":"legacy:dead","to":"legacy:dead","source_file":"dead.py","line":2}"#,
        )))
        .unwrap();
        store
            .replace_scope_facts(
                "removed-legacy-ext",
                "0.1.0",
                "dead",
                "h-dead",
                &removed_recs,
            )
            .unwrap();
        ingest_jsonl(
            &mut store,
            Cursor::new(
                r#"{"kind":"entity","id":"manual:note","type":"other.Note","attrs":{},"source_file":"manual.jsonl","line":1}"#,
            ),
            "python-transactions",
            "manual.jsonl",
        )
        .unwrap();
    }

    // 3. Warm upgrade (`no_cache = false`) MUST refresh `"app"` atomically, recover exact FAIL
    //    verdict + coverage (2) + full entities/relations matching clean `--no-cache`, prune
    //    `"removed-legacy-ext"`, preserve `"manual.jsonl"`, and keep `CACHE_SCHEMA_VERSION == 2`.
    let upgraded_report = run_project(&RunOptions::new(&root)).expect("warm upgrade run");
    assert_eq!(upgraded_report.exit_code, ExitCode::Fail);
    assert_eq!(upgraded_report.verdicts, clean_report.verdicts);
    let upgraded = {
        let store = FactStore::open_project(&root).unwrap();
        let ver: i32 = store
            .connection()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, CACHE_SCHEMA_VERSION);
        let all_ents = store.load_all_entities().unwrap();
        assert!(
            all_ents.iter().any(|e| e.id == "manual:note"),
            "manual scope must survive upgrade"
        );
        assert!(
            !all_ents
                .iter()
                .any(|e| e.extractor_id == "removed-legacy-ext"),
            "removed extractor must be pruned"
        );
        let auto_ents: Vec<_> = all_ents
            .into_iter()
            .filter(|e| e.scope_key == "app")
            .collect();
        assert_eq!(auto_ents, clean_auto_ents);
        assert_eq!(store.load_all_relations().unwrap(), clean_auto_rels);
        let state = snapshot(&store);
        assert_eq!(state.2.len(), 2);
        assert!(state.2.iter().all(|row| row.0 == "python-transactions"));
        assert!(
            state
                .2
                .iter()
                .any(|row| row.1 == "manual" && row.2 == "manual.jsonl")
        );
        assert!(state.2.iter().any(|row| row.1 == "0.3.0"
            && row.2 == "app"
            && row.3 != "pre-gen-1c4789e-incomplete-hash"));
        state
    };

    // 4. Subsequent warm run keeps exact verdict, coverage, and facts.
    let warm_report = run_project(&RunOptions::new(&root)).expect("subsequent warm run");
    assert_eq!(warm_report.exit_code, ExitCode::Fail);
    assert!(warm_report.projection_skipped);
    assert_same_verdicts(warm_report, &clean_report);
    assert_eq!(snapshot(&FactStore::open_project(&root).unwrap()), upgraded);

    // 5. Historical exact manual/automatic collision on `("python-transactions", "app")` fails
    //    closed (exit 3) without altering any SQLite rows.
    let before_collision = {
        let store = FactStore::open(&db_path).unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO cache_entries (extractor_id, extractor_version, scope_key, content_hash) \
                 VALUES ('python-transactions', 'manual', 'app', 'h-manual-collision')",
                [],
            )
            .unwrap();
        snapshot(&store)
    };
    let err = run_project(&RunOptions::new(&root))
        .expect_err("exact manual/automatic scope collision must fail closed");
    assert_eq!(err.exit_code, ExitCode::Error);
    assert!(
        err.message.contains("Back up conflicting legacy stores"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("manual/automatic scope collision"),
        "{}",
        err.message
    );
    {
        let store = FactStore::open(&db_path).unwrap();
        assert_eq!(snapshot(&store), before_collision);
    }

    let _ = fs::remove_dir_all(&tmp_base);
}

/// Warm-cache benchmark behind the roadmap target "golden set warm-cache `siv run` < 100 ms".
///
/// Not part of the default run (wall-clock assertions are meaningless in an unoptimized build on
/// a shared CI machine). Run it with:
///
/// ```text
/// cargo test --release -p siv-runner --test run_project_tests -- --ignored --nocapture warm_run
/// ```
///
/// It asserts the 100 ms target on the best-of-N warm time of the configured golden set.
/// The default timeout rule is declarative only. To include WASM, build and activate the
/// optional checker before benchmarking and record the mode when comparing results.
/// Warm runs reuse extracted facts and successful consistency checks.
#[test]
#[ignore = "wall-clock benchmark: run with --release -- --ignored (see doc comment)"]
fn warm_run_benchmark() {
    fn best_warm_ms(root: &Path) -> f64 {
        let opts = RunOptions::new(root);
        run_project(&opts).expect("cold run"); // populate the Fact Store
        (0..7)
            .map(|_| {
                let t = std::time::Instant::now();
                run_project(&opts).expect("warm run");
                t.elapsed().as_secs_f64() * 1000.0
            })
            .fold(f64::INFINITY, f64::min)
    }

    let full = golden_set_copy("bench_full");
    let ms = best_warm_ms(&full);
    println!("warm run, full golden set: {ms:.1} ms");
    assert!(ms < 100.0, "warm run took {ms:.1} ms (target < 100 ms)");
}

/// Every row of every Fact Store table, whichever extractor owns it.
fn all_stored_rows(db: &Path) -> [Vec<Vec<rusqlite::types::Value>>; 3] {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .unwrap();
    [
        ("cache_entries", "1,2,3,4"),
        ("raw_entities", "1,2,3,4,5,6,7"),
        ("raw_relations", "1,2,3,4,5,6,7"),
    ]
    .map(|(table, order)| {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
            .unwrap();
        let n = stmt.column_count();
        stmt.query_map([], |row| (0..n).map(|i| row.get(i)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    })
}

/// ADR-012: the preflight resolves every extractor's executable before SQLite is opened. With the
/// second extractor's program missing, the first one must not commit its pending edit and the
/// unconfigured extractor must not be pruned: every stored row stays as it was.
fn assert_missing_executable_leaves_facts_untouched(tag: &str, no_cache: bool) {
    use siv_store::FactStore;

    let root = golden_set_copy(tag);
    assert_eq!(
        run_project(&RunOptions::new(&root)).unwrap().exit_code,
        ExitCode::Pass
    );
    let db_path = FactStore::default_db_path(&root);
    {
        let mut store = FactStore::open(&db_path).unwrap();
        let (recs, _) = siv_store::parse_jsonl(std::io::Cursor::new(
            r#"{"kind":"entity","id":"stale:1","type":"raw.Stale","attrs":{},"source_file":"stale.sql","line":1}"#,
        ))
        .unwrap();
        store
            .replace_scope_facts("removed-ext", "0.1.0", "stale", "h-stale", &recs)
            .unwrap();
    }
    let before = all_stored_rows(&db_path);
    assert!(before.iter().all(|rows| !rows.is_empty()));

    fs::write(
        root.join("db/migrations/099_should_not_persist.sql"),
        "CREATE TABLE should_not_persist (id BIGINT PRIMARY KEY, tenant_id TEXT NOT NULL);\n",
    )
    .unwrap();
    // An absolute path inside this fixture, so no `PATH` entry can ever provide the program.
    let scratch = root.parent().unwrap();
    let program = scratch.join("absent/siv-missing-extractor");
    assert!(program.is_absolute() && !program.exists());
    let manifest_path = scratch.join("extractors/topology-json-extractor/siv.extractor.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    let missing = manifest.replace(
        "command = [\"python3\"",
        &format!("command = [\"{}\"", program.display()),
    );
    assert_ne!(manifest, missing);
    fs::write(&manifest_path, missing).unwrap();

    let mut opts = RunOptions::new(&root);
    opts.no_cache = no_cache;
    let err = run_project(&opts).expect_err("the extractor's program does not exist");
    assert_eq!(err.exit_code, ExitCode::Error);
    assert!(
        err.message.contains(&program.display().to_string()),
        "{}",
        err.message
    );
    assert_eq!(all_stored_rows(&db_path), before);

    let _ = fs::remove_dir_all(scratch);
}

#[test]
fn missing_extractor_executable_leaves_facts_untouched_with_cache() {
    assert_missing_executable_leaves_facts_untouched("missing_exe_cache", false);
}

#[test]
fn missing_extractor_executable_leaves_facts_untouched_with_no_cache() {
    assert_missing_executable_leaves_facts_untouched("missing_exe_no_cache", true);
}

#[test]
fn per_file_profile_counts_only_changed_and_removed_scopes() {
    let root = golden_set_copy("profile_incremental");
    // Exercise the batched hash path and verify the same full verdict after a small edit.
    for i in 3..300 {
        fs::write(
            root.join(format!("topology/w{i}.json")),
            format!(r#"{{"kind":"Deployment","name":"w{i}","tier":"worker","timeout_ms":1000}}"#),
        )
        .unwrap();
    }
    let opts = RunOptions::new(&root);
    let profile = || {
        let report = siv_runner::run_project_profiled(&opts).unwrap();
        let profile = report.profile.unwrap();
        assert_eq!(profile.rules.len(), report.verdicts.len());
        profile
            .extractors
            .into_iter()
            .find(|x| x.name == "topology-json-extractor")
            .unwrap()
    };
    let first = profile();
    assert_eq!(
        (first.files, first.scopes_extracted, first.cache_hits),
        (300, 300, 0)
    );
    let worker = root.join("topology/worker.json");
    fs::write(&worker, fs::read_to_string(&worker).unwrap() + "\n").unwrap();
    let edit = profile();
    assert_eq!(
        (edit.cache_hits, edit.scopes_extracted, edit.scopes_removed),
        (299, 1, 0)
    );
    assert_eq!(edit.entities_written, 1);
    // Removing an independent scope keeps the graph valid for profiling.
    fs::remove_file(root.join("topology/w3.json")).unwrap();
    let removed = profile();
    assert_eq!(
        (
            removed.cache_hits,
            removed.scopes_extracted,
            removed.scopes_removed
        ),
        (299, 0, 1)
    );
    // --no-cache skips the executable digest, so compare only after the warm sequence.
    let mut forced = opts.clone();
    forced.no_cache = true;
    let mut cached = run_project(&opts).unwrap();
    let fresh = run_project(&forced).unwrap();
    assert!(cached.l1.cache_hit && !fresh.l1.cache_hit);
    cached.l1.cache_hit = false;
    clear_verification_provenance(&mut cached);
    assert_eq!(cached, fresh);

    // Removing the referenced scope invalidates a cached edge. There must
    // be no partial profile or verdict on either path.
    fs::remove_file(worker).unwrap();
    for options in [&opts, &forced] {
        let err = siv_runner::run_project_profiled(options).unwrap_err();
        assert_eq!(err.phase, "binding");
        assert!(err.message.contains("topology:billing-worker"), "{err:?}");
    }
    fs::remove_dir_all(root.parent().unwrap()).unwrap();
}

#[test]
fn byte_fingerprints_follow_the_worktree_even_after_partial_staging() {
    let root = golden_set_copy("git_inputs");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "core.autocrlf", "false"]);
    git(&["add", "-f", "--", "topology", "db/migrations/001_init.sql"]);
    let opts = RunOptions::new(&root);
    let run = || {
        let mut report = siv_runner::run_project_profiled(&opts).unwrap();
        let profile = report.profile.take().unwrap();
        clear_verification_provenance(&mut report);
        let stats = |pkg: &str| {
            let x = profile.extractors.iter().find(|e| e.name == pkg).unwrap();
            assert_eq!(x.git_fingerprints, 0);
            x.scopes_extracted
        };
        (
            report,
            stats("topology-json-extractor"),
            stats("siv-extract-sql"),
        )
    };
    let (mut clean, first, sql) = run();
    assert_eq!(clean.exit_code, ExitCode::Pass);
    assert_eq!((first, sql), (3, 1));
    // All of the following edits change only facts. The first run
    // computed consistency, every later cached run reuses that result.
    assert!(!clean.l1.cache_hit);
    clean.l1.cache_hit = true;
    assert_eq!(run(), (clean.clone(), 0, 0));

    let worker = root.join("topology/worker.json");
    let original = fs::read_to_string(&worker).unwrap();
    let failing = original.replace("1000", "5000");
    fs::write(&worker, &failing).unwrap();
    git(&["add", "topology/worker.json"]);
    let (staged, stats, _) = run();
    assert_eq!(staged.exit_code, ExitCode::Fail);
    assert_eq!(stats, 1);

    // Equal-length writes on the same path, including two different
    // worktree versions while Git still lists only one modified path.
    fs::write(&worker, &original).unwrap();
    assert_eq!(run(), (clean.clone(), 1, 0));
    assert_eq!(run(), (clean.clone(), 0, 0));
    fs::write(&worker, original.replace("1000", "6000")).unwrap();
    let (dirty, stats, _) = run();
    assert_eq!(dirty.exit_code, ExitCode::Fail);
    assert_eq!(stats, 1);

    // Directory hashes change with the bytes, even while untracked. Staging alone is a hit.
    let migration = root.join("db/migrations/002_customers.sql");
    let sql = fs::read_to_string(&migration).unwrap();
    fs::write(&migration, sql + "\n-- extra\n").unwrap();
    assert_eq!(run().2, 1);
    git(&["add", "db/migrations/002_customers.sql"]);
    assert_eq!(run().2, 0);

    let mut full = opts.clone();
    full.no_cache = true;
    let mut forced = siv_runner::run_project_profiled(&full).unwrap();
    assert!(
        forced
            .profile
            .take()
            .unwrap()
            .extractors
            .iter()
            .all(|e| e.git_fingerprints == 0)
    );
    assert!(!forced.l1.cache_hit && dirty.l1.cache_hit);
    forced.l1.cache_hit = true;
    assert_eq!(forced, dirty);
    fs::remove_dir_all(root.parent().unwrap()).unwrap();
}

fn assert_reuse(opts: &RunOptions, hits: usize, skipped: bool) -> siv_ir::verdict::GuaranteeReport {
    let mut result = run_project_profiled(opts).unwrap();
    let timing = result.profile.take().unwrap();
    assert_eq!(timing.projection_skipped, skipped, "{timing:?}");
    assert_eq!(
        timing.rules.iter().filter(|r| r.cache_hit).count(),
        hits,
        "{timing:?}"
    );
    assert!(
        timing
            .rules
            .iter()
            .filter(|r| r.cache_hit)
            .all(|r| r.sql_ms.is_empty())
    );
    assert_eq!(result.projection_skipped, skipped);
    assert_eq!(
        result
            .verdicts
            .iter()
            .flat_map(|v| &v.backends)
            .filter(|b| b.cache_hit)
            .count(),
        hits
    );
    clear_verification_provenance(&mut result);
    result.l1.cache_hit = false;
    result
}

#[test]
fn verification_reuse_respects_both_cache_flags_and_validates_the_payload() {
    let root = golden_set_copy("reuse");
    let mut opts = RunOptions::new(&root);
    let cold = assert_reuse(&opts, 0, false);
    assert_eq!(cold, assert_reuse(&opts, 4, true));
    opts.no_cache = true;
    assert_eq!(cold, assert_reuse(&opts, 0, false));
    opts.no_cache = false;
    assert_eq!(cold, assert_reuse(&opts, 4, true));
    opts.invalidate_cache = true;
    assert_eq!(cold, assert_reuse(&opts, 0, false));
    opts.invalidate_cache = false;
    assert_eq!(cold, assert_reuse(&opts, 4, true));
    opts.invalidate_cache = true;
    opts.no_cache = true;
    assert_eq!(cold, assert_reuse(&opts, 0, false));
    opts.invalidate_cache = false;
    opts.no_cache = false;
    assert_eq!(cold, assert_reuse(&opts, 0, false));
    for sql in [
        "UPDATE verification SET digest='broken'",
        "UPDATE verification SET payload=x'7b'",
    ] {
        let db = rusqlite::Connection::open(siv_store::FactStore::default_db_path(&root)).unwrap();
        assert_eq!(db.execute(sql, []).unwrap(), 1);
        drop(db);
        assert_eq!(cold, assert_reuse(&opts, 0, false));
        assert_eq!(cold, assert_reuse(&opts, 4, true));
    }
}

#[test]
fn reuse_rechecks_the_current_exceptions_even_when_replaying_violations() {
    let root = golden_set_copy("reuse_policy");
    let opts = RunOptions::new(&root);
    let path = root.join("topology/worker.json");
    fs::write(
        &path,
        fs::read_to_string(&path).unwrap().replace("1000", "6000"),
    )
    .unwrap();
    let failed = assert_reuse(&opts, 0, false);
    assert_eq!(failed.exit_code, ExitCode::Fail);
    assert_eq!(failed, assert_reuse(&opts, 4, true));
    let v = failed
        .verdicts
        .iter()
        .find(|v| v.status == VerdictStatus::Fail)
        .unwrap();
    let policy = root.join("siv/exceptions.siv");
    let original = fs::read_to_string(&policy).unwrap();
    fs::write(
        &policy,
        format!(
            r#"exceptions acme_billing {{
      except known on {} fingerprint "{}" because "Under review"
    }}"#,
            v.rule, v.findings[0].fingerprint
        ),
    )
    .unwrap();
    let exempted = assert_reuse(&opts, 4, true);
    assert_eq!(exempted.exit_code, ExitCode::Pass);
    assert_eq!(exempted.exempted_violations, 1);
    fs::write(policy, original).unwrap();
    assert_eq!(failed, assert_reuse(&opts, 4, true));
}

#[test]
fn manually_changed_locations_and_damaged_raw_facts_cannot_hit_a_valid_receipt() {
    let root = golden_set_copy("reuse_rows");
    let opts = RunOptions::new(&root);
    let cold = assert_reuse(&opts, 0, false);
    assert_eq!(cold, assert_reuse(&opts, 4, true));
    let db = rusqlite::Connection::open(siv_store::FactStore::default_db_path(&root)).unwrap();
    for sql in [
        "UPDATE raw_entities SET line=line+1 WHERE fact_type='topology.Deployment'",
        "UPDATE raw_relations SET source_file=source_file||'.moved' WHERE extractor_id='topology-json-extractor'",
    ] {
        assert!(db.execute(sql, []).unwrap() > 0);
        assert_reuse(&opts, 3, false);
        assert_reuse(&opts, 4, true);
    }
    assert!(
        db.execute("UPDATE raw_entities SET attrs_json='{'", [])
            .unwrap()
            > 0
    );
    match run_project_profiled(&opts) {
        Err(_) => {}
        Ok(report) => {
            assert!(!report.profile.unwrap().projection_skipped);
            assert_eq!(report.exit_code, ExitCode::Error);
        }
    }
}

#[test]
fn profile_distinguishes_discarded_hits_from_rules_blocked_by_bad_data() {
    let root = golden_set_copy("reuse_dq");
    let opts = RunOptions::new(&root);
    let binder = root.join("services/billing/siv.binder.siv");
    fs::write(
        &binder,
        fs::read_to_string(&binder)
            .unwrap()
            .replace(r#"tier == "worker""#, "timeout_ms + 1 > 0"),
    )
    .unwrap();
    let cold = assert_reuse(&opts, 0, false);
    assert_eq!(cold, assert_reuse(&opts, 4, true));

    // A detached deployment overflows the binder filter. Its own rule is
    // blocked and the three unrelated rules must evaluate again.
    let extra = root.join("topology/extra.json");
    fs::write(
        &extra,
        r#"{"kind":"Deployment","name":"extra","tier":"worker","timeout_ms":9223372036854775807}"#,
    )
    .unwrap();
    let result = run_project_profiled(&opts).unwrap();
    assert_eq!(result.exit_code, ExitCode::Error);
    let profile = result.profile.unwrap();
    assert!(!profile.projection_skipped);
    assert_eq!(profile.rules.len(), 4);
    for row in &profile.rules {
        assert!(!row.cache_hit);
        if row.rule == "timeout_chain.ordered" {
            assert_eq!(row.cache_reason, Some(CacheReason::NotEvaluated));
            assert!(row.sql_ms.is_empty());
        } else {
            assert_eq!(row.cache_reason, Some(CacheReason::ProjectionInvalid));
            assert!(!row.sql_ms.is_empty());
        }
    }
    fs::remove_file(extra).unwrap();
    assert_eq!(cold, assert_reuse(&opts, 4, true));
}

#[test]
fn changing_only_a_rule_parameter_requires_its_own_evaluation() {
    let root = golden_set_copy("reuse_params");
    let mut opts = RunOptions::new(&root);
    assert_reuse(&opts, 0, false);
    let policy = root.join("siv/ruleset.siv");
    fs::write(
        &policy,
        fs::read_to_string(&policy)
            .unwrap()
            .replace("org_id", "other_column"),
    )
    .unwrap();
    let changed = assert_reuse(&opts, 3, false);
    assert_eq!(changed.exit_code, ExitCode::Fail);
    assert_eq!(changed, assert_reuse(&opts, 4, true));
    opts.no_cache = true;
    assert_eq!(changed, assert_reuse(&opts, 0, false));
}

#[test]
fn a_subset_and_a_chained_relation_invalidate_only_their_consumers() {
    let root = golden_set_copy("reuse_chain");
    let mm = root.join("../packages/timeout-chain/metamodel.siv");
    fs::write(&mm, fs::read_to_string(&mm).unwrap().replace(
        "relation Gateway.fronts(Worker)",
        "subset Scheduled of Worker\n  relation Gateway.calls(Worker)\n  relation Gateway.routes(Worker)\n  relation Gateway.fronts(Worker)"
    )).unwrap();
    let binder = root.join("services/billing/siv.binder.siv");
    fs::write(&binder, fs::read_to_string(&binder).unwrap()
        .replace("as ServiceBoundary.Worker","as ServiceBoundary.Scheduled")
        .replace("as ServiceBoundary.Gateway.fronts",
            "as ServiceBoundary.Gateway.calls\n  bind relation ServiceBoundary.Gateway.routes as ServiceBoundary.Gateway.fronts\n  bind relation ServiceBoundary.Gateway.calls as ServiceBoundary.Gateway.routes")
    ).unwrap();

    let mut opts = RunOptions::new(&root);
    let cold = assert_reuse(&opts, 0, false);
    assert_eq!(cold, assert_reuse(&opts, 4, true));
    let worker = root.join("topology/worker.json");
    let original = fs::read_to_string(&worker).unwrap();
    // Changing an input byte but no facts is an extraction miss and an SQL hit.
    fs::write(&worker, format!("{original}\n")).unwrap();
    assert_eq!(cold, assert_reuse(&opts, 4, true));
    fs::write(&worker, original.replace("1000", "6000")).unwrap();
    let failed = assert_reuse(&opts, 3, false);
    assert_eq!(failed.exit_code, ExitCode::Fail);
    assert!(
        failed
            .verdicts
            .iter()
            .any(|v| v.rule == "timeout_chain.ordered" && v.status == VerdictStatus::Fail)
    );
    let gateway = root.join("topology/gateway.json");
    let original = fs::read_to_string(&gateway).unwrap();
    let mut offline: serde_json::Value = serde_json::from_str(&original).unwrap();
    offline.as_object_mut().unwrap().remove("fronts").unwrap();
    fs::write(&gateway, serde_json::to_vec(&offline).unwrap()).unwrap();
    let without = assert_reuse(&opts, 3, false);
    assert_eq!(without.exit_code, ExitCode::Pass);
    opts.no_cache = true;
    assert_eq!(without, assert_reuse(&opts, 0, false));
    opts.no_cache = false;
    fs::write(&gateway, &original).unwrap();
    assert_eq!(failed, assert_reuse(&opts, 3, false));
    opts.no_cache = true;
    assert_eq!(failed, assert_reuse(&opts, 0, false));

    // A different consumer's invalid graph must still abort the whole run.
    opts.no_cache = false;
    fs::remove_file(worker).unwrap();
    assert_eq!(
        run_project_profiled(&opts).unwrap_err().exit_code,
        ExitCode::Error
    );
}
