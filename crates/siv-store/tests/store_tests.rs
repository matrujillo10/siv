use siv_store::{
    CACHE_SCHEMA_VERSION, FactStore, StoreError, compute_dir_hash, compute_file_hash, ingest_jsonl,
};
use std::io::Cursor;

#[test]
fn ingest_validates_optional_fact_ir_schema_version_header() {
    let mut store = FactStore::open_in_memory().unwrap();

    let valid = r#"
{"kind":"header","schema_version":1}
{"kind":"entity","id":"tbl:invoices","type":"postgres.Table","attrs":{"name":"invoices"},"source_file":"db/001.sql","line":1}
"#;
    let st = ingest_jsonl(&mut store, Cursor::new(valid), "sql", "db/001.sql").unwrap();
    assert_eq!(st.entities, 1);
    assert_eq!(st.relations, 0);

    let unsupported = r#"{"kind":"header","schema_version":99}"#;
    let err = ingest_jsonl(&mut store, Cursor::new(unsupported), "sql", "db/001.sql").unwrap_err();
    assert!(matches!(
        err,
        StoreError::UnsupportedSchemaVersion {
            found: 99,
            supported: 1,
            ..
        }
    ));
}

#[test]
fn ingest_jsonl_and_incremental_replace_scope() {
    let mut store = FactStore::open_in_memory().unwrap();

    let jsonl1 = r#"
{"kind":"entity","id":"tbl:invoices","type":"postgres.Table","attrs":{"name":"invoices","schema":"public"},"source_file":"db/001.sql","line":1}
{"kind":"entity","id":"col:invoices.org_id","type":"DataModel.Column","attrs":{"name":"org_id","indexed":true},"source_file":"db/001.sql","line":2}
{"kind":"relation","name":"Table.has","from":"tbl:invoices","to":"col:invoices.org_id","source_file":"db/001.sql","line":2}
"#;
    let st1 = ingest_jsonl(&mut store, Cursor::new(jsonl1), "sql", "db/001.sql").unwrap();
    assert_eq!(st1.entities, 2);
    assert_eq!(st1.relations, 1);
    assert_eq!(store.load_all_entities().unwrap().len(), 2);

    // Re-ingesting the same scope surgically replaces stale entities for that scope
    let jsonl2 = r#"
{"kind":"entity","id":"tbl:orders","type":"postgres.Table","attrs":{"name":"orders","schema":"public"},"source_file":"db/001.sql","line":1}
"#;
    let st2 = ingest_jsonl(&mut store, Cursor::new(jsonl2), "sql", "db/001.sql").unwrap();
    assert_eq!(st2.entities, 1);
    let entities = store.load_all_entities().unwrap();
    assert_eq!(entities.len(), 1);
    assert_eq!(entities[0].id, "tbl:orders");
}

#[test]
fn file_and_directory_hashes_detect_changes() {
    let dir = std::env::temp_dir().join(format!("siv_hash_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f1 = dir.join("001.sql");
    let f2 = dir.join("002.sql");
    std::fs::write(&f1, "CREATE TABLE a (id INT);").unwrap();
    std::fs::write(&f2, "CREATE TABLE b (id INT);").unwrap();

    let h_file_1 = compute_file_hash(&f1).unwrap();
    let h_dir_1 = compute_dir_hash(&dir).unwrap();

    std::fs::write(&f2, "CREATE TABLE b (id INT, org_id TEXT);").unwrap();
    let h_file_2 = compute_file_hash(&f1).unwrap();
    let h_dir_2 = compute_dir_hash(&dir).unwrap();

    assert_eq!(h_file_1, h_file_2, "unchanged file hash must be identical");
    assert_ne!(
        h_dir_1, h_dir_2,
        "directory hash must change when any file changes"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn filtered_dir_hash_ignores_non_matching_files() {
    use siv_store::{compute_dir_hash_filtered, matches_file_patterns};

    let dir = std::env::temp_dir().join(format!("siv_pat_hash_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("001.sql"), "CREATE TABLE a (id INT);").unwrap();
    std::fs::write(dir.join("sub/002.sql"), "CREATE TABLE b (id INT);").unwrap();
    std::fs::write(dir.join("README.md"), "initial notes").unwrap();

    let patterns = vec!["**/*.sql".to_string()];
    assert!(matches_file_patterns("001.sql", &patterns));
    assert!(matches_file_patterns("sub/002.sql", &patterns));
    assert!(!matches_file_patterns("README.md", &patterns));

    let h1 = compute_dir_hash_filtered(&dir, &patterns).unwrap();
    std::fs::write(
        dir.join("README.md"),
        "edited notes — should not bust SQL cache",
    )
    .unwrap();
    let h2 = compute_dir_hash_filtered(&dir, &patterns).unwrap();
    assert_eq!(
        h1, h2,
        "editing README.md must not invalidate **/*.sql cache hash"
    );

    std::fs::write(
        dir.join("sub/002.sql"),
        "CREATE TABLE b (id INT, org_id TEXT);",
    )
    .unwrap();
    let h3 = compute_dir_hash_filtered(&dir, &patterns).unwrap();
    assert_ne!(h2, h3, "editing a matching .sql file must change the hash");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn loading_entities_keeps_the_first_scope_and_checks_every_duplicate() {
    let store = FactStore::open_in_memory().unwrap();
    // Insert out of order to exercise the loader independently of write-side validation.
    store.connection().execute_batch(
        "INSERT INTO raw_entities (extractor_id,scope_key,id,fact_type,attrs_json,source_file,line)
         VALUES ('x','c','id','Thing','{}','c',3), ('x','a','id','Thing','{}','a',1),
                ('y','a','id','Other','{}','a',1), ('x','b','id','Thing','{}','b',2);"
    ).unwrap();
    let entities = store.load_all_entities().unwrap();
    assert_eq!(entities.len(), 2);
    assert_eq!(entities[0].source_file, "a");
    assert_eq!(entities[1].extractor_id, "y");
    store
        .connection()
        .execute_batch("UPDATE raw_entities SET attrs_json='{ }' WHERE scope_key='c';")
        .unwrap();
    assert!(matches!(
        store.load_all_entities(),
        Err(StoreError::EntityIdCollision { scope_a, scope_b, .. })
            if scope_a == "a" && scope_b == "c"
    ));
}

#[test]
fn scope_keyed_pk_preserves_other_scopes_and_detects_payload_collisions() {
    let mut store = FactStore::open_in_memory().unwrap();

    // Two scopes emit the same entity ID with identical payload: pruning one keeps the other!
    let same_a = r#"{"kind":"entity","id":"k8s:worker","type":"k8s.Service","attrs":{"tier":"worker"},"source_file":"k8s/worker.yaml","line":1}"#;
    let same_b = r#"{"kind":"entity","id":"k8s:worker","type":"k8s.Service","attrs":{"tier":"worker"},"source_file":"k8s/zz-dup.yaml","line":1}"#;
    let (r_a, _) = siv_store::parse_jsonl(Cursor::new(same_a)).unwrap();
    let (r_b, _) = siv_store::parse_jsonl(Cursor::new(same_b)).unwrap();
    store
        .replace_scope_facts("yaml", "0.1.0", "k8s/worker.yaml", "h1", &r_a)
        .unwrap();
    store
        .replace_scope_facts("yaml", "0.1.0", "k8s/zz-dup.yaml", "h2", &r_b)
        .unwrap();
    assert_eq!(store.load_all_entities().unwrap().len(), 1);

    // Prune `k8s/zz-dup.yaml`: `k8s:worker` from `k8s/worker.yaml` MUST remain intact!
    store
        .prune_missing_scopes("yaml", "0.1.0", &["k8s/worker.yaml".to_string()])
        .unwrap();
    let remaining = store.load_all_entities().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].scope_key, "k8s/worker.yaml");

    // Different payload for same ID across two scopes MUST fail closed at ingest time
    let conflict_b = r#"{"kind":"entity","id":"k8s:worker","type":"k8s.Service","attrs":{"tier":"gateway"},"source_file":"k8s/zz-svc.yaml","line":1}"#;
    let (r_conflict, _) = siv_store::parse_jsonl(Cursor::new(conflict_b)).unwrap();
    let err = store
        .replace_scope_facts("yaml", "0.1.0", "k8s/zz-svc.yaml", "h3", &r_conflict)
        .expect_err("conflicting payloads for same ID across scopes must error on ingest");
    assert!(
        matches!(err, StoreError::EntityIdCollision { .. }),
        "expected EntityIdCollision, got: {err:?}"
    );

    for expected in [
        "k8s/worker.yaml:1",
        "k8s/zz-svc.yaml:1",
        "changed attributes: tier",
    ] {
        assert!(err.to_string().contains(expected), "{err}");
    }
    assert!(!err.to_string().contains("gateway"));

    // Different payload for same ID within the SAME scope MUST fail with DuplicateEntityInScope
    let dup_same_scope = concat!(
        "{\"kind\":\"entity\",\"id\":\"k8s:dup\",\"type\":\"k8s.Service\",\"attrs\":{\"tier\":\"worker\"},\"source_file\":\"k8s/dup.yaml\",\"line\":1}\n",
        "{\"kind\":\"entity\",\"id\":\"k8s:dup\",\"type\":\"k8s.Service\",\"attrs\":{\"tier\":\"gateway\"},\"source_file\":\"k8s/dup.yaml\",\"line\":5}\n",
    );
    let (r_dup, _) = siv_store::parse_jsonl(Cursor::new(dup_same_scope)).unwrap();
    let err_same = store
        .replace_scope_facts("yaml", "0.1.0", "k8s/dup.yaml", "h4", &r_dup)
        .expect_err("conflicting duplicate IDs within one scope must error on ingest");
    assert!(
        matches!(err_same, StoreError::DuplicateEntityInScope { .. }),
        "expected DuplicateEntityInScope, got: {err_same:?}"
    );
    assert!(
        err_same.to_string().contains("k8s/dup.yaml:1")
            && err_same.to_string().contains("k8s/dup.yaml:5"),
        "expected both locations in error message, got: {err_same}"
    );

    assert!(err_same.to_string().contains("changed attributes: tier"));
    assert!(!err_same.to_string().contains("gateway"));

    // Moving an entity (with modified payload) between two already-cached scopes MUST succeed atomically
    let gw_v1 = r#"{"kind":"entity","id":"k8s:gw","type":"k8s.Service","attrs":{"timeout_ms":3000},"source_file":"k8s/z-gw.yaml","line":1}"#;
    let worker_v1 = r#"{"kind":"entity","id":"k8s:worker","type":"k8s.Service","attrs":{"tier":"worker"},"source_file":"k8s/worker.yaml","line":1}"#;
    let (r_gw1, _) = siv_store::parse_jsonl(Cursor::new(gw_v1)).unwrap();
    let (r_w1, _) = siv_store::parse_jsonl(Cursor::new(worker_v1)).unwrap();
    store
        .replace_scopes_batch(
            "yaml",
            "0.1.0",
            &[
                ("k8s/worker.yaml", "hw1", &r_w1),
                ("k8s/z-gw.yaml", "hg1", &r_gw1),
            ],
        )
        .unwrap();

    // Now move `k8s:gw` (timeout 4000) into `k8s/worker.yaml`, and replace `k8s/z-gw.yaml` with `k8s:other`
    let worker_v2 = concat!(
        "{\"kind\":\"entity\",\"id\":\"k8s:worker\",\"type\":\"k8s.Service\",\"attrs\":{\"tier\":\"worker\"},\"source_file\":\"k8s/worker.yaml\",\"line\":1}\n",
        "{\"kind\":\"entity\",\"id\":\"k8s:gw\",\"type\":\"k8s.Service\",\"attrs\":{\"timeout_ms\":4000},\"source_file\":\"k8s/worker.yaml\",\"line\":6}\n",
    );
    let other_v2 = r#"{"kind":"entity","id":"k8s:other","type":"k8s.Service","attrs":{"timeout_ms":5000},"source_file":"k8s/z-gw.yaml","line":1}"#;
    let (r_w2, _) = siv_store::parse_jsonl(Cursor::new(worker_v2)).unwrap();
    let (r_o2, _) = siv_store::parse_jsonl(Cursor::new(other_v2)).unwrap();
    store
        .replace_scopes_batch(
            "yaml",
            "0.1.0",
            &[
                ("k8s/worker.yaml", "hw2", &r_w2),
                ("k8s/z-gw.yaml", "hg2", &r_o2),
            ],
        )
        .expect("moving an entity with modified payload between dirty scopes must not collide");
    let moved = store
        .load_all_entities()
        .unwrap()
        .into_iter()
        .find(|e| e.id == "k8s:gw")
        .expect("k8s:gw should exist after move");
    assert_eq!(moved.scope_key, "k8s/worker.yaml");
    assert_eq!(moved.attrs["timeout_ms"], 4000);
}

#[test]
fn version_bump_and_unconfigured_extractor_pruning_preserve_manual_scopes_even_with_shared_id() {
    let mut store = FactStore::open_in_memory().unwrap();
    let rec = r#"{"kind":"entity","id":"k8s:ingress","type":"k8s.Service","attrs":{},"source_file":"k8s/ingress.yaml","line":1}"#;
    let (recs, _) = siv_store::parse_jsonl(Cursor::new(rec)).unwrap();
    store
        .replace_scope_facts("yaml", "0.1.0", "k8s/ingress.yaml", "h1", &recs)
        .unwrap();
    // Manual ingest under the SAME extractor_id ("yaml") must survive both version bumps and pruning
    let manual = r#"{"kind":"entity","id":"k8s:manual-extra","type":"k8s.Service","attrs":{},"source_file":"extra.jsonl","line":1}"#;
    ingest_jsonl(&mut store, Cursor::new(manual), "yaml", "extra.jsonl").unwrap();

    // Bumping extractor version to 0.2.0 clears 0.1.0 CLI rows while keeping manual scope intact
    store.prune_missing_scopes("yaml", "0.2.0", &[]).unwrap();
    let ents = store.load_all_entities().unwrap();
    assert_eq!(ents.len(), 1);
    assert_eq!(ents[0].id, "k8s:manual-extra");

    // Re-add CLI extractor and verify prune_unconfigured_extractors removes only non-manual scopes
    store
        .replace_scope_facts("yaml", "0.2.0", "k8s/ingress.yaml", "h2", &recs)
        .unwrap();
    store.prune_unconfigured_extractors(&[]).unwrap();
    let ents2 = store.load_all_entities().unwrap();
    assert_eq!(ents2.len(), 1);
    assert_eq!(ents2[0].id, "k8s:manual-extra");
}

#[test]
fn extractor_code_change_busts_cache_and_timeout_and_per_file_attribution_enforced() {
    use siv_ir::manifest::{
        CacheScope, ExtractorConfig, ExtractorManifest, ExtractorRuntimeConfig, PackageMeta,
    };
    use siv_store::run_cli_extractor;

    let tmp = std::env::temp_dir().join(format!("siv_ext_hardening_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let ext_dir = tmp.join("ext");
    let proj_dir = tmp.join("proj");
    std::fs::create_dir_all(ext_dir.join("src")).unwrap();
    std::fs::create_dir_all(proj_dir.join("db")).unwrap();
    std::fs::write(proj_dir.join("db/data.sql"), "CREATE TABLE a (id INT);\n").unwrap();

    let manifest = ExtractorManifest {
        package: PackageMeta {
            name: "test-ext".into(),
            version: "0.1.0".into(),
            description: None,
            license: None,
            repository: None,
        },
        extractor: ExtractorConfig {
            temporal: false,
            dependencies: vec![],
            schema: None,
            reference_types: vec![],
            cache_scope: CacheScope::PerFile,
            file_patterns: vec!["**/*.sql".into()],
            command: vec!["python3".into(), "src/extract.py".into()],
            blind_spots: vec![],
        },
    };
    let rt = ExtractorRuntimeConfig {
        targets: vec!["db".into()],
        trusted: true,
        timeout_ms: 5000,
        ..Default::default()
    };

    // 1. Initial extract + cache hit
    std::fs::write(
        ext_dir.join("src/extract.py"),
        "print('{\"kind\":\"entity\",\"id\":\"e:1\",\"type\":\"T\",\"attrs\":{\"v\":1},\"source_file\":\"db/data.sql\",\"line\":1}')\n",
    )
    .unwrap();
    let mut store = FactStore::open_in_memory().unwrap();
    let s1 = run_cli_extractor(&ext_dir, &manifest, &rt, &proj_dir, &mut store, false).unwrap();
    assert_eq!(s1.scopes_extracted, 1);
    let s2 = run_cli_extractor(&ext_dir, &manifest, &rt, &proj_dir, &mut store, false).unwrap();
    assert_eq!(s2.cache_hits, 1);

    // 2. Editing extractor source code MUST invalidate cache automatically (M-RUN-1)
    std::fs::write(
        ext_dir.join("src/extract.py"),
        "print('{\"kind\":\"entity\",\"id\":\"e:1\",\"type\":\"T\",\"attrs\":{\"v\":2},\"source_file\":\"db/data.sql\",\"line\":1}')\n",
    )
    .unwrap();
    let s3 = run_cli_extractor(&ext_dir, &manifest, &rt, &proj_dir, &mut store, false).unwrap();
    assert_eq!(s3.scopes_extracted, 1);
    assert_eq!(s3.cache_hits, 0);
    assert_eq!(store.load_all_entities().unwrap()[0].attrs["v"], 2);

    // 3. Substring `ends_with` ("a.sql" vs "db/data.sql") MUST fail as UnattributableFact (M-RUN-2)
    std::fs::write(
        ext_dir.join("src/extract.py"),
        "print('{\"kind\":\"entity\",\"id\":\"e:bad\",\"type\":\"T\",\"attrs\":{},\"source_file\":\"a.sql\",\"line\":1}')\n",
    )
    .unwrap();
    let err_attr = run_cli_extractor(&ext_dir, &manifest, &rt, &proj_dir, &mut store, true)
        .expect_err("non-component-boundary source_file must fail attribution");
    assert!(
        matches!(err_attr, StoreError::UnattributableFact { .. }),
        "expected UnattributableFact, got: {err_attr:?}"
    );

    // 4. Hung extractor spawning grandchildren MUST terminate entire process group within timeout
    let mut sh_manifest = manifest.clone();
    sh_manifest.package.name = "hang-ext".into();
    sh_manifest.extractor.command = vec!["sh".into(), "src/hang.sh".into()];
    std::fs::write(ext_dir.join("src/hang.sh"), "sleep 25 & sleep 25\n").unwrap();
    let fast_rt = ExtractorRuntimeConfig {
        targets: vec!["db".into()],
        trusted: true,
        timeout_ms: 250,
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let err_to = run_cli_extractor(
        &ext_dir,
        &sh_manifest,
        &fast_rt,
        &proj_dir,
        &mut store,
        true,
    )
    .expect_err("hung extractor with grandchildren must time out");
    let elapsed = started.elapsed();
    assert!(
        matches!(err_to, StoreError::ExtractorTimeout { .. }),
        "expected ExtractorTimeout, got: {err_to:?}"
    );
    assert!(
        elapsed.as_secs() < 5,
        "process-group timeout took too long ({elapsed:?}); grandchild held pipe open"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

// ---------------------------------------------------------------------------------------------
// `file_patterns` semantics (ADR-012): globset matching + `ignore`-based deterministic walking.
// ---------------------------------------------------------------------------------------------

fn pats(p: &[&str]) -> Vec<String> {
    p.iter().map(|s| s.to_string()).collect()
}

#[test]
fn file_patterns_support_braces_character_classes_and_dotfiles() {
    use siv_store::matches_file_patterns;

    // Braces: the hand-rolled matcher treated `{`/`,`/`}` literally.
    let braces = pats(&["**/*.{yml,yaml}"]);
    assert!(matches_file_patterns("k8s/app.yaml", &braces));
    assert!(matches_file_patterns("k8s/deep/er/app.yml", &braces));
    assert!(matches_file_patterns("app.yml", &braces));
    assert!(!matches_file_patterns("k8s/app.json", &braces));

    // Character classes and negated classes (`[` was a literal before).
    let classes = pats(&["db/[0-9][0-9]_*.sql"]);
    assert!(matches_file_patterns("db/01_init.sql", &classes));
    assert!(!matches_file_patterns("db/xx_init.sql", &classes));
    assert!(!matches_file_patterns("db/1_init.sql", &classes));
    let negated = pats(&["[!_]*.sql"]);
    assert!(matches_file_patterns("a.sql", &negated));
    assert!(matches_file_patterns("migrations/a.sql", &negated)); // slash-less: any depth
    assert!(!matches_file_patterns("_tmp.sql", &negated));

    // Dot-files and dot-directories are ordinary names for `*` and `**`.
    let dot = pats(&[".github/**/*.yml"]);
    assert!(matches_file_patterns(".github/workflows/ci.yml", &dot));
    assert!(matches_file_patterns(".github/ci.yml", &dot));
    assert!(!matches_file_patterns("github/workflows/ci.yml", &dot));
    assert!(matches_file_patterns(".hidden.sql", &pats(&["*.sql"])));
    assert!(matches_file_patterns(
        "a/.cache/x.sql",
        &pats(&["**/*.sql"])
    ));

    // `*` never crosses a separator, `**` does, `?` is one non-separator char.
    assert!(!matches_file_patterns("a/b/c.sql", &pats(&["a/*.sql"])));
    assert!(matches_file_patterns("a/b/c.sql", &pats(&["a/**/*.sql"])));
    assert!(matches_file_patterns("a/c.sql", &pats(&["a/**/*.sql"])));
    assert!(matches_file_patterns("a1.sql", &pats(&["a?.sql"])));
    assert!(!matches_file_patterns("a/.sql", &pats(&["a?.sql"])));

    // Slash-less patterns match the file name at any depth; empty list matches everything.
    assert!(matches_file_patterns(
        "x/y/Dockerfile",
        &pats(&["Dockerfile"])
    ));
    assert!(matches_file_patterns("anything", &[]));
}

#[test]
fn invalid_file_pattern_is_a_clear_error_for_the_extractor_host() {
    use siv_store::FilePatterns;
    let err = FilePatterns::new(&pats(&["ok/*.sql", "db/[unclosed"])).unwrap_err();
    assert!(
        matches!(err, StoreError::InvalidFilePattern { .. }),
        "{err:?}"
    );
    let msg = err.to_string();
    assert!(msg.contains("db/[unclosed"), "{msg}");
}

#[test]
fn walker_respects_gitignore_skips_vcs_and_build_dirs_and_is_sorted() {
    use siv_store::walk_target_files;

    let root = std::env::temp_dir().join(format!("siv_walk_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for d in [
        "src/nested",
        ".git/objects",
        ".siv/cache",
        "target/debug",
        "src/target",
        "vendor",
    ] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join(".gitignore"), "vendor/\n*.gen.sql\n").unwrap();
    std::fs::write(root.join("src/.gitignore"), "local.sql\n").unwrap();
    for f in [
        "src/b.sql",
        "src/a.sql",
        "src/nested/c.sql",
        "src/.dot.sql",
        "src/x.gen.sql",
        "src/local.sql",
        "vendor/v.sql",
        ".git/objects/g.sql",
        ".siv/cache/s.sql",
        "target/debug/t.sql",
        "src/target/t2.sql",
    ] {
        std::fs::write(root.join(f), "x").unwrap();
    }

    let files = walk_target_files(&root, &root.join("src")).unwrap();
    let rel: Vec<String> = files
        .iter()
        .map(|f| {
            f.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(
        rel,
        vec![
            "src/.dot.sql",
            "src/.gitignore",
            "src/a.sql",
            "src/b.sql",
            "src/nested/c.sql",
            "src/target/t2.sql",
        ],
        "root .gitignore (`*.gen.sql`) and nested .gitignore (`local.sql`) apply; \
         `.git/`, `.siv/` are never walked; dot-files are kept; order is sorted"
    );

    // The whole project: ignored/VCS/build dirs stay out, nothing outside `target` leaks in.
    let all = walk_target_files(&root, &root).unwrap();
    let rel_all: Vec<String> = all
        .iter()
        .map(|f| {
            f.strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert!(
        rel_all.iter().all(|p| !p.starts_with("vendor/")
            && !p.starts_with(".git/")
            && !p.starts_with(".siv/"))
    );
    assert!(rel_all.contains(&"target/debug/t.sql".into()));
    let mut sorted = rel_all.clone();
    sorted.sort();
    assert_eq!(rel_all, sorted);

    // An explicit file target is returned as-is.
    let single = walk_target_files(&root, &root.join("src/a.sql")).unwrap();
    assert_eq!(single, vec![root.join("src/a.sql")]);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn per_file_extractor_host_skips_gitignored_and_vcs_files() {
    use siv_ir::manifest::{
        CacheScope, ExtractorConfig, ExtractorManifest, ExtractorRuntimeConfig, PackageMeta,
    };
    use siv_store::run_cli_extractor;

    let tmp = std::env::temp_dir().join(format!("siv_ext_walk_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let ext_dir = tmp.join("ext");
    let proj = tmp.join("proj");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::create_dir_all(proj.join("db/.git")).unwrap();
    std::fs::create_dir_all(proj.join("db/gen")).unwrap();
    std::fs::write(proj.join(".gitignore"), "gen/\n").unwrap();
    for f in ["db/a.sql", "db/.b.sql", "db/gen/c.sql", "db/.git/d.sql"] {
        std::fs::write(proj.join(f), "x").unwrap();
    }
    // Emits one entity per target handed to it by the host.
    std::fs::write(
        ext_dir.join("extract.py"),
        r#"import json, sys, os
req = json.load(sys.stdin)
root = req["project_root"]
for t in req["targets"]:
    rel = os.path.relpath(t["path"], root).replace(os.sep, "/")
    print(json.dumps({"kind": "entity", "id": "f:" + rel, "type": "T", "attrs": {}, "source_file": rel, "line": 1}))
"#,
    )
    .unwrap();
    let manifest = ExtractorManifest {
        package: PackageMeta {
            name: "walk-ext".into(),
            version: "0.1.0".into(),
            description: None,
            license: None,
            repository: None,
        },
        extractor: ExtractorConfig {
            temporal: false,
            dependencies: vec![],
            schema: None,
            reference_types: vec![],
            cache_scope: CacheScope::PerFile,
            file_patterns: vec!["**/*.sql".into()],
            command: vec!["python3".into(), "extract.py".into()],
            blind_spots: vec![],
        },
    };
    let rt = ExtractorRuntimeConfig {
        targets: vec!["db".into()],
        trusted: true,
        ..Default::default()
    };
    let mut store = FactStore::open_in_memory().unwrap();
    run_cli_extractor(&ext_dir, &manifest, &rt, &proj, &mut store, true).unwrap();
    let mut ids: Vec<String> = store
        .load_all_entities()
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    ids.sort();
    assert_eq!(ids, vec!["f:db/.b.sql", "f:db/a.sql"]);

    let _ = std::fs::remove_dir_all(&tmp);
}

// ---------------------------------------------------------------------------------------------
// Extractor host over the unified subprocess runner (ADR-005 amendment 4).
// ---------------------------------------------------------------------------------------------

fn host_fixture(
    tag: &str,
    script: &str,
) -> (
    std::path::PathBuf,
    std::path::PathBuf,
    siv_ir::manifest::ExtractorManifest,
) {
    let tmp = std::env::temp_dir().join(format!("siv_host_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let ext_dir = tmp.join("ext");
    let proj = tmp.join("proj");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::create_dir_all(proj.join("db")).unwrap();
    std::fs::write(proj.join("db/a.sql"), "x").unwrap();
    std::fs::write(ext_dir.join("extract.py"), script).unwrap();
    (ext_dir, proj, host_manifest(tag))
}

fn host_manifest(tag: &str) -> siv_ir::manifest::ExtractorManifest {
    use siv_ir::manifest::{CacheScope, ExtractorConfig, ExtractorManifest, PackageMeta};
    ExtractorManifest {
        package: PackageMeta {
            name: format!("host-{tag}"),
            version: "0.1.0".into(),
            description: None,
            license: None,
            repository: None,
        },
        extractor: ExtractorConfig {
            temporal: false,
            dependencies: vec![],
            schema: None,
            reference_types: vec![],
            cache_scope: CacheScope::PerFile,
            file_patterns: vec!["**/*.sql".into()],
            command: vec!["python3".into(), "extract.py".into()],
            blind_spots: vec![],
        },
    }
}

fn host_rt(timeout_ms: u64) -> siv_ir::manifest::ExtractorRuntimeConfig {
    siv_ir::manifest::ExtractorRuntimeConfig {
        targets: vec!["db".into()],
        trusted: true,
        timeout_ms,
        ..Default::default()
    }
}

#[test]
fn extractor_cache_tracks_working_directory_script_and_package_precedence() {
    use std::fs;
    let script = r#"import json
print(json.dumps({"kind":"entity","id":"e","type":"T","attrs":{"version":1},"source_file":"db/a.sql","line":1}))
"#;
    let (ext, project, manifest) = host_fixture("cwd-script", script);
    let local = ext.join("extract.py");
    let fallback = project.join("extract.py");
    fs::rename(&local, &fallback).unwrap();
    let mut store = FactStore::open_in_memory().unwrap();
    let run = |store: &mut FactStore| {
        siv_store::run_cli_extractor(&ext, &manifest, &host_rt(20_000), &project, store, false)
    };
    assert_eq!(run(&mut store).unwrap().scopes_extracted, 1);
    assert_eq!(run(&mut store).unwrap().cache_hits, 1);
    fs::write(&fallback, script.replace("version\":1", "version\":2")).unwrap();
    assert_eq!(run(&mut store).unwrap().scopes_extracted, 1);
    assert_eq!(store.load_all_entities().unwrap()[0].attrs["version"], 2);

    fs::write(&local, script).unwrap();
    assert_eq!(run(&mut store).unwrap().scopes_extracted, 1);
    assert_eq!(store.load_all_entities().unwrap()[0].attrs["version"], 1);
    fs::write(&fallback, script).unwrap();
    assert_eq!(run(&mut store).unwrap().cache_hits, 1);
    fs::remove_file(&local).unwrap();
    assert_eq!(run(&mut store).unwrap().scopes_extracted, 1);
    fs::remove_file(&fallback).unwrap();
    assert!(matches!(
        run(&mut store),
        Err(siv_store::StoreError::ExtractorFailed { .. })
    ));
    fs::remove_dir_all(ext.parent().unwrap()).unwrap();
}

#[test]
fn extractor_cache_tracks_explicit_bytecode_but_ignores_unrelated_bytecode() {
    use std::fs;
    use std::process::Command;
    let (ext, project, mut manifest) = host_fixture("bytecode", "");
    manifest.extractor.command[1] = "emit.pyc".into();
    manifest.extractor.cache_scope = siv_ir::manifest::CacheScope::PerTarget;
    let compile = |name: &str, value: u8| {
        // Compile outside the package and targets so only the bytecode can invalidate.
        let src = project.join("source.py");
        fs::write(&src, format!(r#"import json
print(json.dumps({{"kind":"entity","id":"e","type":"T","attrs":{{"version":{value}}},"source_file":"db/a.sql","line":1}}))
"#)).unwrap();
        assert!(
            Command::new("python3")
                .args([
                    "-c",
                    "import py_compile,sys; py_compile.compile(*sys.argv[1:], doraise=True)"
                ])
                .arg(src)
                .arg(ext.join(name))
                .status()
                .unwrap()
                .success()
        );
    };
    let mut store = FactStore::open_in_memory().unwrap();
    let run = |store: &mut FactStore| {
        siv_store::run_cli_extractor(&ext, &manifest, &host_rt(20_000), &project, store, false)
            .unwrap()
    };
    compile("emit.pyc", 1);
    assert_eq!(run(&mut store).scopes_extracted, 1);
    compile("irrelevant.pyc", 2);
    assert_eq!(run(&mut store).cache_hits, 1);
    compile("emit.pyc", 3);
    assert_eq!(run(&mut store).scopes_extracted, 1);
    assert_eq!(store.load_all_entities().unwrap()[0].attrs["version"], 3);
    assert_eq!(run(&mut store).cache_hits, 1);
    fs::remove_dir_all(ext.parent().unwrap()).unwrap();
}

#[test]
fn extractor_host_scrubs_ambient_environment() {
    use siv_store::run_cli_extractor;
    // cargo exports CARGO_PKG_NAME to test binaries; it is not on the whitelist.
    assert!(std::env::var_os("CARGO_PKG_NAME").is_some());
    let (ext, proj, manifest) = host_fixture(
        "env",
        r#"import json, os
print(json.dumps({"kind": "entity", "id": "env:1", "type": "T",
    "attrs": {"leaked": os.environ.get("CARGO_PKG_NAME", "<unset>"),
              "has_path": "PATH" in os.environ, "has_home": "HOME" in os.environ},
    "source_file": "db/a.sql", "line": 1}))
"#,
    );
    let mut store = FactStore::open_in_memory().unwrap();
    run_cli_extractor(&ext, &manifest, &host_rt(20_000), &proj, &mut store, false).unwrap();
    let e = &store.load_all_entities().unwrap()[0];
    assert_eq!(
        e.attrs["leaked"], "<unset>",
        "ambient env var leaked to extractor"
    );
    assert_eq!(e.attrs["has_path"], true);

    // The consumer can opt a variable in explicitly via `pass_env`.
    let mut rt = host_rt(20_000);
    rt.pass_env = vec!["CARGO_PKG_NAME".into()];
    run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    let e = &store.load_all_entities().unwrap()[0];
    assert_eq!(e.attrs["leaked"], "siv-store");
    rt.pass_env.push("CARGO_PKG_VERSION".into());
    let run = |rt: &_, store: &mut FactStore| {
        run_cli_extractor(&ext, &manifest, rt, &proj, store, false).unwrap()
    };
    assert_eq!(run(&rt, &mut store).scopes_extracted, 1);
    rt.pass_env.reverse();
    rt.pass_env.push("CARGO_PKG_NAME".into());
    assert_eq!(run(&rt, &mut store).cache_hits, 1);
    rt.pass_env.clear();
    assert_eq!(run(&rt, &mut store).scopes_extracted, 1);
    assert_eq!(
        store.load_all_entities().unwrap()[0].attrs["leaked"],
        "<unset>"
    );
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[test]
fn pass_env_value_changes_invalidate_both_cache_scopes() {
    // A subprocess lets each invocation have its own environment without mutating
    // the test runner's process-wide environment.
    use siv_ir::manifest::CacheScope;
    use std::process::Command;
    const INPUT: &str = "TEST_SIV_STORE_INPUT";
    const ROOT: &str = "TEST_SIV_STORE_ROOT";
    if let Some(root) = std::env::var_os(ROOT) {
        let root = std::path::PathBuf::from(root);
        let mut manifest = host_manifest("env_values");
        let mut rt = host_rt(20_000);
        rt.pass_env = vec![INPUT.into()];
        for scope in [CacheScope::PerFile, CacheScope::PerTarget] {
            manifest.extractor.cache_scope = scope;
            let mut store = FactStore::open(&root.join(format!("{scope:?}.db"))).unwrap();
            siv_store::run_cli_extractor(
                &root.join("ext"),
                &manifest,
                &rt,
                &root.join("proj"),
                &mut store,
                false,
            )
            .unwrap();
            let facts = store.load_all_entities().unwrap();
            for name in [INPUT, "TZ", "LANG", "LANGUAGE"] {
                let expected = std::env::var(name).unwrap_or_else(|_| "unset".into());
                assert_eq!(facts[0].attrs[name], expected, "{name}, {scope:?}");
            }
        }
        return;
    }
    let (ext, _, _) = host_fixture(
        "env_values",
        r#"import json, os
attrs = {k: os.getenv(k, "unset") for k in ["TEST_SIV_STORE_INPUT","TZ","LANG","LANGUAGE"]}
print(json.dumps({"kind":"entity","id":"e","type":"T","attrs":attrs,"source_file":"db/a.sql"}))
"#,
    );
    let root = ext.parent().unwrap();
    // Vary only one input at a time. Locale and zone reach the child even
    // with no explicit pass_env entry for them.
    for (name, first, second) in [
        (INPUT, "a", "b"),
        ("TZ", "UTC", "Etc/GMT+1"),
        ("LANG", "C", "POSIX"),
        ("LANGUAGE", "en", "fr"),
    ] {
        for value in [Some(first), Some(second), Some(""), None] {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "pass_env_value_changes_invalidate_both_cache_scopes",
            ])
            .env(ROOT, root)
            .env_remove(INPUT)
            .env_remove("LANG")
            .env_remove("LANGUAGE")
            .env_remove("TZ");
            if let Some(value) = value {
                cmd.env(name, value);
            }
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn extractor_host_maps_exit_signal_and_flood_to_errors_never_partial_facts() {
    use siv_store::run_cli_extractor;
    let fact = r#"print('{"kind":"entity","id":"e:1","type":"T","attrs":{},"source_file":"db/a.sql","line":1}')"#;

    // Non-zero exit after emitting a valid fact: the partial output must be discarded.
    let (ext, proj, manifest) = host_fixture(
        "exit",
        &format!("import sys\n{fact}\nsys.stderr.write('boom: bad input')\nsys.exit(3)\n"),
    );
    let mut store = FactStore::open_in_memory().unwrap();
    let err =
        run_cli_extractor(&ext, &manifest, &host_rt(20_000), &proj, &mut store, true).unwrap_err();
    match &err {
        StoreError::ExtractorFailed {
            exit_code, stderr, ..
        } => {
            assert_eq!(*exit_code, Some(3));
            assert!(stderr.contains("boom: bad input"), "{stderr}");
        }
        other => panic!("expected ExtractorFailed, got {other:?}"),
    }
    assert!(store.load_all_entities().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());

    // Death by signal: ExtractorFailed naming the signal.
    let (ext, proj, manifest) = host_fixture(
        "sig",
        &format!("import os, signal\n{fact}\nos.kill(os.getpid(), signal.SIGSEGV)\n"),
    );
    let err =
        run_cli_extractor(&ext, &manifest, &host_rt(20_000), &proj, &mut store, true).unwrap_err();
    match &err {
        StoreError::ExtractorFailed {
            exit_code, stderr, ..
        } => {
            assert_eq!(*exit_code, None);
            assert!(stderr.contains("signal 11"), "{stderr}");
        }
        other => panic!("expected ExtractorFailed, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());

    // Unbounded stdout: killed at the cap with a dedicated error (and well before the timeout).
    let (ext, proj, manifest) = host_fixture(
        "flood",
        "import sys\nchunk = b'x' * 65536\nwhile True:\n    sys.stdout.buffer.write(chunk)\n",
    );
    let started = std::time::Instant::now();
    let err =
        run_cli_extractor(&ext, &manifest, &host_rt(60_000), &proj, &mut store, true).unwrap_err();
    assert!(
        matches!(err, StoreError::ExtractorOutputLimit { .. }),
        "expected ExtractorOutputLimit, got {err:?}"
    );
    assert!(started.elapsed().as_secs() < 30);
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[test]
fn extractor_host_survives_large_stdin_and_stderr_without_deadlock() {
    use siv_store::run_cli_extractor;
    // Many targets => large stdin request; the extractor spews 2 MiB of stderr before reading.
    let (ext, proj, manifest) = host_fixture(
        "pipes",
        r#"import json, sys
sys.stderr.write("e" * (2 * 1024 * 1024))
req = json.load(sys.stdin)
for t in req["targets"]:
    import os
    rel = os.path.relpath(t["path"], req["project_root"]).replace(os.sep, "/")
    print(json.dumps({"kind": "entity", "id": "f:" + rel, "type": "T", "attrs": {}, "source_file": rel, "line": 1}))
"#,
    );
    for i in 0..3000 {
        std::fs::write(proj.join(format!("db/f{i:05}_{}.sql", "n".repeat(60))), "x").unwrap();
    }
    let mut store = FactStore::open_in_memory().unwrap();
    let stats =
        run_cli_extractor(&ext, &manifest, &host_rt(60_000), &proj, &mut store, true).unwrap();
    assert_eq!(stats.scopes_extracted, 3001);
    assert_eq!(store.load_all_entities().unwrap().len(), 3001);
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

// ---------------------------------------------------------------------------------------------
// Extractor stdin payload v1 (ADR-012 amendment 5): `options`, `targets[].files`, cache key.
// ---------------------------------------------------------------------------------------------

/// Echoes the whole stdin payload, JSON-encoded, into an entity attribute per target.
const ECHO_PAYLOAD: &str = r#"import json, os, sys
req = json.load(sys.stdin)
root = req["project_root"]
for t in req["targets"]:
    rel = os.path.relpath(t["path"], root).replace(os.sep, "/")
    print(json.dumps({"kind": "entity", "id": "p:" + rel, "type": "T",
        "attrs": {"payload": json.dumps(req)}, "source_file": rel, "line": 1}))
"#;

fn echo_fixture(
    tag: &str,
    scope: siv_ir::manifest::CacheScope,
) -> (
    std::path::PathBuf,
    std::path::PathBuf,
    siv_ir::manifest::ExtractorManifest,
) {
    let (ext, proj, mut manifest) = host_fixture(tag, ECHO_PAYLOAD);
    manifest.extractor.cache_scope = scope;
    let proj = proj.canonicalize().unwrap();
    (ext, proj, manifest)
}

fn echoed_payloads(store: &FactStore) -> Vec<serde_json::Value> {
    let mut v: Vec<(String, serde_json::Value)> = store
        .load_all_entities()
        .unwrap()
        .into_iter()
        .map(|e| {
            let raw = e.attrs["payload"].as_str().unwrap().to_string();
            (e.id, serde_json::from_str(&raw).unwrap())
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.into_iter().map(|(_, p)| p).collect()
}

fn options_of(json: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    json.as_object().unwrap().clone()
}

#[test]
fn payload_v1_per_file_carries_options_and_single_file_lists() {
    use siv_ir::manifest::CacheScope;
    use siv_store::run_cli_extractor;
    let (ext, proj, manifest) = echo_fixture("payload_pf", CacheScope::PerFile);
    std::fs::write(proj.join("db/b.sql"), "y").unwrap();

    // Without options: `options` is still present, as `{}`.
    let mut store = FactStore::open_in_memory().unwrap();
    run_cli_extractor(&ext, &manifest, &host_rt(20_000), &proj, &mut store, true).unwrap();
    let payloads = echoed_payloads(&store);
    assert_eq!(payloads.len(), 2);
    let req = &payloads[0];
    assert_eq!(req["options"], serde_json::json!({}));
    assert_eq!(req["cache_scope"], "per_file");
    assert_eq!(req["project_root"], proj.to_string_lossy().as_ref());
    let mut keys: Vec<_> = req.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["cache_scope", "options", "project_root", "targets"]);

    // With options: passed through verbatim (nested tables, arrays, floats, ints, bools).
    let mut rt = host_rt(20_000);
    rt.options = options_of(serde_json::json!({
        "mode": "strict", "n": 3, "ratio": 0.5, "on": true,
        "nested": {"list": [1, "two", {"k": 2.5}]}
    }));
    run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, true).unwrap();
    let payloads = echoed_payloads(&store);
    assert_eq!(
        payloads[0]["options"],
        serde_json::Value::Object(rt.options.clone())
    );
    // Every target lists exactly its own file (absolute).
    for req in &payloads {
        for t in req["targets"].as_array().unwrap() {
            assert_eq!(t["files"], serde_json::json!([t["path"]]));
            assert!(std::path::Path::new(t["path"].as_str().unwrap()).is_absolute());
        }
    }
    let targets = payloads[0]["targets"].as_array().unwrap();
    let paths: Vec<&str> = targets
        .iter()
        .map(|t| t["files"][0].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            proj.join("db/a.sql").to_string_lossy().as_ref(),
            proj.join("db/b.sql").to_string_lossy().as_ref()
        ]
    );
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn single_target_preserves_logical_aliases_and_deduplicates_patterns() {
    use siv_ir::manifest::CacheScope;
    use siv_store::{prepare_cli_extractor, run_cli_extractor};
    use std::{fs, os::unix::fs::symlink};

    let (ext, project, mut manifest) = host_fixture(
        "single-target-aliases",
        r#"import json, os, sys
target, = json.load(sys.stdin)["targets"]
assert sorted(map(os.path.basename, target["files"])) == ["a.sql", "alias.sql", "linked.sql"]
print(json.dumps({"kind":"header","schema_version":1}))
"#,
    );
    manifest.extractor.cache_scope = CacheScope::PerTarget;
    manifest.extractor.file_patterns.push("**/*.sql".into());
    let db = project.join("db");
    let shared = project.join("shared");
    fs::create_dir(&shared).unwrap();
    fs::write(shared.join("source.sql"), "1").unwrap();
    symlink(db.join("a.sql"), db.join("alias.sql")).unwrap();
    symlink(shared.join("source.sql"), db.join("linked.sql")).unwrap();
    symlink(ext.join("extract.py"), db.join("outside.sql")).unwrap();

    let mut rt = host_rt(20_000);
    let mut store = FactStore::open_in_memory().unwrap();
    let mut run = || run_cli_extractor(&ext, &manifest, &rt, &project, &mut store, false).unwrap();
    let first = run();
    assert_eq!(first.targets[0].matched_files, 3);
    assert_eq!(run().cache_hits, 1);
    fs::write(shared.join("source.sql"), "2").unwrap();
    assert_eq!(run().scopes_extracted, 1);

    // The very same alias links two independently configured scopes.
    rt.targets.push("shared".into());
    assert!(matches!(
        prepare_cli_extractor(&ext, &manifest, &rt, &project, false),
        Err(StoreError::OverlappingTargets { .. })
    ));
    fs::remove_dir_all(ext.parent().unwrap()).unwrap();
}

#[test]
fn payload_v1_directory_files_are_exactly_the_hashed_scope_files() {
    use siv_ir::manifest::CacheScope;
    use siv_store::{
        compute_dir_hash_filtered, hash_scope_files, run_cli_extractor, scope_files_filtered,
    };
    let (ext, proj, manifest) = echo_fixture("payload_dir", CacheScope::PerTarget);
    // db/a.sql exists. Add: nested match, git-ignored match, non-matching file, `.siv/` match.
    std::fs::create_dir_all(proj.join("db/sub")).unwrap();
    std::fs::create_dir_all(proj.join("db/gen")).unwrap();
    std::fs::create_dir_all(proj.join("db/.siv")).unwrap();
    std::fs::write(proj.join(".gitignore"), "gen/\n").unwrap();
    std::fs::write(proj.join("db/sub/b.sql"), "b").unwrap();
    std::fs::write(proj.join("db/gen/g.sql"), "g").unwrap();
    std::fs::write(proj.join("db/notes.txt"), "n").unwrap();
    std::fs::write(proj.join("db/.siv/state.sql"), "s").unwrap();

    let mut store = FactStore::open_in_memory().unwrap();
    run_cli_extractor(&ext, &manifest, &host_rt(20_000), &proj, &mut store, false).unwrap();
    let payloads = echoed_payloads(&store);
    assert_eq!(payloads.len(), 1);
    let req = &payloads[0];
    assert_eq!(req["cache_scope"], "per_target");
    assert_eq!(req["options"], serde_json::json!({}));
    let target = &req["targets"][0];
    assert_eq!(target["scope_key"], "db");
    assert_eq!(target["path"], proj.join("db").to_string_lossy().as_ref());

    let expected: Vec<String> = ["db/a.sql", "db/gen/g.sql", "db/sub/b.sql"]
        .iter()
        .map(|f| proj.join(f).to_string_lossy().into_owned())
        .collect();
    let files: Vec<String> = target["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        files, expected,
        "matching + git-ignored files in; non-matching and .siv/ out; sorted"
    );

    // `files` is the very list the cache key hashes (one function, never two walks).
    let listed = scope_files_filtered(&proj.join("db"), &manifest.extractor.file_patterns).unwrap();
    let listed_paths: Vec<String> = listed
        .iter()
        .map(|(p, _)| p.to_string_lossy().into_owned())
        .collect();
    assert_eq!(listed_paths, files);
    assert_eq!(
        hash_scope_files(&listed).unwrap(),
        compute_dir_hash_filtered(&proj.join("db"), &manifest.extractor.file_patterns).unwrap()
    );

    // Editing a listed file invalidates the scope; editing an unlisted one does not.
    let rt = host_rt(20_000);
    let again = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(again.cache_hits, 1, "unchanged inputs hit the cache");
    std::fs::write(proj.join("db/notes.txt"), "edited").unwrap();
    std::fs::write(proj.join("db/.siv/state.sql"), "edited").unwrap();
    let again = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(again.cache_hits, 1, "unlisted files do not affect the key");
    std::fs::write(proj.join("db/gen/g.sql"), "edited").unwrap();
    let again = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(again.cache_hits, 0, "a listed file does");
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[test]
fn options_are_part_of_the_extractor_cache_key() {
    use siv_ir::manifest::CacheScope;
    use siv_store::run_cli_extractor;
    let (ext, proj, manifest) = echo_fixture("opts_cache", CacheScope::PerFile);
    std::fs::write(proj.join("db/b.sql"), "y").unwrap();
    let with = |opts: serde_json::Value| {
        let mut rt = host_rt(20_000);
        rt.options = options_of(opts);
        rt
    };
    let mut store = FactStore::open_in_memory().unwrap();

    let first = with(serde_json::json!({"a": 1, "b": {"x": [1, 2], "y": "s"}}));
    let s = run_cli_extractor(&ext, &manifest, &first, &proj, &mut store, false).unwrap();
    assert_eq!((s.cache_hits, s.scopes_extracted), (0, 2));

    // Same options: every scope is a hit.
    let s = run_cli_extractor(&ext, &manifest, &first, &proj, &mut store, false).unwrap();
    assert_eq!((s.cache_hits, s.scopes_extracted), (2, 0));

    // Same options built in another key order: still hits.
    let reordered = with(serde_json::json!({"b": {"y": "s", "x": [1, 2]}, "a": 1}));
    let s = run_cli_extractor(&ext, &manifest, &reordered, &proj, &mut store, false).unwrap();
    assert_eq!((s.cache_hits, s.scopes_extracted), (2, 0));

    // Any changed option (scalar, nested, array order, int vs float) re-extracts every scope.
    for changed in [
        serde_json::json!({"a": 2, "b": {"x": [1, 2], "y": "s"}}),
        serde_json::json!({"a": 1, "b": {"x": [1, 2], "y": "t"}}),
        serde_json::json!({"a": 1, "b": {"x": [2, 1], "y": "s"}}),
        serde_json::json!({"a": 1.0, "b": {"x": [1, 2], "y": "s"}}),
        serde_json::json!({"a": 1, "b": {"x": [1, 2], "y": "s"}, "c": false}),
        serde_json::json!({}),
    ] {
        let rt = with(changed.clone());
        let s = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
        assert_eq!(
            (s.cache_hits, s.scopes_extracted),
            (0, 2),
            "options {changed} must re-extract"
        );
        // ...and the new options are what the extractor saw.
        assert_eq!(
            echoed_payloads(&store)[0]["options"],
            changed,
            "extractor must see the changed options"
        );
    }
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

// ---- schema versioning / robustness ---------------------------------------------------------

fn scratch_db(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("siv_store_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("facts.db")
}

fn pragma_i32(conn: &rusqlite::Connection, name: &str) -> i32 {
    conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
        .unwrap()
}

const ONE_ENTITY: &str = r#"{"kind":"entity","id":"tbl:t","type":"postgres.Table","attrs":{},"source_file":"a.sql","line":1}"#;

#[test]
fn fresh_store_is_stamped_with_schema_version_and_reopens_without_losing_facts() {
    let path = scratch_db("fresh");
    {
        let mut store = FactStore::open(&path).unwrap();
        ingest_jsonl(&mut store, Cursor::new(ONE_ENTITY), "sql", "a.sql").unwrap();
        assert_eq!(
            pragma_i32(store.connection(), "user_version"),
            CACHE_SCHEMA_VERSION
        );
    }
    let store = FactStore::open(&path).unwrap();
    assert_eq!(store.stats().unwrap().total_entities, 1);
}

#[test]
fn older_siv_store_is_rebuilt_not_misread() {
    // A pre-versioning (v0) store, and a store at an older versioned schema with the same
    // table names but a different primary key: both are rebuilt, stale rows never survive.
    for old_version in [0, 1] {
        let path = scratch_db(&format!("old{old_version}"));
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(&format!(
                "CREATE TABLE cache_entries (extractor_id TEXT, extractor_version TEXT, content_hash TEXT);
                 CREATE TABLE raw_entities (id TEXT PRIMARY KEY, fact_type TEXT);
                 INSERT INTO raw_entities VALUES ('stale', 'x.T');
                 PRAGMA user_version = {old_version};"
            ))
            .unwrap();
        }
        let mut store = FactStore::open(&path).unwrap();
        assert_eq!(
            pragma_i32(store.connection(), "user_version"),
            CACHE_SCHEMA_VERSION
        );
        assert_eq!(store.stats().unwrap().total_entities, 0, "stale rows gone");
        // and the new layout is the one in use
        ingest_jsonl(&mut store, Cursor::new(ONE_ENTITY), "sql", "a.sql").unwrap();
        assert_eq!(store.stats().unwrap().total_entities, 1);
    }
}

#[test]
fn newer_siv_store_is_refused_untouched() {
    let path = scratch_db("newer");
    {
        let mut store = FactStore::open(&path).unwrap();
        ingest_jsonl(&mut store, Cursor::new(ONE_ENTITY), "sql", "a.sql").unwrap();
        store
            .connection()
            .execute_batch(&format!(
                "PRAGMA user_version = {};",
                CACHE_SCHEMA_VERSION + 1
            ))
            .unwrap();
    }
    let err = FactStore::open(&path).err().expect("must be refused");
    let msg = err.to_string();
    assert!(
        matches!(err, StoreError::IncompatibleSchema { found, supported, .. }
            if found == CACHE_SCHEMA_VERSION + 1 && supported == CACHE_SCHEMA_VERSION),
        "{msg}"
    );
    assert!(msg.contains("newer siv"), "{msg}");
    // Nothing was dropped or rewritten
    let conn = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(pragma_i32(&conn, "user_version"), CACHE_SCHEMA_VERSION + 1);
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM raw_entities", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn foreign_sqlite_database_is_refused_untouched() {
    // Another application's database that happens to carry a user_version
    let path = scratch_db("foreign");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE customers (id INTEGER PRIMARY KEY); INSERT INTO customers VALUES (1);
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    let err = FactStore::open(&path).err().expect("must be refused");
    assert!(
        matches!(err, StoreError::IncompatibleSchema { .. }),
        "{err}"
    );
    assert!(err.to_string().contains("not a siv Fact Store"), "{err}");
    // Byte for byte: not even the journal mode in the header may change.
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "foreign file modified"
    );

    // ... and one that declares another application_id
    let path = scratch_db("foreign_appid");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA application_id = 1234;").unwrap();
    }
    let err = FactStore::open(&path).err().expect("must be refused");
    assert!(err.to_string().contains("another application"), "{err}");

    let conn = rusqlite::Connection::open(&path).unwrap();
    let tables: i64 = conn
        .query_row("SELECT COUNT(*) FROM sqlite_master", [], |r| r.get(0))
        .unwrap();
    assert_eq!(tables, 0, "foreign database must not gain siv tables");
}

#[test]
fn contending_connection_waits_for_the_lock_instead_of_failing_busy() {
    let path = scratch_db("busy");
    FactStore::open(&path).unwrap(); // create the schema
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let holder_path = path.clone();
    let holder = std::thread::spawn(move || {
        let conn = rusqlite::Connection::open(&holder_path).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        locked_tx.send(()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(600));
        conn.execute_batch("COMMIT").unwrap();
    });
    locked_rx.recv().unwrap();
    let started = std::time::Instant::now();
    // Opening needs the write lock held by the other connection: must wait, then succeed.
    let mut store = FactStore::open(&path).expect("must wait for the lock, not fail SQLITE_BUSY");
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(300),
        "returned before the lock was released ({:?})",
        started.elapsed()
    );
    ingest_jsonl(&mut store, Cursor::new(ONE_ENTITY), "sql", "a.sql").unwrap();
    holder.join().unwrap();
    // Every connection carries the busy timeout
    let ms: i64 = store
        .connection()
        .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
        .unwrap();
    assert!(ms >= 1000, "busy_timeout {ms}");
}

#[test]
fn current_version_store_written_before_application_id_is_kept_and_stamped() {
    // Stores created by earlier `siv` builds are at the current user_version but carry
    // application_id 0: they must keep their facts and gain the stamp.
    let path = scratch_db("legacy_v2");
    {
        let mut store = FactStore::open(&path).unwrap();
        ingest_jsonl(&mut store, Cursor::new(ONE_ENTITY), "sql", "a.sql").unwrap();
        store
            .connection()
            .execute_batch("PRAGMA application_id = 0;")
            .unwrap();
    }
    let store = FactStore::open(&path).unwrap();
    assert_eq!(store.stats().unwrap().total_entities, 1);
    assert_ne!(pragma_i32(store.connection(), "application_id"), 0);
}

/// A `per_target` extractor walks its directory itself, so its cache hash covers git-ignored files
/// while skipping VCS, build, dependency, virtualenv, and `.siv/` directories at `depth > 0`.
#[test]
fn directory_scope_hash_covers_every_file_the_extractor_can_read() {
    use siv_ir::manifest::CacheScope;
    use siv_store::run_cli_extractor;
    let (ext, proj, mut manifest) = host_fixture(
        "dirscope",
        r#"import json, os, sys
manifest = json.load(sys.stdin)
for t in manifest["targets"]:
    for root, _dirs, files in os.walk(t["path"], followlinks=True):
        for name in sorted(files):
            if not name.endswith(".sql"):
                continue
            path = os.path.join(root, name)
            rel = os.path.relpath(path, manifest["project_root"])
            print(json.dumps({"kind": "entity", "id": rel, "type": "T",
                "attrs": {"body": open(path).read()}, "source_file": rel, "line": 1}))
"#,
    );
    manifest.extractor.cache_scope = CacheScope::PerTarget;
    let db = proj.join("db");
    std::fs::write(db.join(".gitignore"), "gen/\n").unwrap();
    std::fs::create_dir_all(db.join("gen")).unwrap();
    std::fs::write(db.join("gen/b.sql"), "v1").unwrap();
    let rt = host_rt(20_000);
    let mut store = FactStore::open_in_memory().unwrap();
    let body_of = |store: &FactStore, id: &str| {
        store
            .load_all_entities()
            .unwrap()
            .into_iter()
            .find(|e| e.id == id)
            .map(|e| e.attrs["body"].clone())
    };

    let s = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(s.scopes_extracted, 1);
    assert_eq!(body_of(&store, "db/gen/b.sql"), Some("v1".into()));

    // Editing a git-ignored file the extractor reads must invalidate the cached scope.
    std::fs::write(db.join("gen/b.sql"), "v2").unwrap();
    let s = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(
        (s.cache_hits, s.scopes_extracted),
        (0, 1),
        "stale facts reused"
    );
    assert_eq!(body_of(&store, "db/gen/b.sql"), Some("v2".into()));

    // Unchanged tree: a cache hit.
    let s = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s.cache_hits, s.scopes_extracted), (1, 0));
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[test]
fn directory_scope_preserves_historical_selection_skips_siv_and_honors_explicit_target() {
    use siv_store::{compute_dir_hash_filtered, scope_files_filtered};
    let dir = std::env::temp_dir().join(format!("siv_dirscope_skip_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let historical_subdirs = [
        ".git",
        "target",
        "node_modules",
        ".venv",
        "venv",
        "__pycache__",
    ];
    for d in historical_subdirs {
        std::fs::create_dir_all(dir.join(d)).unwrap();
        std::fs::write(dir.join(d).join("x.sql"), "1").unwrap();
    }
    std::fs::create_dir_all(dir.join(".siv/sub")).unwrap();
    std::fs::write(dir.join(".siv/x.sql"), "siv-1").unwrap();
    std::fs::write(dir.join(".siv/sub/g.sql"), "siv-sub-1").unwrap();
    std::fs::create_dir_all(dir.join("target/gen")).unwrap();
    std::fs::write(dir.join("target/gen/g.sql"), "gen-1").unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/app.sql"), "app-1").unwrap();

    let pats = vec!["**/*.sql".to_string()];
    // `per_target` skips only `.siv` at depth > 0 in v1 so upgrades preserve historical selection
    // and single-scope grouping for legitimate subdirectories named `target/`, `venv/`, etc.
    let listed: Vec<String> = scope_files_filtered(&dir, &pats)
        .unwrap()
        .into_iter()
        .map(|(_, rel)| rel)
        .collect();
    assert_eq!(
        listed,
        vec![
            ".git/x.sql",
            ".venv/x.sql",
            "__pycache__/x.sql",
            "node_modules/x.sql",
            "src/app.sql",
            "target/gen/g.sql",
            "target/x.sql",
            "venv/x.sql",
        ]
    );

    let base = compute_dir_hash_filtered(&dir, &pats).unwrap();
    std::fs::write(dir.join(".siv/x.sql"), "siv-2").unwrap();
    assert_eq!(
        compute_dir_hash_filtered(&dir, &pats).unwrap(),
        base,
        ".siv/ must be excluded at depth > 0"
    );

    // Explicitly targeting inside `.siv/sub` (depth == 0) still enters that target.
    let explicit_siv: Vec<String> = scope_files_filtered(&dir.join(".siv/sub"), &pats)
        .unwrap()
        .into_iter()
        .map(|(_, rel)| rel)
        .collect();
    assert_eq!(explicit_siv, vec!["g.sql"]);

    // Explicitly targeting `target/gen` (depth == 0) still enters that target too.
    let explicit: Vec<String> = scope_files_filtered(&dir.join("target/gen"), &pats)
        .unwrap()
        .into_iter()
        .map(|(_, rel)| rel)
        .collect();
    assert_eq!(explicit, vec!["g.sql"]);

    // `per_file` (`walk_target_files`) skips `.git`, `.siv`, below a target (and
    // enters `target/gen` when explicitly targeted), while preserving compatibility for
    // non-gitignored `node_modules`/`.venv`/`venv`/`__pycache__` directories unless `.gitignore`
    // excludes them.
    let pf_listed: Vec<String> = siv_store::walk_target_files(&dir, &dir)
        .unwrap()
        .into_iter()
        .map(|p| {
            p.strip_prefix(&dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(
        pf_listed,
        vec![
            ".venv/x.sql",
            "__pycache__/x.sql",
            "node_modules/x.sql",
            "src/app.sql",
            "target/gen/g.sql",
            "target/x.sql",
            "venv/x.sql",
        ]
    );
    let pf_explicit: Vec<String> = siv_store::walk_target_files(&dir, &dir.join("target/gen"))
        .unwrap()
        .into_iter()
        .map(|p| {
            p.strip_prefix(&dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(pf_explicit, vec!["target/gen/g.sql"]);

    // Once listed in `.gitignore`, `per_file` skips those dependency/venv directories normally.
    std::fs::write(
        dir.join(".gitignore"),
        "node_modules/\n.venv/\nvenv/\n__pycache__/\n",
    )
    .unwrap();
    let pf_ignored: Vec<String> = siv_store::walk_target_files(&dir, &dir)
        .unwrap()
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "sql"))
        .map(|p| {
            p.strip_prefix(&dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    assert_eq!(
        pf_ignored,
        vec!["src/app.sql", "target/gen/g.sql", "target/x.sql"]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn directory_scope_blocks_escaping_symlinks_and_follows_in_project_symlinks() {
    use siv_store::{compute_dir_hash_filtered, scope_files_filtered_in_project};
    let tmp = std::env::temp_dir().join(format!("siv_dirscope_symlink_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("proj");
    let outside = tmp.join("outside");
    std::fs::create_dir_all(proj.join("db")).unwrap();
    std::fs::create_dir_all(proj.join("shared")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(proj.join("db/local.sql"), "1").unwrap();
    std::fs::write(proj.join("shared/common.sql"), "1").unwrap();
    std::fs::write(outside.join("secret.sql"), "1").unwrap();

    // Symlinks escaping `proj` (dir and file) must never be followed.
    std::os::unix::fs::symlink(&outside, proj.join("db/escape_dir")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.sql"), proj.join("db/escape_file.sql"))
        .unwrap();
    // Symlink resolving within `proj` (even outside `db/`) is allowed when `proj` is passed as root.
    std::os::unix::fs::symlink(proj.join("shared"), proj.join("db/in_project")).unwrap();
    // Symlink loop within `proj` must not fail or hang.
    std::os::unix::fs::symlink(proj.join("db"), proj.join("db/loop")).unwrap();

    let pats = vec!["**/*.sql".to_string()];
    let listed: Vec<String> = scope_files_filtered_in_project(&proj.join("db"), &proj, &pats)
        .unwrap()
        .into_iter()
        .map(|(_, rel)| rel)
        .collect();
    assert_eq!(listed, vec!["in_project/common.sql", "local.sql"]);

    // With `db` itself as root, `in_project` escapes `db` and is blocked too.
    let base = compute_dir_hash_filtered(&proj.join("db"), &pats).unwrap();
    std::fs::write(proj.join("shared/common.sql"), "2").unwrap();
    assert_eq!(
        compute_dir_hash_filtered(&proj.join("db"), &pats).unwrap(),
        base,
        "symlink escaping scope root must not be followed"
    );
    std::fs::write(outside.join("secret.sql"), "2").unwrap();
    let after_outside = scope_files_filtered_in_project(&proj.join("db"), &proj, &pats).unwrap();
    assert!(
        after_outside
            .iter()
            .all(|(_, rel)| !rel.contains("escape_")),
        "symlinks escaping project_root must never be listed: {after_outside:?}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn directory_scope_ignores_non_matching_broken_symlinks_and_fails_closed_when_matching() {
    use siv_ir::manifest::CacheScope;
    use siv_store::{run_cli_extractor, scope_files_filtered_in_project};
    let tmp = std::env::temp_dir().join(format!("siv_dirscope_broken_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("proj");
    std::fs::create_dir_all(proj.join("db")).unwrap();
    std::fs::write(proj.join("db/ok.sql"), "SELECT 1;").unwrap();
    // Non-matching broken symlink in an ordinary directory: ignored silently.
    std::os::unix::fs::symlink(proj.join("missing-tool"), proj.join("db/broken_bin")).unwrap();

    let pats = vec!["**/*.sql".to_string()];
    let listed: Vec<String> = scope_files_filtered_in_project(&proj.join("db"), &proj, &pats)
        .unwrap()
        .into_iter()
        .map(|(_, rel)| rel)
        .collect();
    assert_eq!(listed, vec!["ok.sql"]);

    // With empty patterns, stray broken symlinks at depth > 0 are also ignored silently.
    let listed_all: Vec<String> = scope_files_filtered_in_project(&proj.join("db"), &proj, &[])
        .unwrap()
        .into_iter()
        .map(|(_, rel)| rel)
        .collect();
    assert_eq!(listed_all, vec!["ok.sql"]);

    // Matching broken symlink with non-empty patterns must fail closed cleanly.
    std::os::unix::fs::symlink(proj.join("missing.sql"), proj.join("db/broken.sql")).unwrap();
    let err = scope_files_filtered_in_project(&proj.join("db"), &proj, &pats)
        .expect_err("broken symlink matching file_patterns must fail closed");
    assert!(matches!(err, StoreError::Io { .. }), "{err:?}");

    // Directly targeted broken symlink via `run_cli_extractor` must also fail closed.
    let ext_dir = tmp.join("ext");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(ext_dir.join("extract.py"), "pass\n").unwrap();
    let mut manifest = host_manifest("broken_target");
    manifest.extractor.cache_scope = CacheScope::PerTarget;
    let mut rt = host_rt(20_000);
    rt.targets = vec!["db/broken.sql".into()];
    let mut store = FactStore::open_in_memory().unwrap();
    let err = run_cli_extractor(&ext_dir, &manifest, &rt, &proj, &mut store, true)
        .expect_err("directly targeted broken symlink must fail closed");
    assert!(
        matches!(
            &err,
            StoreError::TargetInaccessible { extractor: Some(name), .. }
            if name == "host-broken_target"
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains("broken symlink"), "{err}");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn configured_targets_enforce_project_root_containment_and_preserve_in_project_and_empty_targets() {
    use siv_ir::manifest::CacheScope;
    use siv_store::{run_cli_extractor, scope_files_filtered_in_project, walk_target_files};

    let tmp = std::env::temp_dir().join(format!("siv_target_contain_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("proj");
    let outside = tmp.join("outside_migrations");
    std::fs::create_dir_all(proj.join("shared/migrations")).unwrap();
    std::fs::create_dir_all(proj.join("db")).unwrap();
    std::fs::create_dir_all(proj.join("empty_dir")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        proj.join("shared/migrations/001.sql"),
        "CREATE TABLE t(id INT);",
    )
    .unwrap();
    std::fs::write(outside.join("001.sql"), "CREATE TABLE leak(id INT);").unwrap();

    // 1. In-project symlink target (`db/internal -> ../shared/migrations`) works for both
    //    `per_target` and `per_file` scopes and preserves the logical target path.
    std::os::unix::fs::symlink("../shared/migrations", proj.join("db/internal")).unwrap();
    let pats = vec!["**/*.sql".to_string()];
    let listed: Vec<String> =
        scope_files_filtered_in_project(&proj.join("db/internal"), &proj, &pats)
            .unwrap()
            .into_iter()
            .map(|(_, rel)| rel)
            .collect();
    assert_eq!(listed, vec!["001.sql"]);
    let pf_files = walk_target_files(&proj, &proj.join("db/internal")).unwrap();
    assert_eq!(pf_files, vec![proj.join("db/internal/001.sql")]);

    // 2. Genuine empty directory inside `project_root` succeeds with 0 files.
    let empty_dir = scope_files_filtered_in_project(&proj.join("empty_dir"), &proj, &pats).unwrap();
    assert!(empty_dir.is_empty());
    assert!(
        walk_target_files(&proj, &proj.join("empty_dir"))
            .unwrap()
            .is_empty()
    );

    // 3. Configured target resolving outside `project_root` fails closed with
    //    `TargetEscapesProject` (never escapes containment and never silently returns 0 files).
    std::os::unix::fs::symlink(&outside, proj.join("db/external_link")).unwrap();
    std::os::unix::fs::symlink(&tmp, proj.join("parent_link")).unwrap();

    for escaping in [
        proj.join("db/external_link"),
        proj.join("parent_link/outside_migrations"),
        proj.join("../outside_migrations"),
    ] {
        let dir_err = scope_files_filtered_in_project(&escaping, &proj, &pats)
            .expect_err("escaping directory target must fail closed");
        assert!(
            matches!(dir_err, StoreError::TargetEscapesProject { .. }),
            "expected TargetEscapesProject for {escaping:?}, got {dir_err:?}"
        );
        let pf_err = walk_target_files(&proj, &escaping)
            .expect_err("escaping per_file target must fail closed");
        assert!(
            matches!(pf_err, StoreError::TargetEscapesProject { .. }),
            "expected TargetEscapesProject for {escaping:?}, got {pf_err:?}"
        );
    }

    // 4. End-to-end `run_cli_extractor` surfaces the containment error cleanly for both scopes
    //    and fails closed on a broken symlink target in `per_file` mode as well.
    std::os::unix::fs::symlink(proj.join("no_such_dir"), proj.join("db/broken_link")).unwrap();
    let ext_dir = tmp.join("ext");
    std::fs::create_dir_all(&ext_dir).unwrap();
    std::fs::write(ext_dir.join("extract.py"), "pass\n").unwrap();
    for scope in [CacheScope::PerTarget, CacheScope::PerFile] {
        let mut manifest = host_manifest("contain_check");
        manifest.extractor.cache_scope = scope;
        let mut rt = host_rt(20_000);
        rt.targets = vec!["db/external_link".into()];
        let mut store = FactStore::open_in_memory().unwrap();
        let err = run_cli_extractor(&ext_dir, &manifest, &rt, &proj, &mut store, true)
            .expect_err("escaping target must fail run_cli_extractor");
        assert!(
            matches!(
                &err,
                StoreError::TargetEscapesProject { extractor: Some(name), .. }
                if name == "host-contain_check"
            ),
            "{scope:?}: {err:?}"
        );
        assert!(
            err.to_string()
                .contains("extractor 'host-contain_check' target")
                && err.to_string().contains("outside project root"),
            "{scope:?}: {err}"
        );

        rt.targets = vec!["db/broken_link".into()];
        let err = run_cli_extractor(&ext_dir, &manifest, &rt, &proj, &mut store, true)
            .expect_err("broken symlink target must fail run_cli_extractor");
        assert!(
            matches!(
                &err,
                StoreError::TargetInaccessible { extractor: Some(name), .. }
                if name == "host-contain_check"
            ),
            "{scope:?}: {err:?}"
        );
        assert!(
            err.to_string().contains("broken symlink"),
            "{scope:?}: {err}"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(unix)]
#[test]
fn per_file_symlink_target_honours_root_intermediate_and_child_gitignore_uniformly() {
    use siv_store::walk_target_files;
    let tmp = std::env::temp_dir().join(format!("siv_pf_symlink_gi_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("project");
    std::fs::create_dir_all(proj.join("real_src/ignored_sub")).unwrap();
    std::fs::create_dir_all(proj.join("real_src/nested")).unwrap();
    std::fs::create_dir_all(proj.join("services")).unwrap();

    // A `.gitignore` ABOVE `project_root` must never be consulted (`parents(false)` guarantee).
    std::fs::write(tmp.join(".gitignore"), "*.py\n").unwrap();

    // Root `.gitignore` inside `project_root`.
    std::fs::write(
        proj.join(".gitignore"),
        "*.generated.py\n/services/linked_src/anchored.py\nignored_sub/\nignored_target/\n",
    )
    .unwrap();
    // Intermediate ancestor `.gitignore`.
    std::fs::write(proj.join("services/.gitignore"), "svc_ignored.py\n").unwrap();
    // Child `.gitignore` inside the linked directory, including negation of a root rule.
    std::fs::write(
        proj.join("real_src/.gitignore"),
        "local_ignored.py\n!keep.generated.py\n",
    )
    .unwrap();

    for rel in [
        "real_src/app.py",
        "real_src/skip.generated.py",
        "real_src/keep.generated.py",
        "real_src/anchored.py",
        "real_src/svc_ignored.py",
        "real_src/local_ignored.py",
        "real_src/ignored_sub/deep.py",
        "real_src/nested/ok.py",
        "real_src/nested/skip_nested.generated.py",
    ] {
        std::fs::write(proj.join(rel), "x = 1\n").unwrap();
    }

    // Legitimate in-project symlinked targets.
    std::os::unix::fs::symlink(proj.join("real_src"), proj.join("services/linked_src")).unwrap();
    std::os::unix::fs::symlink(proj.join("real_src"), proj.join("ignored_target")).unwrap();

    let py_rels = |target: &std::path::Path| -> Vec<String> {
        walk_target_files(&proj, target)
            .unwrap()
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "py"))
            .map(|p| {
                p.strip_prefix(&proj)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    };

    assert_eq!(
        py_rels(&proj.join("services/linked_src")),
        vec![
            "services/linked_src/app.py",
            "services/linked_src/keep.generated.py",
            "services/linked_src/nested/ok.py",
        ]
    );
    // Target nested beneath an in-project symlinked ancestor also honours root & ancestor rules.
    assert_eq!(
        py_rels(&proj.join("services/linked_src/nested")),
        vec!["services/linked_src/nested/ok.py"]
    );
    // Symlinked target that is itself git-ignored yields no files.
    assert!(
        walk_target_files(&proj, &proj.join("ignored_target"))
            .unwrap()
            .is_empty()
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

/// An extractor whose escaped descendant keeps stdout open past the leader's exit may have been
/// cut off mid-stream: its (possibly valid-looking) prefix is never accepted or cached.
#[test]
fn extractor_with_abandoned_output_pipes_fails_closed() {
    use siv_store::run_cli_extractor;
    if std::process::Command::new("setsid")
        .arg("--version")
        .output()
        .is_err()
    {
        return; // util-linux `setsid` not installed: nothing to test on this host
    }
    let (ext, proj, manifest) = host_fixture(
        "abandoned",
        r#"import json, subprocess, sys
print(json.dumps({"kind": "entity", "id": "a:1", "type": "T", "attrs": {},
    "source_file": "db/a.sql", "line": 1}), flush=True)
subprocess.Popen(["setsid", "sleep", "4"])  # inherits stdout, outlives the process group
"#,
    );
    let mut store = FactStore::open_in_memory().unwrap();
    let err = run_cli_extractor(&ext, &manifest, &host_rt(20_000), &proj, &mut store, false)
        .expect_err("incomplete capture must not be accepted");
    assert!(matches!(err, StoreError::ExtractorFailed { .. }), "{err}");
    assert!(err.to_string().contains("may be incomplete"), "{err}");
    assert_eq!(
        store.load_all_entities().unwrap().len(),
        0,
        "prefix was stored"
    );
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

// ---- the program `command[0]` resolves to is part of the cache key (ADR-012 amendment 6) ------

#[cfg(unix)]
fn write_program(path: &std::path::Path, version: &str, mtime: Option<std::time::SystemTime>) {
    use std::os::unix::fs::PermissionsExt;
    // Same length for every `version` of the same width, so size never tells them apart.
    std::fs::write(
        path,
        format!(
            "#!/bin/sh\ncat >/dev/null\necho '{{\"kind\":\"entity\",\"id\":\"e\",\"type\":\"T\",\"attrs\":{{\"v\":\"{version}\"}},\"source_file\":\"db/a.sql\",\"line\":1}}'\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    if let Some(t) = mtime {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }
}

#[cfg(unix)]
#[test]
fn the_program_on_path_is_part_of_the_cache_key_and_a_missing_one_fails_like_spawn() {
    use siv_store::run_cli_extractor;
    use std::process::Command;
    // Child mode: this process was started with a PATH that holds `root/bin` first.
    const ROOT: &str = "TEST_SIV_STORE_PROGRAM_ROOT";
    if let Some(root) = std::env::var_os(ROOT) {
        let root = std::path::PathBuf::from(root);
        let (bin, other) = (root.join("bin"), root.join("other"));
        let program = bin.join("siv-fake-extractor");
        let mut manifest = host_manifest("program");
        manifest.extractor.command = vec!["siv-fake-extractor".into()];
        let run = |store: &mut FactStore| {
            run_cli_extractor(
                &root.join("ext"),
                &manifest,
                &host_rt(20_000),
                &root.join("proj"),
                store,
                false,
            )
        };
        let version = |store: &FactStore| store.load_all_entities().unwrap()[0].attrs["v"].clone();
        let mut store = FactStore::open_in_memory().unwrap();

        let s = run(&mut store).unwrap();
        assert_eq!((s.cache_hits, s.scopes_extracted), (0, 1));
        assert_eq!(version(&store), "v1");
        let s = run(&mut store).unwrap();
        assert_eq!(
            (s.cache_hits, s.scopes_extracted),
            (1, 0),
            "warm run is a hit"
        );

        // An upgrade with the same size and the same mtime (package managers preserve both).
        let mtime = std::fs::metadata(&program).unwrap().modified().unwrap();
        write_program(&program, "v2", Some(mtime));
        let s = run(&mut store).unwrap();
        assert_eq!(
            (s.cache_hits, s.scopes_extracted),
            (0, 1),
            "new bytes re-extract"
        );
        assert_eq!(version(&store), "v2");
        let s = run(&mut store).unwrap();
        assert_eq!(s.cache_hits, 1);

        // The same bytes installed elsewhere on PATH keep the cache: the path is not identity.
        std::fs::create_dir_all(&other).unwrap();
        std::fs::rename(&program, other.join("siv-fake-extractor")).unwrap();
        let moved = std::env::join_paths([&other, std::path::Path::new("/usr/bin")]).unwrap();
        // SAFETY: this child is single-threaded in its use of the environment at this point.
        unsafe { std::env::set_var("PATH", &moved) };
        let s = run(&mut store).unwrap();
        assert_eq!((s.cache_hits, s.scopes_extracted), (1, 0));

        // Gone: the run fails with the error the spawn reports, even though every scope is cached.
        std::fs::remove_file(other.join("siv-fake-extractor")).unwrap();
        let err = run(&mut store).expect_err("a command that does not resolve must fail");
        let StoreError::Io { path, source } = err else {
            panic!("expected the spawn error, got {err:?}");
        };
        assert_eq!(path, std::path::PathBuf::from("siv-fake-extractor"));
        // Exactly what launching the same program reports.
        let spawn = siv_process::run_subprocess(
            &siv_process::SubprocessSpec::new("siv-fake-extractor", Vec::<&str>::new())
                .cwd(root.join("proj")),
        )
        .expect_err("spawning a missing program fails");
        let siv_process::SubprocessError::Spawn {
            source: spawn_source,
            ..
        } = spawn
        else {
            panic!("expected a spawn error, got {spawn:?}");
        };
        assert_eq!(source.kind(), spawn_source.kind());
        assert_eq!(source.to_string(), spawn_source.to_string());
        return;
    }
    let (ext, _, _) = host_fixture("program", "");
    let root = ext.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    write_program(&root.join("bin/siv-fake-extractor"), "v1", None);
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "the_program_on_path_is_part_of_the_cache_key_and_a_missing_one_fails_like_spawn",
        ])
        .env(ROOT, &root)
        .env(
            "PATH",
            std::env::join_paths([root.join("bin"), "/usr/bin".into(), "/bin".into()]).unwrap(),
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn siv_env_and_passthrough_env_invalidate_cache() {
    use std::process::Command;
    const ROOT: &str = "TEST_SIV_ENV_FP_ROOT";
    const SIV_KNOB: &str = "SIV_SCIP_INDEX";
    const EXTRA: &str = "TEST_SIV_EXTRA_PASSTHROUGH";
    if let Some(root) = std::env::var_os(ROOT) {
        let root = std::path::PathBuf::from(root);
        let manifest = host_manifest("siv_env_fp");
        let rt = host_rt(20_000); // empty pass_env
        let mut store = FactStore::open(&root.join("cache.db")).unwrap();
        siv_store::run_cli_extractor(
            &root.join("ext"),
            &manifest,
            &rt,
            &root.join("proj"),
            &mut store,
            false,
        )
        .unwrap();
        let ents = store.load_all_entities().unwrap();
        assert_eq!(
            ents[0].attrs["scip"],
            std::env::var(SIV_KNOB).unwrap_or_else(|_| "unset".into())
        );
        assert_eq!(
            ents[0].attrs["extra"],
            std::env::var(EXTRA).unwrap_or_else(|_| "unset".into())
        );
        return;
    }

    let (ext, _, _) = host_fixture(
        "siv_env_fp",
        r#"import json, os
print(json.dumps({
    "kind": "entity",
    "id": "e",
    "type": "T",
    "attrs": {
        "scip": os.getenv("SIV_SCIP_INDEX", "unset"),
        "extra": os.getenv("TEST_SIV_EXTRA_PASSTHROUGH", "unset"),
    },
    "source_file": "db/a.sql",
}))
"#,
    );
    let root = ext.parent().unwrap();
    for (scip, extra) in [
        (Some("idx-1"), None),
        (Some("idx-2"), None),
        (Some("idx-2"), Some("pt-a")),
        (Some("idx-2"), Some("pt-b")),
        (None, Some("pt-b")),
    ] {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "siv_env_and_passthrough_env_invalidate_cache"])
            .env(ROOT, root)
            .env(siv_process::ENV_PASSTHROUGH, EXTRA)
            .env_remove(SIV_KNOB)
            .env_remove(EXTRA);
        if let Some(v) = scip {
            cmd.env(SIV_KNOB, v);
        }
        if let Some(v) = extra {
            cmd.env(EXTRA, v);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn failed_extraction_preserves_prior_cached_facts_on_version_bump_and_pruned_scope() {
    use siv_store::run_cli_extractor;
    let (ext, proj, mut manifest) = host_fixture(
        "preserve_cache",
        r#"import json, sys
data = json.load(sys.stdin)
for t in data["targets"]:
    rel = t["scope_key"]
    print(json.dumps({
        "kind": "entity",
        "id": f"ent:{rel}",
        "type": "T",
        "attrs": {"body": open(t["path"]).read()},
        "source_file": rel,
        "line": 1,
    }))
"#,
    );
    let db = proj.join("db");
    std::fs::write(db.join("b.sql"), "b-v1").unwrap();
    let rt = host_rt(20_000);
    let mut store = FactStore::open_in_memory().unwrap();

    // Seed v0.1.0 cache with both db/a.sql and db/b.sql
    let s = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(s.scopes_extracted, 2);
    assert_eq!(store.load_all_entities().unwrap().len(), 2);

    // Delete db/b.sql, bump version to 0.2.0, and make extractor fail via a failing command.
    std::fs::remove_file(db.join("b.sql")).unwrap();
    manifest.package.version = "0.2.0".into();
    let orig_cmd = manifest.extractor.command.clone();
    manifest.extractor.command = vec!["sh".into(), "-c".into(), "echo boom >&2; exit 3".into()];
    let err = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap_err();
    assert!(matches!(err, StoreError::ExtractorFailed { .. }), "{err:?}");

    // Both previously cached v0.1.0 entities MUST still be present!
    let ids: Vec<String> = store
        .load_all_entities()
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(ids, vec!["ent:db/a.sql", "ent:db/b.sql"]);

    // Now restore working command at v0.2.0: commit must replace a.sql and prune deleted b.sql atomically.
    manifest.extractor.command = orig_cmd;
    let s2 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(s2.scopes_extracted, 1);
    let ids_after: Vec<String> = store
        .load_all_entities()
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(ids_after, vec!["ent:db/a.sql"]);

    // Subsequent warm run is a cache hit (proving v0.2.0 cache_entries were NOT wiped by pruning).
    let s3 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s3.cache_hits, s3.scopes_extracted), (1, 0));

    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[test]
fn normalize_source_file_boundary_and_per_file_parent_traversal_rejected() {
    use siv_ir::manifest::CacheScope;
    use siv_store::run_cli_extractor;

    let tmp = std::env::temp_dir().join(format!("siv_attr_boundary_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let proj = tmp.join("app");
    let sibling = tmp.join("app-other");
    let ext = tmp.join("ext");
    std::fs::create_dir_all(proj.join("db")).unwrap();
    std::fs::create_dir_all(sibling.join("db")).unwrap();
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::write(proj.join("db/a.sql"), "CREATE TABLE a (id INT);").unwrap();
    let sib_file = sibling.join("db/a.sql").canonicalize().unwrap_or_else(|_| {
        std::fs::write(sibling.join("db/a.sql"), "x").unwrap();
        sibling.join("db/a.sql").canonicalize().unwrap()
    });
    if !sib_file.exists() {
        std::fs::write(&sib_file, "x").unwrap();
    }
    let sib_str = sib_file.to_string_lossy().replace('\\', "/");

    let mut manifest = host_manifest("attr_boundary");
    let rt = host_rt(20_000);
    let mut store = FactStore::open_in_memory().unwrap();

    for (scope, sf) in [
        (CacheScope::PerFile, sib_str.as_str()),
        (CacheScope::PerTarget, sib_str.as_str()),
        (CacheScope::PerFile, "../app-other/db/a.sql"),
        (CacheScope::PerFile, "db/../db/a.sql"),
    ] {
        manifest.extractor.cache_scope = scope;
        std::fs::write(
            ext.join("extract.py"),
            format!(
                "import json\nprint(json.dumps({{\"kind\":\"entity\",\"id\":\"e\",\"type\":\"T\",\"attrs\":{{}},\"source_file\":\"{sf}\",\"line\":1}}))\n"
            ),
        )
        .unwrap();
        let err = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, true)
            .expect_err("must reject sibling-prefix and parent-traversal source_file");
        assert!(
            matches!(err, StoreError::UnattributableFact { .. }),
            "scope={scope:?}, sf={sf}: got {err:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn stats_matches_deduplicated_entities_and_relations_via_sql() {
    let mut store = FactStore::open_in_memory().unwrap();
    let rec_a = concat!(
        "{\"kind\":\"entity\",\"id\":\"k8s:worker\",\"type\":\"k8s.Service\",\"attrs\":{\"tier\":\"worker\"},\"source_file\":\"k8s/w1.yaml\",\"line\":1}\n",
        "{\"kind\":\"entity\",\"id\":\"k8s:gw\",\"type\":\"k8s.Gateway\",\"attrs\":{},\"source_file\":\"k8s/w1.yaml\",\"line\":2}\n",
        "{\"kind\":\"relation\",\"name\":\"calls\",\"from\":\"k8s:gw\",\"to\":\"k8s:worker\",\"source_file\":\"k8s/w1.yaml\",\"line\":3}\n",
    );
    // Duplicate k8s:worker with identical payload in a second scope of the same extractor
    let rec_b = concat!(
        "{\"kind\":\"entity\",\"id\":\"k8s:worker\",\"type\":\"k8s.Service\",\"attrs\":{\"tier\":\"worker\"},\"source_file\":\"k8s/w2.yaml\",\"line\":1}\n",
        "{\"kind\":\"relation\",\"name\":\"calls\",\"from\":\"k8s:gw\",\"to\":\"k8s:worker\",\"source_file\":\"k8s/w2.yaml\",\"line\":2}\n",
    );
    // Same entity ID under a DIFFERENT extractor must be counted separately
    let rec_sql = concat!(
        "{\"kind\":\"entity\",\"id\":\"k8s:worker\",\"type\":\"sql.Table\",\"attrs\":{},\"source_file\":\"db/t.sql\",\"line\":1}\n",
        "{\"kind\":\"relation\",\"name\":\"owns\",\"from\":\"k8s:worker\",\"to\":\"k8s:worker\",\"source_file\":\"db/t.sql\",\"line\":2}\n",
    );
    let (ra, _) = siv_store::parse_jsonl(Cursor::new(rec_a)).unwrap();
    let (rb, _) = siv_store::parse_jsonl(Cursor::new(rec_b)).unwrap();
    let (rs, _) = siv_store::parse_jsonl(Cursor::new(rec_sql)).unwrap();
    store
        .replace_scope_facts("yaml", "0.1.0", "k8s/w1.yaml", "h1", &ra)
        .unwrap();
    store
        .replace_scope_facts("yaml", "0.1.0", "k8s/w2.yaml", "h2", &rb)
        .unwrap();
    store
        .replace_scope_facts("sql", "0.1.0", "db/t.sql", "h3", &rs)
        .unwrap();

    let st = store.stats().unwrap();
    assert_eq!(st.total_entities, 3);
    assert_eq!(st.total_relations, 3);
    assert_eq!(st.entities_by_extractor["yaml"], 2);
    assert_eq!(st.entities_by_extractor["sql"], 1);
    assert_eq!(st.entities_by_type["k8s.Service"], 1);
    assert_eq!(st.entities_by_type["k8s.Gateway"], 1);
    assert_eq!(st.entities_by_type["sql.Table"], 1);
    assert_eq!(st.relations_by_name["calls"], 2);
    assert_eq!(st.relations_by_name["owns"], 1);
}

#[test]
fn no_cache_skips_program_hash_and_never_poisons_cached_run() {
    use siv_store::run_cli_extractor;
    let (ext, proj, manifest) = host_fixture(
        "nocache_fp",
        "import json\nprint(json.dumps({\"kind\":\"entity\",\"id\":\"e\",\"type\":\"T\",\"attrs\":{},\"source_file\":\"db/a.sql\",\"line\":1}))\n",
    );
    let rt = host_rt(20_000);
    let mut store = FactStore::open_in_memory().unwrap();

    let s1 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, true).unwrap();
    assert_eq!((s1.cache_hits, s1.scopes_extracted), (0, 1));

    // A subsequent cached run must miss (since no_cache stored the uncached sentinel) and then hit.
    let s2 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s2.cache_hits, s2.scopes_extracted), (0, 1));
    let s3 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s3.cache_hits, s3.scopes_extracted), (1, 0));

    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[test]
fn per_file_preserves_selection_across_cache_modes_rejections_and_ordinary_pruning() {
    use siv_store::run_cli_extractor;
    let script = r#"import json, os, sys
payload = json.load(sys.stdin)
root = payload["project_root"]
print(json.dumps({"kind": "header", "schema_version": 1}))
for target in payload["targets"]:
    for path in target["files"]:
        rel = os.path.relpath(path, root).replace("\\", "/")
        print(json.dumps({
            "kind": "entity",
            "id": f"sql:{rel}",
            "type": "sql.Table",
            "attrs": {},
            "source_file": rel,
            "line": 1,
        }))
"#;
    let (ext, proj, mut manifest) = host_fixture("pf_compat_lifecycle", script);
    manifest.extractor.file_patterns = vec!["**/*.sql".into()];
    // Non-gitignored `venv/` directory alongside `src/` under target `.` (historical per_file behavior).
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::create_dir_all(proj.join("venv")).unwrap();
    std::fs::write(proj.join("src/app.sql"), "CREATE TABLE a (id INT);").unwrap();
    std::fs::write(proj.join("venv/keep.sql"), "CREATE TABLE v (id INT);").unwrap();
    let _ = std::fs::remove_dir_all(proj.join("db"));

    let mut rt = host_rt(20_000);
    rt.targets = vec![".".into()];
    let mut store = FactStore::open_in_memory().unwrap();

    // Add a manual scope (`siv ingest`) sharing the same extractor_id to verify preservation.
    let manual_jsonl = r#"{"kind":"entity","id":"sql:manual","type":"sql.Table","attrs":{},"source_file":"manual.sql","line":1}"#;
    siv_store::ingest_jsonl(
        &mut store,
        Cursor::new(manual_jsonl),
        &manifest.package.name,
        "manual.sql",
    )
    .unwrap();

    // 1. Initial cached extraction includes both `src/app.sql` and non-gitignored `venv/keep.sql`.
    let s1 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s1.cache_hits, s1.scopes_extracted), (0, 2));
    let expected_ids = || -> Vec<String> {
        vec![
            "sql:manual".into(),
            "sql:src/app.sql".into(),
            "sql:venv/keep.sql".into(),
        ]
    };
    let current_ids = |store: &FactStore| -> Vec<String> {
        let mut ids: Vec<String> = store
            .load_all_entities()
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(current_ids(&store), expected_ids());

    // 2. Warm cached run and cold `--no-cache` run produce identical selection and facts.
    let s2 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s2.cache_hits, s2.scopes_extracted), (2, 0));
    assert_eq!(current_ids(&store), expected_ids());

    let s3 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, true).unwrap();
    assert_eq!((s3.cache_hits, s3.scopes_extracted), (0, 2));
    assert_eq!(current_ids(&store), expected_ids());

    // Re-populate cached hashes cleanly, then verify rejections preserve all scopes, facts, and manual entries.
    let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    let stats_before_err = store.stats().unwrap();

    let mut bad_pat_manifest = manifest.clone();
    bad_pat_manifest.extractor.file_patterns = vec!["[unclosed".into()];
    assert!(run_cli_extractor(&ext, &bad_pat_manifest, &rt, &proj, &mut store, false).is_err());
    assert_eq!(store.stats().unwrap(), stats_before_err);
    assert_eq!(current_ids(&store), expected_ids());

    // Extractor failure on re-extraction also preserves prior cached scopes and manual scope.
    std::fs::write(ext.join("extract.py"), "import sys; sys.exit(1)\n").unwrap();
    assert!(run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).is_err());
    assert_eq!(store.stats().unwrap(), stats_before_err);
    assert_eq!(current_ids(&store), expected_ids());

    // 3. Ordinary pruning: restore valid extractor and ignore `venv/` via `.gitignore`;
    //    only `venv/keep.sql` is pruned while `src/app.sql` and `sql:manual` stay intact.
    std::fs::write(ext.join("extract.py"), script).unwrap();
    std::fs::write(proj.join(".gitignore"), "venv/\n").unwrap();
    let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(
        current_ids(&store),
        vec!["sql:manual".to_string(), "sql:src/app.sql".to_string()]
    );

    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn declared_targets_fail_closed_on_missing_typo_and_broken_intermediate_paths_preserving_sqlite() {
    use siv_ir::manifest::CacheScope;
    use siv_store::run_cli_extractor;

    let script = r#"import json, os, sys
payload = json.load(sys.stdin)
root = payload["project_root"]
print(json.dumps({"kind": "header", "schema_version": 1}))
for target in payload["targets"]:
    for path in target["files"]:
        rel = os.path.relpath(path, root).replace("\\", "/")
        print(json.dumps({
            "kind": "entity",
            "id": f"item:{rel}",
            "type": "raw.Item",
            "attrs": {},
            "source_file": rel,
            "line": 1,
        }))
"#;

    for scope in [CacheScope::PerTarget, CacheScope::PerFile] {
        let tag = match scope {
            CacheScope::PerTarget => "dir",
            CacheScope::PerFile => "pf",
        };
        let (ext, proj, mut manifest) = host_fixture(&format!("target_inacc_{tag}"), script);
        manifest.extractor.cache_scope = scope;
        manifest.extractor.file_patterns = vec!["**/*.txt".into()];
        let _ = std::fs::remove_dir_all(proj.join("db"));

        // Valid multi-target layout: `ok_dir/a.txt` + valid in-project symlink `linked_dir -> real_dir`
        // with nested `sub/b.txt`, plus a regular file, a broken symlink, and an escaping symlink.
        std::fs::create_dir_all(proj.join("ok_dir")).unwrap();
        std::fs::create_dir_all(proj.join("real_dir/sub")).unwrap();
        std::fs::write(proj.join("ok_dir/a.txt"), "1").unwrap();
        std::fs::write(proj.join("real_dir/sub/b.txt"), "2").unwrap();
        std::fs::write(proj.join("regular_file.txt"), "not a dir").unwrap();
        std::os::unix::fs::symlink(proj.join("real_dir"), proj.join("linked_dir")).unwrap();
        std::os::unix::fs::symlink(proj.join("does_not_exist"), proj.join("broken_link")).unwrap();
        let outside = ext.parent().unwrap().join("outside_dir");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, proj.join("external_link")).unwrap();

        let mut store = FactStore::open_in_memory().unwrap();
        // Add a manual scope (`siv ingest`) to confirm preservation across errors AND pruning.
        siv_store::ingest_jsonl(
            &mut store,
            Cursor::new(
                r#"{"kind":"entity","id":"item:manual","type":"raw.Item","attrs":{},"source_file":"manual.txt","line":1}"#,
            ),
            "manual-ext",
            "manual.txt",
        )
        .unwrap();

        // 1. Valid multi-target (normal dir + valid in-project symlinked intermediate) succeeds
        //    consistently with cache and `--no-cache`.
        let mut rt = host_rt(20_000);
        rt.targets = vec!["ok_dir".into(), "linked_dir/sub".into()];
        let s1 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
        assert_eq!((s1.cache_hits, s1.scopes_extracted), (0, 2), "{scope:?}");
        let s2 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
        assert_eq!((s2.cache_hits, s2.scopes_extracted), (2, 0), "{scope:?}");
        let s3 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, true).unwrap();
        assert_eq!((s3.cache_hits, s3.scopes_extracted), (0, 2), "{scope:?}");
        // Re-populate cached hashes cleanly before testing failure preservation.
        let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();

        let snapshot = |store: &FactStore| -> (siv_store::FactStoreStats, Vec<String>, i64) {
            let mut ids: Vec<String> = store
                .load_all_entities()
                .unwrap()
                .into_iter()
                .map(|e| e.id)
                .collect();
            ids.sort();
            let cache_rows: i64 = store
                .connection()
                .query_row("SELECT COUNT(*) FROM cache_entries", [], |r| r.get(0))
                .unwrap();
            (store.stats().unwrap(), ids, cache_rows)
        };
        let before = snapshot(&store);
        assert_eq!(
            before.1,
            vec![
                "item:linked_dir/sub/b.txt".to_string(),
                "item:manual".to_string(),
                "item:ok_dir/a.txt".to_string(),
            ],
            "{scope:?}"
        );

        // 2. Every inaccessible declared target alongside valid `ok_dir` must fail closed in BOTH
        //    cached (`no_cache = false`) and uncached (`no_cache = true`) runs, leaving SQLite
        //    completely untouched (no partial-coverage PASS, no pruning of prior scopes).
        let inaccessible_cases = [
            ("broken_final_symlink", "broken_link", "broken symlink"),
            (
                "broken_intermediate_symlink",
                "broken_link/sub",
                "broken intermediate symlink",
            ),
            (
                "non_directory_intermediate",
                "regular_file.txt/sub",
                "not a directory",
            ),
            ("typo_target", "ok_dri", "does not exist"),
            (
                "missing_nested_target",
                "ok_dir/no_such_subdir",
                "does not exist",
            ),
        ];
        for (label, bad_target, needle) in inaccessible_cases {
            rt.targets = vec!["ok_dir".into(), bad_target.into()];
            for no_cache in [false, true] {
                let err = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, no_cache)
                    .expect_err(&format!(
                        "{scope:?}/{label}/no_cache={no_cache}: must fail closed"
                    ));
                assert!(
                    matches!(
                        &err,
                        StoreError::TargetInaccessible { extractor: Some(name), .. }
                        if name == &manifest.package.name
                    ),
                    "{scope:?}/{label}: {err:?}"
                );
                assert!(
                    err.to_string().contains(needle),
                    "{scope:?}/{label}: expected '{needle}' in '{err}'"
                );
                assert_eq!(
                    snapshot(&store),
                    before,
                    "{scope:?}/{label}/no_cache={no_cache}: SQLite must remain untouched on error"
                );
            }
        }

        // 3. Escaping intermediate symlink (even with non-existent suffix) and lexical `..` escape
        //    with non-existent suffix fail closed with `TargetEscapesProject` and preserve SQLite.
        for bad_target in ["external_link/missing_sub", "../nonexistent_outside"] {
            rt.targets = vec!["ok_dir".into(), bad_target.into()];
            for no_cache in [false, true] {
                let err = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, no_cache)
                    .expect_err(&format!(
                        "{scope:?}/{bad_target}/no_cache={no_cache}: must fail closed"
                    ));
                assert!(
                    matches!(
                        &err,
                        StoreError::TargetEscapesProject { extractor: Some(name), .. }
                        if name == &manifest.package.name
                    ),
                    "{scope:?}/{bad_target}: {err:?}"
                );
                assert_eq!(snapshot(&store), before);
            }
        }

        // 4. Deliberate removal from configuration (`targets = ["ok_dir"]`) succeeds and prunes
        //    ONLY the removed target's non-manual scope while preserving `ok_dir` and manual facts.
        rt.targets = vec!["ok_dir".into()];
        let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
        let after_deliberate = snapshot(&store);
        assert_eq!(
            after_deliberate.1,
            vec!["item:manual".to_string(), "item:ok_dir/a.txt".to_string()],
            "{scope:?}"
        );

        let _ = std::fs::remove_dir_all(ext.parent().unwrap());
    }
}

#[cfg(unix)]
#[test]
fn directory_scope_upgrade_preserves_grouping_relations_cache_containment_and_failure_state() {
    use siv_ir::manifest::CacheScope;
    use siv_store::run_cli_extractor;

    // A single-scope per_target extractor that groups files across subdirectories (including
    // `target/` and `venv/`), emitting one entity per file and cross-file relations from the root
    // file to every nested file in the same scope.
    let script = r#"import json, os, sys
payload = json.load(sys.stdin)
root = payload["project_root"]
print(json.dumps({"kind": "header", "schema_version": 1}))
for target in payload["targets"]:
    rels = [os.path.relpath(p, root).replace("\\", "/") for p in target["files"]]
    for rel in rels:
        print(json.dumps({
            "kind": "entity",
            "id": f"node:{rel}",
            "type": "raw.Node",
            "attrs": {"scope": target["scope_key"]},
            "source_file": rel,
            "line": 1,
        }))
    if len(rels) >= 2:
        anchor = rels[0]
        for other in rels[1:]:
            print(json.dumps({
                "kind": "relation",
                "name": "raw.Node.links",
                "from": f"node:{anchor}",
                "to": f"node:{other}",
                "source_file": anchor,
                "line": 2,
            }))
"#;
    let (ext, proj, mut manifest) = host_fixture("dir_upgrade_compat", script);
    manifest.extractor.cache_scope = CacheScope::PerTarget;
    manifest.extractor.file_patterns = vec!["**/*.sql".into()];

    std::fs::create_dir_all(proj.join("db/target")).unwrap();
    std::fs::create_dir_all(proj.join("db/venv")).unwrap();
    std::fs::create_dir_all(proj.join("db/.siv")).unwrap();
    std::fs::create_dir_all(proj.join("db/node_modules/.bin")).unwrap();
    std::fs::write(proj.join("db/001_root.sql"), "root").unwrap();
    std::fs::write(proj.join("db/target/002_alter.sql"), "alter").unwrap();
    std::fs::write(proj.join("db/venv/003_extra.sql"), "extra").unwrap();
    std::fs::write(proj.join("db/.siv/cache.sql"), "ignored-siv").unwrap();
    // Stray non-matching broken symlink and escaping symlink below target: must not crash or leak.
    std::os::unix::fs::symlink(
        proj.join("no_such_bin"),
        proj.join("db/node_modules/.bin/tool"),
    )
    .unwrap();
    let outside = ext.parent().unwrap().join("outside_sql");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.sql"), "secret").unwrap();
    std::os::unix::fs::symlink(&outside, proj.join("db/escape_dir")).unwrap();
    let _ = std::fs::remove_file(proj.join("db/a.sql"));

    let db_path = FactStore::default_db_path(&proj);
    let mut store = FactStore::open(&db_path).unwrap();

    // Seed persistent on-disk SQLite with a pre-upgrade `main` cache entry for scope `"db"`
    // (stale content hash forces re-extraction on upgrade) plus a manual `siv ingest` scope.
    let legacy_jsonl = concat!(
        "{\"kind\":\"entity\",\"id\":\"node:db/001_root.sql\",\"type\":\"raw.Node\",\"attrs\":{\"scope\":\"db\"},\"source_file\":\"db/001_root.sql\",\"line\":1}\n",
        "{\"kind\":\"entity\",\"id\":\"node:db/target/002_alter.sql\",\"type\":\"raw.Node\",\"attrs\":{\"scope\":\"db\"},\"source_file\":\"db/target/002_alter.sql\",\"line\":1}\n",
        "{\"kind\":\"entity\",\"id\":\"node:db/venv/003_extra.sql\",\"type\":\"raw.Node\",\"attrs\":{\"scope\":\"db\"},\"source_file\":\"db/venv/003_extra.sql\",\"line\":1}\n",
        "{\"kind\":\"relation\",\"name\":\"raw.Node.links\",\"from\":\"node:db/001_root.sql\",\"to\":\"node:db/target/002_alter.sql\",\"source_file\":\"db/001_root.sql\",\"line\":2}\n",
        "{\"kind\":\"relation\",\"name\":\"raw.Node.links\",\"from\":\"node:db/001_root.sql\",\"to\":\"node:db/venv/003_extra.sql\",\"source_file\":\"db/001_root.sql\",\"line\":2}\n",
    );
    let (legacy_recs, _) = siv_store::parse_jsonl(Cursor::new(legacy_jsonl)).unwrap();
    store
        .replace_scope_facts(
            &manifest.package.name,
            &manifest.package.version,
            "db",
            "legacy-main-hash",
            &legacy_recs,
        )
        .unwrap();
    siv_store::ingest_jsonl(
        &mut store,
        Cursor::new(
            r#"{"kind":"entity","id":"node:manual","type":"raw.Node","attrs":{},"source_file":"manual.sql","line":1}"#,
        ),
        "manual-ext",
        "manual.sql",
    )
    .unwrap();
    drop(store);

    let snapshot = |db: &std::path::Path| -> (Vec<String>, Vec<(String, String)>) {
        let s = FactStore::open(db).unwrap();
        let mut ents: Vec<String> = s
            .load_all_entities()
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        ents.sort();
        let mut rels: Vec<(String, String)> = s
            .load_all_relations()
            .unwrap()
            .into_iter()
            .map(|r| (r.from_id, r.to_ids.join(",")))
            .collect();
        rels.sort();
        (ents, rels)
    };

    let expected_ents = vec![
        "node:db/001_root.sql".to_string(),
        "node:db/target/002_alter.sql".to_string(),
        "node:db/venv/003_extra.sql".to_string(),
        "node:manual".to_string(),
    ];
    let expected_rels = vec![
        (
            "node:db/001_root.sql".to_string(),
            "node:db/target/002_alter.sql".to_string(),
        ),
        (
            "node:db/001_root.sql".to_string(),
            "node:db/venv/003_extra.sql".to_string(),
        ),
    ];
    assert_eq!(
        snapshot(&db_path),
        (expected_ents.clone(), expected_rels.clone())
    );

    let mut rt = host_rt(20_000);
    rt.targets = vec!["db".into()];

    // 1. Upgrade run over persistent SQLite (no config changes): preserves full single-scope
    //    inventory, cross-subdirectory relations, and manual facts; skips `.siv/` and external symlink.
    {
        let mut store = FactStore::open(&db_path).unwrap();
        let s1 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
        assert_eq!((s1.cache_hits, s1.scopes_extracted), (0, 1));
    }
    assert_eq!(
        snapshot(&db_path),
        (expected_ents.clone(), expected_rels.clone())
    );

    // 2. Warm cached run hits cache; cold `--no-cache` produces identical entities and relations.
    {
        let mut store = FactStore::open(&db_path).unwrap();
        let s2 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
        assert_eq!((s2.cache_hits, s2.scopes_extracted), (1, 0));
    }
    assert_eq!(
        snapshot(&db_path),
        (expected_ents.clone(), expected_rels.clone())
    );
    {
        let mut store = FactStore::open(&db_path).unwrap();
        let s3 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, true).unwrap();
        assert_eq!((s3.cache_hits, s3.scopes_extracted), (0, 1));
    }
    assert_eq!(
        snapshot(&db_path),
        (expected_ents.clone(), expected_rels.clone())
    );

    // Re-populate cached hash, then verify containment rejections and extractor failures preserve
    // the full committed SQLite state (entities, relations, and manual scope).
    {
        let mut store = FactStore::open(&db_path).unwrap();
        let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();

        let mut esc_rt = rt.clone();
        esc_rt.targets = vec!["db".into(), "../outside_sql".into()];
        let err =
            run_cli_extractor(&ext, &manifest, &esc_rt, &proj, &mut store, false).unwrap_err();
        assert!(
            matches!(err, StoreError::TargetEscapesProject { .. }),
            "{err:?}"
        );

        let mut miss_rt = rt.clone();
        miss_rt.targets = vec!["db".into(), "db/missing".into()];
        let err =
            run_cli_extractor(&ext, &manifest, &miss_rt, &proj, &mut store, false).unwrap_err();
        assert!(
            matches!(err, StoreError::TargetInaccessible { .. }),
            "{err:?}"
        );

        // Extractor failure after mutating a file inside `db/target/` leaves full committed state intact.
        std::fs::write(proj.join("db/target/002_alter.sql"), "alter-v2").unwrap();
        std::fs::write(ext.join("extract.py"), "import sys; sys.exit(2)\n").unwrap();
        let err = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap_err();
        assert!(matches!(err, StoreError::ExtractorFailed { .. }), "{err:?}");
    }
    assert_eq!(snapshot(&db_path), (expected_ents, expected_rels));

    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn directory_scope_rejects_overlapping_targets_and_recovers_enclosing_scope_when_pruning_nested_legacy_scope()
 {
    use siv_ir::manifest::CacheScope;
    use siv_store::{run_cli_extractor, validate_extractor_targets};

    let script = r#"import json, os, sys
payload = json.load(sys.stdin)
root = payload["project_root"]
print(json.dumps({"kind": "header", "schema_version": 1}))
for target in payload["targets"]:
    rels = [os.path.relpath(p, root).replace("\\", "/") for p in target["files"]]
    for rel in rels:
        print(json.dumps({
            "kind": "entity",
            "id": f"node:{rel}",
            "type": "raw.Node",
            "attrs": {"scope": target["scope_key"]},
            "source_file": rel,
            "line": 1,
        }))
    if len(rels) >= 2:
        anchor = rels[0]
        for other in rels[1:]:
            print(json.dumps({
                "kind": "relation",
                "name": "raw.Node.links",
                "from": f"node:{anchor}",
                "to": f"node:{other}",
                "source_file": anchor,
                "line": 2,
            }))
"#;
    let (ext, proj, mut manifest) = host_fixture("dir_overlap_prune", script);
    manifest.extractor.cache_scope = CacheScope::PerTarget;
    manifest.extractor.file_patterns = vec!["**/*.sql".into()];
    let _ = std::fs::remove_dir_all(proj.join("db"));

    std::fs::create_dir_all(proj.join("app/target")).unwrap();
    std::fs::create_dir_all(proj.join("app2")).unwrap();
    std::fs::create_dir_all(proj.join("indirect_a")).unwrap();
    std::fs::create_dir_all(proj.join("indirect_b")).unwrap();
    std::fs::write(proj.join("app/001.sql"), "a1").unwrap();
    std::fs::write(proj.join("app/target/002.sql"), "a2").unwrap();
    std::fs::write(proj.join("app2/003.sql"), "b1").unwrap();
    std::fs::write(proj.join("indirect_a/a.sql"), "ia").unwrap();
    std::fs::write(proj.join("indirect_b/b.sql"), "ib").unwrap();
    std::os::unix::fs::symlink(proj.join("app/target"), proj.join("alias_target")).unwrap();
    std::os::unix::fs::symlink(proj.join("indirect_b"), proj.join("indirect_a/link_b")).unwrap();

    let db_path = FactStore::default_db_path(&proj);
    let mut store = FactStore::open(&db_path).unwrap();

    // Add a manual scope (`siv ingest`) sharing the same extractor_id to verify preservation.
    siv_store::ingest_jsonl(
        &mut store,
        Cursor::new(
            r#"{"kind":"entity","id":"node:manual","type":"raw.Node","attrs":{},"source_file":"manual.sql","line":1}"#,
        ),
        &manifest.package.name,
        "app/target/manual.sql",
    )
    .unwrap();

    let snapshot = |store: &FactStore| -> (Vec<String>, Vec<(String, String)>, Vec<String>) {
        let mut ents: Vec<String> = store
            .load_all_entities()
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect();
        ents.sort();
        let mut rels: Vec<(String, String)> = store
            .load_all_relations()
            .unwrap()
            .into_iter()
            .map(|r| (r.from_id, r.to_ids.join(",")))
            .collect();
        rels.sort();
        let scopes = store.non_manual_scope_keys(&manifest.package.name).unwrap();
        (ents, rels, scopes)
    };

    // 1. Disjoint sibling targets (`app` and `app2`) succeed and do NOT trigger false overlap.
    let mut rt = host_rt(20_000);
    rt.targets = vec!["app".into(), "app2".into()];
    validate_extractor_targets(&manifest, &rt, &proj).unwrap();
    let s1 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s1.cache_hits, s1.scopes_extracted), (0, 2));
    let before_overlap = snapshot(&store);
    assert_eq!(
        before_overlap.0,
        vec![
            "node:app/001.sql",
            "node:app/target/002.sql",
            "node:app2/003.sql",
            "node:manual",
        ]
    );
    assert_eq!(
        before_overlap.1,
        vec![("node:app/001.sql".into(), "node:app/target/002.sql".into())]
    );

    // 2. Overlapping `per_target` targets (nested lexical, root `.`, duplicate normalized,
    //    canonical symlink alias, and indirect file symlink overlap) all fail closed with
    //    `OverlappingTargets` without mutating SQLite or manual scopes.
    let overlapping_cases = [
        vec!["app", "app/target"],
        vec![".", "app"],
        vec!["app", "./app"],
        vec!["app", "alias_target"],
        vec!["indirect_a", "indirect_b"],
    ];
    for targets in overlapping_cases {
        let mut bad_rt = rt.clone();
        bad_rt.targets = targets.iter().map(|s| (*s).into()).collect();
        for no_cache in [false, true] {
            let err = run_cli_extractor(&ext, &manifest, &bad_rt, &proj, &mut store, no_cache)
                .expect_err(&format!("must reject overlap {targets:?}"));
            assert!(
                matches!(err, StoreError::OverlappingTargets { .. }),
                "targets={targets:?}: got {err:?}"
            );
            assert_eq!(snapshot(&store), before_overlap);
        }
    }

    // 3. Removing an UNRELATED sibling (`app2`) keeps `app` as a warm cache hit and preserves manual facts.
    rt.targets = vec!["app".into()];
    let s_prune_sibling =
        run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(
        (s_prune_sibling.cache_hits, s_prune_sibling.scopes_extracted),
        (1, 0),
        "pruning unrelated sibling must keep `app` cached"
    );
    assert_eq!(
        snapshot(&store).0,
        vec!["node:app/001.sql", "node:app/target/002.sql", "node:manual",]
    );
    assert_eq!(snapshot(&store).2, vec!["app".to_string()]);

    // 4. Simulate a legacy persistent SQLite cache created on `main`/`1f9b953` where BOTH `"app"`
    //    and `"app/target"` were cached, with `"app"` holding the CURRENT full-dir hash while
    //    `app/target/002.sql` facts lived ONLY under scope `"app/target"`.
    let app_current_hash: String = store
        .connection()
        .query_row(
            "SELECT content_hash FROM cache_entries WHERE extractor_id = ?1 AND scope_key = 'app'",
            rusqlite::params![&manifest.package.name],
            |r| r.get(0),
        )
        .unwrap();
    let (app_only_recs, _) = siv_store::parse_jsonl(Cursor::new(
        r#"{"kind":"entity","id":"node:app/001.sql","type":"raw.Node","attrs":{"scope":"app"},"source_file":"app/001.sql","line":1}"#,
    ))
    .unwrap();
    let (child_recs, _) = siv_store::parse_jsonl(Cursor::new(
        r#"{"kind":"entity","id":"node:app/target/002.sql","type":"raw.Node","attrs":{"scope":"app/target"},"source_file":"app/target/002.sql","line":1}"#,
    ))
    .unwrap();
    store
        .replace_scope_facts(
            &manifest.package.name,
            &manifest.package.version,
            "app",
            &app_current_hash,
            &app_only_recs,
        )
        .unwrap();
    store
        .replace_scope_facts(
            &manifest.package.name,
            &manifest.package.version,
            "app/target",
            "legacy-child-hash",
            &child_recs,
        )
        .unwrap();
    assert_eq!(
        store.non_manual_scope_keys(&manifest.package.name).unwrap(),
        vec!["app".to_string(), "app/target".to_string()]
    );

    // Now run with `targets = ["app"]` in WARM mode (`no_cache = false`):
    // pruning `"app/target"` MUST invalidate `"app"` so `"app"` re-extracts both files and their
    // cross-file relation instead of serving a cache hit with missing nested facts!
    let s_recover = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(
        (s_recover.cache_hits, s_recover.scopes_extracted),
        (0, 1),
        "pruning nested legacy scope must force enclosing scope re-extraction"
    );
    let recovered = snapshot(&store);
    assert_eq!(
        recovered.0,
        vec!["node:app/001.sql", "node:app/target/002.sql", "node:manual",]
    );
    assert_eq!(
        recovered.1,
        vec![("node:app/001.sql".into(), "node:app/target/002.sql".into())]
    );
    assert_eq!(recovered.2, vec!["app".to_string()]);

    // Subsequent warm run hits cache cleanly; cold `--no-cache` matches identically.
    let s_warm = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s_warm.cache_hits, s_warm.scopes_extracted), (1, 0));
    assert_eq!(snapshot(&store), recovered);
    let s_cold = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, true).unwrap();
    assert_eq!((s_cold.cache_hits, s_cold.scopes_extracted), (0, 1));
    assert_eq!(snapshot(&store), recovered);

    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn posix_symlink_parent_traversal_and_equivalent_targets_work_for_both_scopes_with_containment() {
    use siv_ir::manifest::CacheScope;
    use siv_store::{run_cli_extractor, scope_files_filtered_in_project, walk_target_files};

    let script = r#"import json, os, sys
payload = json.load(sys.stdin)
root = payload["project_root"]
print(json.dumps({"kind": "header", "schema_version": 1}))
for target in payload["targets"]:
    for path in target["files"]:
        rel = os.path.relpath(path, root).replace("\\", "/")
        print(json.dumps({
            "kind": "entity",
            "id": f"ent:{rel}",
            "type": "raw.Item",
            "attrs": {},
            "source_file": rel,
            "line": 1,
        }))
        print(json.dumps({
            "kind": "relation",
            "name": "raw.Item.self_ref",
            "from": f"ent:{rel}",
            "to": f"ent:{rel}",
            "source_file": rel,
            "line": 2,
        }))
"#;

    for scope in [CacheScope::PerFile, CacheScope::PerTarget] {
        let tag = match scope {
            CacheScope::PerFile => "pf",
            CacheScope::PerTarget => "dir",
        };
        let (ext, proj, mut manifest) = host_fixture(&format!("posix_equiv_{tag}"), script);
        manifest.extractor.cache_scope = scope;
        manifest.extractor.file_patterns = vec!["**/*.sql".into()];
        let _ = std::fs::remove_dir_all(proj.join("db"));

        // Layout:
        //   a/                       (sibling directory for `a/../b`)
        //   b/item.sql               (populated directory)
        //   b/sub/                   (symlink target for `link -> b/sub`)
        //   b/empty/                 (genuine empty directory reached via `link/../empty`)
        //   link -> b/sub
        //   top_link -> .            (for containment check `top_link/../outside`)
        //   broken_link -> no_such   (for `broken_link/../empty`)
        //   ext_link -> outside/sub  (for containment check `ext_link/../ok`)
        //   regular.txt              (non-directory intermediate `regular.txt/../b`)
        let outside = ext.parent().unwrap().join("outside_posix");
        std::fs::create_dir_all(outside.join("sub")).unwrap();
        std::fs::create_dir_all(proj.join("a")).unwrap();
        std::fs::create_dir_all(proj.join("b/sub")).unwrap();
        std::fs::create_dir_all(proj.join("b/empty")).unwrap();
        std::fs::write(proj.join("b/item.sql"), "SELECT 1;").unwrap();
        std::fs::write(proj.join("regular.txt"), "not a dir").unwrap();
        std::os::unix::fs::symlink(proj.join("b/sub"), proj.join("link")).unwrap();
        std::os::unix::fs::symlink(&proj, proj.join("top_link")).unwrap();
        std::os::unix::fs::symlink(proj.join("no_such"), proj.join("broken_link")).unwrap();
        std::os::unix::fs::symlink(outside.join("sub"), proj.join("ext_link")).unwrap();

        // 1. POSIX `link/../empty` resolves `link` -> `b/sub`, then `..` -> `b`, then `empty` ->
        //    `b/empty` (inside project_root), NOT `ROOT/empty`!
        let empty_target = proj.join("link/../empty");
        assert!(
            walk_target_files(&proj, &empty_target).unwrap().is_empty(),
            "{scope:?}: link/../empty must succeed as empty directory"
        );
        assert!(
            scope_files_filtered_in_project(
                &empty_target,
                &proj,
                &manifest.extractor.file_patterns
            )
            .unwrap()
            .is_empty(),
            "{scope:?}: directory walk of link/../empty must succeed as empty directory"
        );

        // Once a file exists inside `b/empty/`, `link/../empty` discovers it cleanly.
        std::fs::write(proj.join("b/empty/found.sql"), "SELECT 2;").unwrap();
        let pf_found = walk_target_files(&proj, &empty_target).unwrap();
        assert_eq!(pf_found, vec![proj.join("b/empty/found.sql")]);
        let dir_found: Vec<String> = scope_files_filtered_in_project(
            &empty_target,
            &proj,
            &manifest.extractor.file_patterns,
        )
        .unwrap()
        .into_iter()
        .map(|(_, rel)| rel)
        .collect();
        assert_eq!(dir_found, vec!["found.sql"]);

        // 2. Containment & accessibility controls across symlink + `..` combinations.
        for escaping in [
            "ext_link/../ok",
            "top_link/../outside",
            "a/../../outside",
            "link/../../../outside",
        ] {
            let mut bad_rt = host_rt(20_000);
            bad_rt.targets = vec![escaping.into()];
            let mut tmp_store = FactStore::open_in_memory().unwrap();
            let err = run_cli_extractor(&ext, &manifest, &bad_rt, &proj, &mut tmp_store, true)
                .expect_err(&format!("{scope:?}/{escaping} must fail closed as escape"));
            assert!(
                matches!(err, StoreError::TargetEscapesProject { .. }),
                "{scope:?}/{escaping}: got {err:?}"
            );
        }
        for inaccessible in ["broken_link/../empty", "missing/../b", "regular.txt/../b"] {
            let mut bad_rt = host_rt(20_000);
            bad_rt.targets = vec![inaccessible.into()];
            let mut tmp_store = FactStore::open_in_memory().unwrap();
            let err = run_cli_extractor(&ext, &manifest, &bad_rt, &proj, &mut tmp_store, true)
                .expect_err(&format!("{scope:?}/{inaccessible} must fail closed"));
            assert!(
                matches!(err, StoreError::TargetInaccessible { .. }),
                "{scope:?}/{inaccessible}: got {err:?}"
            );
        }

        // 3. Equivalent paths (`a/../b`, `link/..`, and uppercase `B` on case-insensitive FS such
        //    as macOS) must yield the exact same entities & relations as `b` (never empty, never
        //    pruning previously cached entities or relations) in both cached and `--no-cache` runs.
        let mut store = FactStore::open_in_memory().unwrap();
        let mut rt = host_rt(20_000);
        rt.targets = vec!["b".into()];
        let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();

        let snap = |store: &FactStore| -> (Vec<String>, Vec<(String, String)>) {
            let mut ents: Vec<String> = store
                .load_all_entities()
                .unwrap()
                .into_iter()
                .map(|e| e.id)
                .collect();
            ents.sort();
            let mut rels: Vec<(String, String)> = store
                .load_all_relations()
                .unwrap()
                .into_iter()
                .map(|r| (r.from_id, r.to_ids.join(",")))
                .collect();
            rels.sort();
            (ents, rels)
        };
        let baseline = snap(&store);
        assert_eq!(
            baseline.0,
            vec!["ent:b/empty/found.sql", "ent:b/item.sql"],
            "{scope:?}"
        );
        assert_eq!(baseline.1.len(), 2, "{scope:?}");

        let mut equiv_targets = vec!["a/../b".to_string(), "link/..".to_string()];
        // Include case-variant spelling `B` when running on a case-insensitive filesystem (macOS).
        if std::fs::symlink_metadata(proj.join("B")).is_ok() {
            equiv_targets.push("B".to_string());
        }
        for equiv in equiv_targets {
            rt.targets = vec![equiv.clone().into()];
            for no_cache in [false, true] {
                let s = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, no_cache)
                    .unwrap_or_else(|e| {
                        panic!("{scope:?}/equiv={equiv}/no_cache={no_cache}: {e:?}")
                    });
                if !no_cache {
                    assert_eq!(
                        s.scopes_extracted, 0,
                        "{scope:?}/equiv={equiv}: equivalent path should reuse canonical cache"
                    );
                }
                assert_eq!(
                    snap(&store),
                    baseline,
                    "{scope:?}/equiv={equiv}/no_cache={no_cache}: must preserve entities and relations"
                );
            }
            // Re-populate cached hash before the next equivalent target.
            let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
        }

        let _ = std::fs::remove_dir_all(ext.parent().unwrap());
    }
}

#[cfg(unix)]
#[test]
fn logical_symlink_aliases_anchored_patterns_tmp_prefix_and_per_file_overlap_safety() {
    use siv_ir::manifest::CacheScope;
    use siv_store::{prepare_cli_extractor, run_cli_extractor};

    let script = r#"import json, os, sys
payload = json.load(sys.stdin)
root = payload["project_root"]
print(json.dumps({"kind": "header", "schema_version": 1}))
for target in payload["targets"]:
    for path in target["files"]:
        rel = os.path.relpath(path, root).replace("\\", "/")
        print(json.dumps({
            "kind": "entity",
            "id": f"ent:{os.path.basename(rel)}",
            "type": "raw.Item",
            "attrs": {},
            "source_file": rel,
            "line": 1,
        }))
        print(json.dumps({
            "kind": "relation",
            "name": "raw.Item.self_ref",
            "from": f"ent:{os.path.basename(rel)}",
            "to": f"ent:{os.path.basename(rel)}",
            "source_file": rel,
            "line": 2,
        }))
"#;
    let (ext, proj, mut manifest) = host_fixture("logical_alias_pf", script);
    manifest.extractor.cache_scope = CacheScope::PerFile;
    // Anchored pattern requiring the logical symlink alias `db/internal/*.sql` (would break if
    // `db/internal` were canonicalized to `shared/migrations` or left as `DB/INTERNAL`).
    manifest.extractor.file_patterns = vec!["db/internal/*.sql".into()];
    let _ = std::fs::remove_dir_all(proj.join("db"));

    std::fs::create_dir_all(proj.join("a")).unwrap();
    std::fs::create_dir_all(proj.join("db")).unwrap();
    std::fs::create_dir_all(proj.join("shared/migrations")).unwrap();
    std::fs::write(proj.join("shared/migrations/001.sql"), "SELECT 1;").unwrap();
    std::os::unix::fs::symlink("../shared/migrations", proj.join("db/internal")).unwrap();

    let mut store = FactStore::open_in_memory().unwrap();
    let mut rt = host_rt(20_000);

    // 1. Anchored pattern matches via `db/internal`, via `a/../db/internal`, and via case-variant
    //    `DB/INTERNAL` on case-insensitive filesystems (macOS APFS), preserving logical identity.
    let mut alias_targets = vec!["db/internal".to_string(), "a/../db/internal".to_string()];
    if std::fs::symlink_metadata(proj.join("DB/INTERNAL")).is_ok() {
        alias_targets.push("DB/INTERNAL".to_string());
    }
    for t in &alias_targets {
        rt.targets = vec![t.clone().into()];
        let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, true).unwrap();
        let ents = store.load_all_entities().unwrap();
        let rels = store.load_all_relations().unwrap();
        assert_eq!(ents.len(), 1, "target={t}: {ents:?}");
        assert_eq!(ents[0].source_file, "db/internal/001.sql", "target={t}");
        assert_eq!(rels.len(), 1, "target={t}: {rels:?}");
    }

    // 2. Equivalent duplicate `per_file` targets deduplicate cleanly (1 entity, 1 relation — never 2).
    rt.targets = alias_targets.into_iter().map(Into::into).collect();
    let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, true).unwrap();
    assert_eq!(store.load_all_entities().unwrap().len(), 1);
    assert_eq!(store.load_all_relations().unwrap().len(), 1);

    // 3. Two distinct logical `per_file` targets aliasing the same physical file (`shared/migrations`
    //    and `db/internal`) fail closed with `OverlappingTargets` instead of duplicating relations.
    manifest.extractor.file_patterns = vec!["**/*.sql".into()];
    rt.targets = vec!["shared/migrations".into(), "db/internal".into()];
    let err = prepare_cli_extractor(&ext, &manifest, &rt, &proj, true)
        .expect_err("distinct logical paths to the same file must fail closed");
    assert!(
        matches!(err, StoreError::OverlappingTargets { .. }),
        "{err:?}"
    );

    // 4. `/tmp` vs `/private/tmp` equivalent prefix handling (tested when `/tmp` is a symlink, e.g. macOS).
    if std::fs::symlink_metadata("/tmp").is_ok_and(|m| m.file_type().is_symlink()) {
        let tmp_proj =
            std::path::PathBuf::from(format!("/tmp/siv_tmp_equiv_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_proj);
        std::fs::create_dir_all(tmp_proj.join("sub")).unwrap();
        std::fs::write(tmp_proj.join("sub/001.sql"), "SELECT 1;").unwrap();
        let canon_tmp_proj = tmp_proj.canonicalize().unwrap();
        let via_tmp = tmp_proj.join("sub");
        let files = siv_store::walk_target_files(&canon_tmp_proj, &via_tmp).unwrap();
        assert_eq!(files, vec![canon_tmp_proj.join("sub/001.sql")]);

        let missing_via_tmp = tmp_proj.join("does_not_exist");
        let err = siv_store::walk_target_files(&canon_tmp_proj, &missing_via_tmp).unwrap_err();
        assert!(
            matches!(err, StoreError::TargetInaccessible { .. }),
            "/tmp vs /private/tmp missing path must be TargetInaccessible, got {err:?}"
        );
        let _ = std::fs::remove_dir_all(&tmp_proj);
    }

    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[test]
fn host_cache_semantics_generation_recovers_historical_directory_and_per_file_caches_atomically() {
    use siv_ir::manifest::CacheScope;
    use siv_store::run_cli_extractor;

    let script = r#"import json, os, sys
payload = json.load(sys.stdin)
root = payload["project_root"]
if os.path.exists(os.path.join(root, "fail.flag")):
    sys.stderr.write("simulated extractor failure\n")
    sys.exit(2)
dup_conflict = os.path.exists(os.path.join(root, "dup_conflict.flag"))
print(json.dumps({"kind": "header", "schema_version": 1}))
for target in payload["targets"]:
    files = sorted(target["files"])
    rels = [os.path.relpath(f, root).replace(os.sep, "/") for f in files]
    for r in rels:
        print(json.dumps({
            "kind": "entity",
            "id": f"node:{r}",
            "type": "raw.Node",
            "attrs": {"file": r},
            "source_file": r,
            "line": 1,
        }))
        if dup_conflict:
            print(json.dumps({
                "kind": "entity",
                "id": f"node:{r}",
                "type": "raw.Node",
                "attrs": {"file": "CONFLICT"},
                "source_file": r,
                "line": 9,
            }))
    if len(rels) >= 2:
        for other in rels[1:]:
            print(json.dumps({
                "kind": "relation",
                "name": "raw.Node.links",
                "from": f"node:{rels[0]}",
                "to": f"node:{other}",
                "source_file": rels[0],
                "line": 2,
            }))
    elif len(rels) == 1:
        print(json.dumps({
            "kind": "relation",
            "name": "raw.Node.self",
            "from": f"node:{rels[0]}",
            "to": f"node:{rels[0]}",
            "source_file": rels[0],
            "line": 2,
        }))
"#;

    let (ext, proj, mut manifest) = host_fixture("cache_gen_upgrade", script);
    manifest.extractor.cache_scope = CacheScope::PerTarget;
    manifest.extractor.file_patterns = vec!["**/*.sql".into()];
    let _ = std::fs::remove_dir_all(proj.join("db"));
    std::fs::create_dir_all(proj.join("app/target")).unwrap();
    std::fs::write(proj.join("app/001.sql"), "SELECT 1;").unwrap();
    std::fs::write(proj.join("app/target/002.sql"), "SELECT 2;").unwrap();

    let db_path = FactStore::default_db_path(&proj);
    let mut store = FactStore::open(&db_path).unwrap();
    let user_ver = |s: &FactStore| -> i32 {
        s.connection()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(user_ver(&store), CACHE_SCHEMA_VERSION);

    // Seed a manual scope on the SAME extractor_id with a distinct scope_key: must survive everything.
    ingest_jsonl(
        &mut store,
        Cursor::new(
            r#"{"kind":"entity","id":"node:manual","type":"raw.Node","attrs":{"manual":true},"source_file":"manual.extra","line":1}"#,
        ),
        &manifest.package.name,
        "manual.extra",
    )
    .unwrap();

    let mut rt = host_rt(20_000);
    rt.targets = vec!["app".into()];

    // Clean baseline (`--no-cache`) for full fact comparison (not just counts).
    let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, true).unwrap();
    let clean_ents = store.load_all_entities().unwrap();
    let clean_rels = store.load_all_relations().unwrap();
    assert_eq!(clean_ents.len(), 3); // 2 automatic + 1 manual
    assert_eq!(clean_rels.len(), 1);

    // 1. Incomplete historical `per_target` cache (nested child `"app/target"` already pruned on
    //    `1c4789e`/`main`, leaving ONLY `"app"` with a pre-generation hash and incomplete facts).
    let (incomplete_recs, _) = siv_store::parse_jsonl(Cursor::new(
        r#"{"kind":"entity","id":"node:app/001.sql","type":"raw.Node","attrs":{"file":"app/001.sql"},"source_file":"app/001.sql","line":1}"#,
    ))
    .unwrap();
    store
        .replace_scope_facts(
            &manifest.package.name,
            &manifest.package.version,
            "app",
            "pre-gen-1c4789e-directory-hash",
            &incomplete_recs,
        )
        .unwrap();
    assert_eq!(
        store.non_manual_scope_keys(&manifest.package.name).unwrap(),
        vec!["app".to_string()]
    );
    assert_eq!(store.load_all_relations().unwrap().len(), 0);

    let s_upgrade = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s_upgrade.cache_hits, s_upgrade.scopes_extracted), (0, 1));
    assert_eq!(store.load_all_entities().unwrap(), clean_ents);
    assert_eq!(store.load_all_relations().unwrap(), clean_rels);
    assert_eq!(user_ver(&store), CACHE_SCHEMA_VERSION);

    // Subsequent warm run hits the committed new-generation cache cleanly.
    let s_hit = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s_hit.cache_hits, s_hit.scopes_extracted), (1, 0));
    assert_eq!(store.load_all_entities().unwrap(), clean_ents);
    assert_eq!(store.load_all_relations().unwrap(), clean_rels);

    // 2. Complete historical `per_target` cache refreshes once atomically, then hits cache.
    store
        .connection()
        .execute(
            "UPDATE cache_entries SET content_hash = 'pre-gen-complete-hash' \
             WHERE extractor_id = ?1 AND scope_key = 'app'",
            rusqlite::params![&manifest.package.name],
        )
        .unwrap();
    let s_complete_upgrade =
        run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(
        (
            s_complete_upgrade.cache_hits,
            s_complete_upgrade.scopes_extracted
        ),
        (0, 1)
    );
    assert_eq!(store.load_all_entities().unwrap(), clean_ents);
    assert_eq!(store.load_all_relations().unwrap(), clean_rels);
    let s_hit2 = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s_hit2.cache_hits, s_hit2.scopes_extracted), (1, 0));

    // 3. Extraction failure during upgrade preserves prior facts + prior hash; retry succeeds.
    store
        .replace_scope_facts(
            &manifest.package.name,
            &manifest.package.version,
            "app",
            "pre-gen-before-failure",
            &incomplete_recs,
        )
        .unwrap();
    let before_fail_ents = store.load_all_entities().unwrap();
    let before_fail_rels = store.load_all_relations().unwrap();
    std::fs::write(proj.join("fail.flag"), "1").unwrap();
    let err = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false)
        .expect_err("simulated extractor failure must abort upgrade");
    assert!(matches!(err, StoreError::ExtractorFailed { .. }), "{err:?}");
    assert_eq!(store.load_all_entities().unwrap(), before_fail_ents);
    assert_eq!(store.load_all_relations().unwrap(), before_fail_rels);
    let stored_hash: String = store
        .connection()
        .query_row(
            "SELECT content_hash FROM cache_entries WHERE extractor_id = ?1 AND scope_key = 'app'",
            rusqlite::params![&manifest.package.name],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored_hash, "pre-gen-before-failure");

    std::fs::remove_file(proj.join("fail.flag")).unwrap();
    let s_retry = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s_retry.cache_hits, s_retry.scopes_extracted), (0, 1));
    assert_eq!(store.load_all_entities().unwrap(), clean_ents);
    assert_eq!(store.load_all_relations().unwrap(), clean_rels);

    // 4. SQLite transaction rollback (`DuplicateEntityInScope`) during upgrade preserves prior
    //    facts and prior generation hash; fixing and retrying commits cleanly.
    store
        .replace_scope_facts(
            &manifest.package.name,
            &manifest.package.version,
            "app",
            "pre-gen-before-rollback",
            &incomplete_recs,
        )
        .unwrap();
    std::fs::write(proj.join("dup_conflict.flag"), "1").unwrap();
    let err = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false)
        .expect_err("conflicting duplicate entity must roll back upgrade transaction");
    assert!(
        matches!(err, StoreError::DuplicateEntityInScope { .. }),
        "{err:?}"
    );
    assert_eq!(store.load_all_entities().unwrap(), before_fail_ents);
    assert_eq!(store.load_all_relations().unwrap(), before_fail_rels);
    let stored_hash_rb: String = store
        .connection()
        .query_row(
            "SELECT content_hash FROM cache_entries WHERE extractor_id = ?1 AND scope_key = 'app'",
            rusqlite::params![&manifest.package.name],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored_hash_rb, "pre-gen-before-rollback");

    std::fs::remove_file(proj.join("dup_conflict.flag")).unwrap();
    let s_after_rb = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!((s_after_rb.cache_hits, s_after_rb.scopes_extracted), (0, 1));
    assert_eq!(store.load_all_entities().unwrap(), clean_ents);
    assert_eq!(store.load_all_relations().unwrap(), clean_rels);

    // 5. Historical corrupted `per_file` cache (duplicate relations from a pre-fix duplicate
    //    `per_file` target run on `1c4789e`, with a pre-generation hash) refreshes atomically to
    //    match clean `--no-cache` and preserves manual data.
    let (pf_ext, pf_proj, mut pf_manifest) = host_fixture("cache_gen_pf", script);
    pf_manifest.extractor.cache_scope = CacheScope::PerFile;
    pf_manifest.extractor.file_patterns = vec!["**/*.sql".into()];
    let _ = std::fs::remove_dir_all(pf_proj.join("db"));
    std::fs::create_dir_all(pf_proj.join("data")).unwrap();
    std::fs::write(pf_proj.join("data/a.sql"), "SELECT 1;").unwrap();

    let pf_db = FactStore::default_db_path(&pf_proj);
    let mut pf_store = FactStore::open(&pf_db).unwrap();
    ingest_jsonl(
        &mut pf_store,
        Cursor::new(
            r#"{"kind":"entity","id":"node:pf-manual","type":"raw.Node","attrs":{},"source_file":"pf-manual.sql","line":1}"#,
        ),
        &pf_manifest.package.name,
        "pf-manual.sql",
    )
    .unwrap();
    let mut pf_rt = host_rt(20_000);
    pf_rt.targets = vec!["data".into()];
    let _ =
        run_cli_extractor(&pf_ext, &pf_manifest, &pf_rt, &pf_proj, &mut pf_store, true).unwrap();
    let pf_clean_ents = pf_store.load_all_entities().unwrap();
    let pf_clean_rels = pf_store.load_all_relations().unwrap();
    assert_eq!(pf_clean_ents.len(), 2);
    assert_eq!(pf_clean_rels.len(), 1);

    let (corrupted_pf_recs, _) = siv_store::parse_jsonl(Cursor::new(concat!(
        r#"{"kind":"entity","id":"node:data/a.sql","type":"raw.Node","attrs":{"file":"data/a.sql"},"source_file":"data/a.sql","line":1}"#,
        "\n",
        r#"{"kind":"relation","name":"raw.Node.self","from":"node:data/a.sql","to":"node:data/a.sql","source_file":"data/a.sql","line":2}"#,
        "\n",
        r#"{"kind":"relation","name":"raw.Node.self","from":"node:data/a.sql","to":"node:data/a.sql","source_file":"data/a.sql","line":2}"#,
    )))
    .unwrap();
    pf_store
        .replace_scope_facts(
            &pf_manifest.package.name,
            &pf_manifest.package.version,
            "data/a.sql",
            "pre-gen-1c4789e-per-file-hash",
            &corrupted_pf_recs,
        )
        .unwrap();
    assert_eq!(pf_store.load_all_relations().unwrap().len(), 2);

    let s_pf_upgrade = run_cli_extractor(
        &pf_ext,
        &pf_manifest,
        &pf_rt,
        &pf_proj,
        &mut pf_store,
        false,
    )
    .unwrap();
    assert_eq!(
        (s_pf_upgrade.cache_hits, s_pf_upgrade.scopes_extracted),
        (0, 1)
    );
    assert_eq!(pf_store.load_all_entities().unwrap(), pf_clean_ents);
    assert_eq!(pf_store.load_all_relations().unwrap(), pf_clean_rels);
    assert_eq!(user_ver(&pf_store), CACHE_SCHEMA_VERSION);

    let s_pf_hit = run_cli_extractor(
        &pf_ext,
        &pf_manifest,
        &pf_rt,
        &pf_proj,
        &mut pf_store,
        false,
    )
    .unwrap();
    assert_eq!((s_pf_hit.cache_hits, s_pf_hit.scopes_extracted), (1, 0));

    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
    let _ = std::fs::remove_dir_all(pf_ext.parent().unwrap());
}

#[test]
fn exact_manual_automatic_scope_collision_fails_closed_without_losing_data() {
    use siv_ir::manifest::CacheScope;
    use siv_store::run_cli_extractor;

    let script = r#"import json, os, sys
payload = json.load(sys.stdin)
root = payload["project_root"]
with open(os.path.join(root, "spawned.marker"), "a") as f:
    f.write("ran\n")
print(json.dumps({"kind": "header", "schema_version": 1}))
for target in payload["targets"]:
    for fpath in sorted(target["files"]):
        rel = os.path.relpath(fpath, root).replace(os.sep, "/")
        print(json.dumps({
            "kind": "entity",
            "id": f"auto:{rel}",
            "type": "raw.Node",
            "attrs": {"origin": "auto"},
            "source_file": rel,
            "line": 1,
        }))
"#;
    let (ext, proj, mut manifest) = host_fixture("manual_auto_collision", script);
    manifest.extractor.cache_scope = CacheScope::PerTarget;
    manifest.extractor.file_patterns = vec!["**/*.sql".into()];
    let _ = std::fs::remove_dir_all(proj.join("db"));
    std::fs::create_dir_all(proj.join("app")).unwrap();
    std::fs::create_dir_all(proj.join("other")).unwrap();
    std::fs::write(proj.join("app/001.sql"), "SELECT 1;").unwrap();
    std::fs::write(proj.join("other/002.sql"), "SELECT 2;").unwrap();

    let db_path = FactStore::default_db_path(&proj);
    let mut store = FactStore::open(&db_path).unwrap();
    let ext_id = manifest.package.name.clone();
    let mut rt = host_rt(20_000);
    rt.targets = vec!["app".into()];

    // 1. Automatic extractor runs first on scope `"app"`.
    let _ = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    let after_auto_ents = store.load_all_entities().unwrap();
    assert_eq!(after_auto_ents.len(), 1);
    assert_eq!(after_auto_ents[0].id, "auto:app/001.sql");

    // 2. Manual `siv ingest` targeting the EXACT SAME `(extractor_id, "app")` fails closed and
    //    preserves automatic facts untouched.
    let manual_jsonl = r#"{"kind":"entity","id":"man:1","type":"raw.Node","attrs":{"origin":"manual"},"source_file":"app/manual.sql","line":1}"#;
    let err = ingest_jsonl(&mut store, Cursor::new(manual_jsonl), &ext_id, "app")
        .expect_err("manual ingest onto active automatic scope must fail closed");
    assert!(
        matches!(err, StoreError::ManualScopeCollision { ref extractor, ref scope } if extractor == &ext_id && scope == "app"),
        "{err:?}"
    );
    assert_eq!(store.load_all_entities().unwrap(), after_auto_ents);

    // 3. Manual `siv ingest` on a DISTINCT `scope_key` ("manual.sql") succeeds and can be updated.
    ingest_jsonl(&mut store, Cursor::new(manual_jsonl), &ext_id, "manual.sql").unwrap();
    let manual_jsonl_v2 = r#"{"kind":"entity","id":"man:2","type":"raw.Node","attrs":{"origin":"manual-v2"},"source_file":"manual.sql","line":1}"#;
    ingest_jsonl(
        &mut store,
        Cursor::new(manual_jsonl_v2),
        &ext_id,
        "manual.sql",
    )
    .unwrap();
    assert_eq!(store.load_all_entities().unwrap().len(), 2);

    // Removing the automatic extractor prunes `"app"` cleanly while preserving `"manual.sql"`.
    store.prune_unconfigured_extractors(&[]).unwrap();
    let remaining = store.load_all_entities().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "man:2");

    // 4. Manual exists first on `"app"`; running automatic extractor on `"app"` (both cached and
    //    `--no-cache`) fails closed BEFORE spawning the extractor and preserves manual rows.
    ingest_jsonl(&mut store, Cursor::new(manual_jsonl), &ext_id, "app").unwrap();
    let _ = std::fs::remove_file(proj.join("spawned.marker"));
    let before_manual_collision = store.load_all_entities().unwrap();
    for no_cache in [false, true] {
        let err = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, no_cache)
            .expect_err("automatic extractor targeting manual scope must fail closed");
        assert!(
            matches!(err, StoreError::ManualScopeCollision { ref extractor, ref scope } if extractor == &ext_id && scope == "app"),
            "no_cache={no_cache}: {err:?}"
        );
        assert!(
            !proj.join("spawned.marker").exists(),
            "extractor must NOT be spawned on manual/automatic scope collision"
        );
        assert_eq!(store.load_all_entities().unwrap(), before_manual_collision);
    }

    // 5. Simulate a pre-fix historical DB that ALREADY contains BOTH `(ext_id, '0.1.0', 'app')`
    //    and `(ext_id, 'manual', 'app')` in `cache_entries`, plus an unrelated unconfigured
    //    extractor "a-other-ext", ordered before the collision so rollback has work to undo.
    store
        .connection()
        .execute(
            "INSERT INTO cache_entries (extractor_id, extractor_version, scope_key, content_hash) \
             VALUES (?1, '0.1.0', 'app', 'legacy-colliding-hash')",
            rusqlite::params![&ext_id],
        )
        .unwrap();
    let (other_recs, _) = siv_store::parse_jsonl(Cursor::new(concat!(
        r#"{"kind":"entity","id":"other:1","type":"raw.Node","attrs":{},"source_file":"x.sql","line":1}"#,
        "\n",
        r#"{"kind":"relation","name":"raw.Node.self","from":"other:1","to":"other:1","source_file":"x.sql","line":2}"#,
    )))
    .unwrap();
    store
        .replace_scope_facts("a-other-ext", "0.1.0", "x", "hx", &other_recs)
        .unwrap();
    let before_historical_ops = store.load_all_entities().unwrap();
    let before_relations = store.load_all_relations().unwrap();
    assert_eq!(before_relations.len(), 1);

    // 5a. Running with different active target (`other`, which would prune `app`) fails closed.
    rt.targets = vec!["other".into()];
    let err = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false)
        .expect_err("pruning historical colliding scope must fail closed");
    assert!(
        matches!(err, StoreError::ManualScopeCollision { ref scope, .. } if scope == "app"),
        "{err:?}"
    );
    assert!(!proj.join("spawned.marker").exists());
    assert_eq!(store.load_all_entities().unwrap(), before_historical_ops);

    // 5b. Version bump prune fails closed without deleting rows.
    let err = store
        .prune_missing_scopes(&ext_id, "0.2.0", &["other".into()])
        .expect_err("version-bump prune on colliding scope must fail closed");
    assert!(
        matches!(err, StoreError::ManualScopeCollision { ref scope, .. } if scope == "app"),
        "{err:?}"
    );
    assert_eq!(store.load_all_entities().unwrap(), before_historical_ops);

    // 5c. `prune_unconfigured_extractors(&[])` fails closed atomically without deleting EITHER
    //     `ext_id` OR `"a-other-ext"`.
    let err = store
        .prune_unconfigured_extractors(&[])
        .expect_err("unconfigured prune on colliding scope must fail closed");
    assert!(
        matches!(err, StoreError::ManualScopeCollision { ref extractor, ref scope } if extractor == &ext_id && scope == "app"),
        "{err:?}"
    );
    assert_eq!(store.load_all_entities().unwrap(), before_historical_ops);
    assert_eq!(store.load_all_relations().unwrap(), before_relations);
    assert!(store.is_cached("a-other-ext", "0.1.0", "x", "hx").unwrap());
    assert!(
        store
            .is_cached(&ext_id, "0.1.0", "app", "legacy-colliding-hash")
            .unwrap()
    );

    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[test]
fn per_file_ambiguous_versions_refresh_only_the_shared_key() {
    use siv_store::run_cli_extractor;
    let (ext, proj, manifest) = host_fixture(
        "mixed_pf",
        r#"import json, sys
for t in json.load(sys.stdin)["targets"]:
    key = t["scope_key"]
    print(json.dumps({"kind":"entity","id":key,"type":"T","attrs":{"v":1},"source_file":key,"line":2}))
    print(json.dumps({"kind":"relation","name":"T.self","from":key,"to":[key],"source_file":key,"line":3}))
"#,
    );
    std::fs::write(proj.join("db/b.sql"), "b").unwrap();
    let rt = host_rt(20_000);
    let id = &manifest.package.name;
    let mut store = FactStore::open_in_memory().unwrap();
    let run = |s: &mut FactStore| {
        let st = run_cli_extractor(&ext, &manifest, &rt, &proj, s, false).unwrap();
        (st.cache_hits, st.scopes_extracted)
    };
    assert_eq!(run(&mut store), (0, 2));
    let expected = (
        store.load_all_entities().unwrap(),
        store.load_all_relations().unwrap(),
    );
    // Legacy partial writes could leave two hashes pointing at one set of raw facts.
    store
        .connection()
        .execute(
            "INSERT INTO cache_entries VALUES (?1,'old','db/a.sql','obsolete')",
            [id],
        )
        .unwrap();
    store
        .connection()
        .execute("DELETE FROM raw_relations WHERE scope_key='db/a.sql'", [])
        .unwrap();
    assert_eq!(run(&mut store), (1, 1));
    assert_eq!(
        (
            store.load_all_entities().unwrap(),
            store.load_all_relations().unwrap()
        ),
        expected
    );
    assert!(!store.is_cached(id, "old", "db/a.sql", "obsolete").unwrap());
    assert_eq!(run(&mut store), (2, 0));
    store
        .replace_scope_facts(id, "old", "retired", "h", &[])
        .unwrap();
    assert_eq!(run(&mut store), (2, 0));
    assert_eq!(
        store.non_manual_scope_keys(id).unwrap(),
        ["db/a.sql", "db/b.sql"]
    );
    assert_eq!(
        (
            store.load_all_entities().unwrap(),
            store.load_all_relations().unwrap()
        ),
        expected
    );
    std::fs::remove_dir_all(ext.parent().unwrap()).unwrap();
}

#[test]
fn manual_version_is_reserved_for_ingest_not_automatic_pruning() {
    let mut store = FactStore::open_in_memory().unwrap();
    let (ext, proj, mut manifest) =
        host_fixture("reserved_version", "raise AssertionError('must not run')");
    manifest.package.version = "manual".into();
    let id = &manifest.package.name;
    store
        .replace_scope_facts(id, "1", "db/a.sql", "keep", &[])
        .unwrap();
    ingest_jsonl(
        &mut store,
        Cursor::new(
            r#"{"kind":"entity","id":"note","type":"T","attrs":{},"source_file":"m","line":1}"#,
        ),
        id,
        "m",
    )
    .unwrap();
    let before = store.load_all_entities().unwrap();
    let rt = host_rt(20_000);
    for forced in [false, true] {
        assert!(matches!(
            siv_store::run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, forced),
            Err(StoreError::ReservedExtractorVersion { .. })
        ));
    }
    assert!(matches!(
        store.prune_missing_scopes(id, "manual", &[]),
        Err(StoreError::ReservedExtractorVersion { .. })
    ));
    assert!(matches!(
        store.replace_scopes_and_prune(id, "manual", &[("new", "h", &[])], &[]),
        Err(StoreError::ReservedExtractorVersion { .. })
    ));
    assert!(store.is_cached(id, "1", "db/a.sql", "keep").unwrap());
    assert_eq!(store.manual_scope_keys(id).unwrap(), ["m"]);
    assert_eq!(store.load_all_entities().unwrap(), before);
    std::fs::remove_dir_all(ext.parent().unwrap()).unwrap();
}

/// Scratch project for `..` resolution: `b/item.sql`, `b/empty/found.sql`, `b/sub/`,
/// `alias -> b`, `link -> b/sub` and `case_link -> B/sub` (broken on a case-sensitive filesystem).
#[cfg(unix)]
fn dotdot_project(tag: &str) -> std::path::PathBuf {
    use std::os::unix::fs::symlink;
    let proj = std::env::temp_dir().join(format!("siv_dotdot_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&proj);
    std::fs::create_dir_all(proj.join("b/sub")).unwrap();
    std::fs::create_dir_all(proj.join("b/empty")).unwrap();
    std::fs::write(proj.join("b/item.sql"), "SELECT 1;").unwrap();
    std::fs::write(proj.join("b/empty/found.sql"), "SELECT 2;").unwrap();
    symlink("b", proj.join("alias")).unwrap();
    symlink("b/sub", proj.join("link")).unwrap();
    symlink("B/sub", proj.join("case_link")).unwrap();
    proj
}

/// Project-relative files one of the two walks selects for a target.
#[cfg(unix)]
type Walk = fn(&std::path::Path, &str) -> Result<Vec<String>, StoreError>;

#[cfg(unix)]
fn per_file_walk(proj: &std::path::Path, target: &str) -> Result<Vec<String>, StoreError> {
    let files = siv_store::walk_target_files(proj, &proj.join(target))?;
    Ok(files.iter().map(|f| project_relative(proj, f)).collect())
}

#[cfg(unix)]
fn directory_walk(proj: &std::path::Path, target: &str) -> Result<Vec<String>, StoreError> {
    let patterns = ["**/*.sql".to_string()];
    let files = siv_store::scope_files_filtered_in_project(&proj.join(target), proj, &patterns)?;
    Ok(files
        .iter()
        .map(|(f, _)| project_relative(proj, f))
        .collect())
}

#[cfg(unix)]
fn project_relative(proj: &std::path::Path, file: &std::path::Path) -> String {
    let rel = file.strip_prefix(proj).unwrap();
    rel.to_string_lossy().into_owned()
}

/// POSIX control, on every filesystem: `..` after a symlink leaves the symlink's *target*
/// (`link/..` is `b`).
#[cfg(unix)]
fn check_dotdot_after_symlink(tag: &str, walk: Walk) {
    let proj = dotdot_project(tag);
    assert_eq!(walk(&proj, "link/../empty").unwrap(), ["b/empty/found.sql"]);
    let _ = std::fs::remove_dir_all(&proj);
}

#[cfg(unix)]
#[test]
fn dotdot_after_a_symlink_resolves_from_its_target_per_file() {
    check_dotdot_after_symlink("posix_pf", per_file_walk);
}

#[cfg(unix)]
#[test]
fn dotdot_after_a_symlink_resolves_from_its_target_directory() {
    check_dotdot_after_symlink("posix_dir", directory_walk);
}

/// `v1` policy (ADR-012), on every filesystem: a direct `alias` target keeps the alias, while a
/// `..` below it returns to the physical directory. Same physical files, different spelling.
#[cfg(unix)]
fn check_dotdot_below_alias(tag: &str, walk: Walk) {
    let proj = dotdot_project(tag);
    let physical = |files: &[String]| -> Vec<std::path::PathBuf> {
        let canonical = |f: &String| proj.join(f).canonicalize().unwrap();
        files.iter().map(canonical).collect()
    };
    let direct = walk(&proj, "alias").unwrap();
    let dotdot = walk(&proj, "alias/sub/..").unwrap();
    assert_eq!(physical(&direct), physical(&dotdot));
    assert_eq!(direct, ["alias/empty/found.sql", "alias/item.sql"]);
    assert_eq!(dotdot, ["b/empty/found.sql", "b/item.sql"]);
    let _ = std::fs::remove_dir_all(&proj);
}

#[cfg(unix)]
#[test]
fn dotdot_below_a_symlink_alias_returns_to_the_physical_directory_per_file() {
    check_dotdot_below_alias("alias_pf", per_file_walk);
}

#[cfg(unix)]
#[test]
fn dotdot_below_a_symlink_alias_returns_to_the_physical_directory_directory() {
    check_dotdot_below_alias("alias_dir", directory_walk);
}

/// Reports which branch the case-variant tests below exercise. Only a case-insensitive filesystem
/// (macOS APFS by default) resolves `B` to `b`; on a case-sensitive one (Linux CI) those targets
/// do not exist and must fail closed. With `REQUIRE_CASE_INSENSITIVE_FS` set, the case-sensitive
/// branch is a failure, so a job meant to cover APFS cannot pass without covering it.
#[cfg(unix)]
fn is_case_insensitive(proj: &std::path::Path, tag: &str) -> bool {
    let insensitive = proj.join("B").exists();
    let branch = if insensitive {
        "case-insensitive"
    } else {
        "case-sensitive"
    };
    eprintln!("{tag}: {branch} branch");
    assert!(
        insensitive || std::env::var_os("REQUIRE_CASE_INSENSITIVE_FS").is_none(),
        "{tag}: REQUIRE_CASE_INSENSITIVE_FS is set, but {} is case-sensitive",
        proj.display()
    );
    insensitive
}

/// `target` spells `b` as `B` before a `..`: it must select the same files as `b`, under the
/// on-disk name.
#[cfg(unix)]
fn check_case_variant_walk(tag: &str, walk: Walk, target: &str) {
    let proj = dotdot_project(tag);
    let expected = ["b/empty/found.sql", "b/item.sql"];
    assert_eq!(walk(&proj, "b/sub/..").unwrap(), expected);
    let variant = walk(&proj, target);
    if is_case_insensitive(&proj, tag) {
        assert_eq!(variant.unwrap(), expected);
    } else {
        assert!(
            matches!(variant, Err(StoreError::TargetInaccessible { .. })),
            "{variant:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&proj);
}

#[cfg(unix)]
#[test]
fn case_variant_before_dotdot_keeps_the_on_disk_name_per_file() {
    check_case_variant_walk("case_pf", per_file_walk, "B/sub/..");
}

#[cfg(unix)]
#[test]
fn case_variant_before_dotdot_keeps_the_on_disk_name_directory() {
    check_case_variant_walk("case_dir", directory_walk, "B/sub/..");
}

#[cfg(unix)]
#[test]
fn case_variant_in_a_symlink_target_keeps_the_on_disk_name_per_file() {
    check_case_variant_walk("case_link_pf", per_file_walk, "case_link/..");
}

#[cfg(unix)]
#[test]
fn case_variant_in_a_symlink_target_keeps_the_on_disk_name_directory() {
    check_case_variant_walk("case_link_dir", directory_walk, "case_link/..");
}

/// Facts extracted for target `b` survive a run with target `B/sub/..`: a case-insensitive
/// filesystem reuses every cached scope, a case-sensitive one fails before touching them.
#[cfg(unix)]
fn check_case_variant_facts(tag: &str, scope: siv_ir::manifest::CacheScope, scope_keys: &[&str]) {
    use siv_store::run_cli_extractor;

    let script = r#"import json, os, sys
payload = json.load(sys.stdin)
for target in payload["targets"]:
    for path in target["files"]:
        rel = os.path.relpath(path, payload["project_root"])
        item = {"source_file": rel, "line": 1}
        print(json.dumps({"kind": "entity", "id": rel, "type": "raw.Item", "attrs": {}, **item}))
        print(json.dumps({"kind": "relation", "name": "raw.Item.self", "from": rel, "to": rel, **item}))
"#;
    let (ext, _, mut manifest) = host_fixture(tag, script);
    manifest.extractor.cache_scope = scope;
    let proj = dotdot_project(tag);
    let mut rt = host_rt(20_000);
    let mut store = FactStore::open_in_memory().unwrap();
    let facts = |store: &FactStore| {
        let entities = store.load_all_entities().unwrap();
        (entities, store.load_all_relations().unwrap())
    };

    rt.targets = vec!["b".into()];
    let first = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false).unwrap();
    assert_eq!(first.scopes_extracted, scope_keys.len());
    let before = facts(&store);
    let ids: Vec<&str> = before.0.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["b/empty/found.sql", "b/item.sql"]);
    assert_eq!(before.1.len(), 2);
    let mut keys: Vec<&str> = before.0.iter().map(|e| e.scope_key.as_str()).collect();
    keys.dedup();
    assert_eq!(keys, scope_keys);

    rt.targets = vec!["B/sub/..".into()];
    let variant = run_cli_extractor(&ext, &manifest, &rt, &proj, &mut store, false);
    if is_case_insensitive(&proj, tag) {
        let stats = variant.unwrap();
        assert_eq!(
            (stats.cache_hits, stats.scopes_extracted),
            (scope_keys.len(), 0)
        );
    } else {
        assert!(
            matches!(variant, Err(StoreError::TargetInaccessible { .. })),
            "{variant:?}"
        );
    }
    assert_eq!(facts(&store), before);

    let _ = std::fs::remove_dir_all(&proj);
    let _ = std::fs::remove_dir_all(ext.parent().unwrap());
}

#[cfg(unix)]
#[test]
fn case_variant_before_dotdot_reuses_cached_facts_per_file() {
    let scope_keys = ["b/empty/found.sql", "b/item.sql"];
    check_case_variant_facts(
        "case_facts_pf",
        siv_ir::manifest::CacheScope::PerFile,
        &scope_keys,
    );
}

#[cfg(unix)]
#[test]
fn case_variant_before_dotdot_reuses_cached_facts_directory() {
    check_case_variant_facts(
        "case_facts_dir",
        siv_ir::manifest::CacheScope::PerTarget,
        &["b"],
    );
}

#[cfg(unix)]
#[test]
fn each_host_uses_its_own_companions_even_with_a_conflicting_path() {
    use siv_store::{execute_prepared_extractor, prepare_cli_extractor};
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    const CHILD: &str = "TEST_SIV_COMPANION_HOST";
    const NAMES: [&str; 3] = ["siv-extract-sql", "siv-extract-k8s", "siv-extract-scip"];
    if let Ok(label) = std::env::var(CHILD) {
        let (ext, proj, mut manifest) = host_fixture("companions", "");
        let rt = host_rt(20_000);
        for name in NAMES {
            manifest.package.name = name.into();
            manifest.extractor.command = vec![name.into()];
            // Governance must fingerprint the same companion that preflight selects.
            let resolved = siv_store::resolve_extractor_program(
                name,
                name,
                &proj,
                &siv_process::EnvPolicy::default(),
            );
            if label == "broken" {
                assert!(resolved.is_err());
            } else {
                assert_eq!(
                    resolved.unwrap(),
                    siv_store::extractor::extractor_bin_dir()
                        .unwrap()
                        .join(name)
                );
            }
            for uncached in [false, true] {
                let prepared = prepare_cli_extractor(&ext, &manifest, &rt, &proj, uncached);
                if label == "broken" {
                    assert!(prepared.is_err(), "{name} must not fall back to PATH");
                    continue;
                }
                let plan = prepared.unwrap();
                let mut store = FactStore::open_in_memory().unwrap();
                execute_prepared_extractor(plan, &mut store, uncached).unwrap();
                let entities = store.load_all_entities().unwrap();
                assert_eq!(entities[0].attrs["v"], label);
            }
        }
        // An explicit path remains an intentional override, even in a standard package.
        let local = proj.join("siv-extract-sql");
        write_program(&local, "explicit", None);
        manifest.package.name = NAMES[0].into();
        manifest.extractor.command = vec!["./siv-extract-sql".into()];
        let mut store = FactStore::open_in_memory().unwrap();
        let plan = prepare_cli_extractor(&ext, &manifest, &rt, &proj, false).unwrap();
        execute_prepared_extractor(plan, &mut store, false).unwrap();
        assert_eq!(store.load_all_entities().unwrap()[0].attrs["v"], "explicit");
        fs::remove_dir_all(ext.parent().unwrap()).unwrap();
        return;
    }

    // Copy the test host into two independent prefixes. Only A has bundle markers.
    let root = std::env::temp_dir().join(format!("siv concurrent {}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let a = root.join("Cellar A/libexec/bin");
    let b = root.join("cargo B/bin");
    for (dir, label) in [(&a, "A"), (&b, "B")] {
        fs::create_dir_all(dir).unwrap();
        fs::copy(std::env::current_exe().unwrap(), dir.join("siv")).unwrap();
        for name in NAMES {
            write_program(&dir.join(name), label, None);
        }
    }
    for marker in ["BUILD.txt", "FILES.sha256"] {
        fs::write(a.parent().unwrap().join(marker), "").unwrap();
    }
    let public = root.join("public siv");
    symlink(a.join("siv"), &public).unwrap();
    let start = |cli: &std::path::Path, other: &std::path::Path, label: &str| {
        let path = std::env::join_paths([
            other,
            std::path::Path::new("/usr/bin"),
            std::path::Path::new("/bin"),
        ])
        .unwrap();
        Command::new(cli)
            .args([
                "--exact",
                "each_host_uses_its_own_companions_even_with_a_conflicting_path",
            ])
            .env(CHILD, label)
            .env("SIV_HOME", other)
            .env("PATH", path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let children = [start(&public, &b, "A"), start(&b.join("siv"), &a, "B")];
    let check = |child: std::process::Child| {
        let out = child.wait_with_output().unwrap();
        let log = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && log.contains("1 passed"), "{out:?}");
    };
    for child in children {
        check(child);
    }
    fs::remove_file(a.join(NAMES[0])).unwrap();
    fs::remove_file(a.join(NAMES[1])).unwrap();
    symlink(b.join(NAMES[1]), a.join(NAMES[1])).unwrap();
    fs::set_permissions(a.join(NAMES[2]), fs::Permissions::from_mode(0o644)).unwrap();
    check(start(&public, &b, "broken"));
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn prepared_custom_commands_do_not_search_path_twice() {
    use siv_store::{execute_prepared_extractor, prepare_cli_extractor};
    use std::fs;
    use std::os::unix::fs::symlink;

    const CHILD: &str = "TEST_SIV_PATH_PIN";
    if std::env::var_os(CHILD).is_none() {
        let path = std::env::join_paths(["early bin", "late bin", "/usr/bin", "/bin"]).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "prepared_custom_commands_do_not_search_path_twice",
            ])
            .env(CHILD, "1")
            .env("PATH", path)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && log.contains("1 passed"), "{out:?}");
        return;
    }
    let (ext, proj, manifest) = host_fixture("pinned", "");
    let early = proj.join("early bin/custom-tool");
    let late = proj.join("late bin/custom-tool");
    fs::create_dir(early.parent().unwrap()).unwrap();
    fs::create_dir(late.parent().unwrap()).unwrap();
    let rt = host_rt(20_000);
    let prepare = |cmd: &str, uncached| {
        let mut m = manifest.clone();
        m.extractor.command = vec![cmd.into()];
        prepare_cli_extractor(&ext, &m, &rt, &proj, uncached).unwrap()
    };
    for uncached in [false, true] {
        write_program(&late, "original", None);
        let plan = prepare("custom-tool", uncached);
        // A new first match appears after preflight. The selected file is still present.
        write_program(&early, "other", None);
        let mut store = FactStore::open_in_memory().unwrap();
        execute_prepared_extractor(plan, &mut store, uncached).unwrap();
        assert_eq!(store.load_all_entities().unwrap()[0].attrs["v"], "original");
        let link = proj.join("explicit tool");
        symlink(&late, &link).unwrap();
        let plan = prepare("./explicit tool", uncached);
        fs::remove_file(&link).unwrap();
        symlink(&early, &link).unwrap();
        let mut fresh = FactStore::open_in_memory().unwrap();
        assert!(execute_prepared_extractor(plan, &mut fresh, uncached).is_err());
        assert!(fresh.load_all_entities().unwrap().is_empty());
        fs::remove_file(&link).unwrap();
        fs::remove_file(&early).unwrap();
        let plan = prepare("custom-tool", uncached);
        fs::remove_file(&late).unwrap();
        write_program(&early, "fallback", None);
        assert!(execute_prepared_extractor(plan, &mut fresh, uncached).is_err());
        fs::remove_file(&early).unwrap();
    }
    write_program(&late, "v1", None);
    let plan = prepare("custom-tool", false);
    write_program(&late, "v2", None);
    let mut fresh = FactStore::open_in_memory().unwrap();
    let err = execute_prepared_extractor(plan, &mut fresh, false).unwrap_err();
    assert!(err.to_string().contains("changed since preflight"), "{err}");
    assert!(fresh.load_all_entities().unwrap().is_empty());
    fs::remove_dir_all(ext.parent().unwrap()).unwrap();
}

#[test]
fn tracked_ignored_inputs_still_count_but_untracked_ignored_files_do_not() {
    use std::process::Command;
    let root = std::env::temp_dir().join(format!("siv-tracked-{}", std::process::id()));
    std::fs::create_dir_all(root.join("generated")).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(&root)
                .args(args)
                .status()
                .unwrap()
                .success()
        )
    };
    git(&["init", "-q"]);
    std::fs::write(root.join("generated/a.sql"), "a").unwrap();
    std::fs::write(root.join("also-tracked.txt"), "text").unwrap();
    git(&["add", "generated/a.sql", "also-tracked.txt"]);
    std::fs::write(root.join(".gitignore"), "generated/\n*.sql\n").unwrap();
    std::fs::write(root.join("generated/b.sql"), "b").unwrap();
    let files = siv_store::walk_target_files(&root, &root).unwrap();
    assert!(files.contains(&root.join("generated/a.sql")));
    assert_eq!(
        files
            .iter()
            .filter(|f| **f == root.join("also-tracked.txt"))
            .count(),
        1
    );
    assert!(!files.contains(&root.join("generated/b.sql")));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("generated", root.join("alias")).unwrap();
        let files = siv_store::walk_target_files(&root, &root.join("alias")).unwrap();
        assert_eq!(files, [root.join("alias/a.sql")]);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn reject_invalid_ids_on_entities_and_relation_endpoints_before_write() {
    let mut store = FactStore::open_in_memory().unwrap();
    for id in ["", "   ", "__system__", "a\tb"] {
        for fact in [
            serde_json::json!({"kind":"entity","id":id,"type":"X","attrs":{},"source_file":"s","line":1}),
            serde_json::json!({"kind":"relation","from":id,"name":"r","to":["x"],"source_file":"s","line":1}),
            serde_json::json!({"kind":"relation","from":"x","name":"r","to":[id],"source_file":"s","line":1}),
        ] {
            assert!(matches!(
                ingest_jsonl(&mut store, Cursor::new(fact.to_string()), "e", "s"),
                Err(StoreError::InvalidId { .. })
            ));
        }
    }
}

#[test]
fn uncached_project_tolerates_an_empty_cache_but_never_ignores_unreadable_legacy_inputs() {
    let root = scratch_db("uncached_legacy").with_extension("project");
    let cache = FactStore::default_db_path(&root);
    std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
    std::fs::write(&cache, []).unwrap();
    FactStore::open_uncached_project(&root).unwrap();
    assert_eq!(std::fs::metadata(&cache).unwrap().len(), 0);

    std::fs::write(&cache, b"broken database").unwrap();
    let Err(err) = FactStore::open_uncached_project(&root) else {
        panic!("a corrupt store could still hold authoritative manual inputs")
    };
    let message = err.to_string();
    for expected in ["facts.db", "manual inputs", "Back up", "restore"] {
        assert!(message.contains(expected), "{message}");
    }
    assert_eq!(std::fs::read(&cache).unwrap(), b"broken database");
}

#[test]
fn legacy_scope_move_is_retryable_and_preserves_relation_multiplicity() {
    let root = scratch_db("manual_retry").with_extension("project");
    let cache = FactStore::default_db_path(&root);
    let edge =
        r#"{"kind":"relation","name":"T.link","from":"a","to":"a","source_file":"a","line":2}"#;
    let facts = format!("{ONE_ENTITY}\n{edge}\n{edge}");
    {
        let mut store = FactStore::open(&cache).unwrap();
        ingest_jsonl(&mut store, Cursor::new(&facts), "x", "m").unwrap();
        store
            .replace_scope_facts("x", "v1", "a", "hash", &[])
            .unwrap();
        store
            .connection()
            .execute_batch(
                "CREATE TRIGGER interrupted BEFORE DELETE ON cache_entries
            BEGIN SELECT RAISE(ABORT,'interrupted after durable commit'); END;",
            )
            .unwrap();
    }
    assert!(FactStore::open_project(&root).is_err());
    {
        let old = FactStore::open(&cache).unwrap();
        assert_eq!(old.stats().unwrap().total_relations, 2);
        old.connection()
            .execute_batch("DROP TRIGGER interrupted")
            .unwrap();
    }
    {
        let bypass = FactStore::open_uncached_project(&root).unwrap();
        assert_eq!(bypass.stats().unwrap().total_entities, 1);
        assert_eq!(bypass.load_all_relations().unwrap().len(), 2);
        assert!(!bypass.is_cached("x", "v1", "a", "hash").unwrap());
        drop(bypass);
        let store = FactStore::open_project(&root).unwrap();
        assert_eq!(store.stats().unwrap().total_entities, 1);
        assert_eq!(store.load_all_relations().unwrap().len(), 2);
        assert!(store.is_cached("x", "v1", "a", "hash").unwrap());
        assert!(
            store
                .check_automatic_manual_collisions("x", &["m"])
                .is_err()
        );
        let cache_only = FactStore::open(&cache).unwrap();
        assert_eq!(cache_only.stats().unwrap().total_entities, 0);
        assert_eq!(cache_only.stats().unwrap().total_relations, 0);
        assert!(cache_only.manual_scope_keys("x").unwrap().is_empty());
    }
    {
        let mut store = FactStore::open_ingest(&root).unwrap();
        let collision = ingest_jsonl(&mut store, Cursor::new(&facts), "x", "a");
        assert!(matches!(
            collision,
            Err(StoreError::ManualScopeCollision { .. })
        ));
    }
    std::fs::remove_dir_all(root.join(".siv/cache")).unwrap();
    let mut store = FactStore::open_project(&root).unwrap();
    assert_eq!(store.load_all_relations().unwrap().len(), 2);
    store.clear_extractor("x").unwrap();
    store.clear_all().unwrap();
    assert_eq!(store.stats().unwrap().total_entities, 1);
    drop(store);
    let mut durable = FactStore::open_ingest(&root).unwrap();
    ingest_jsonl(&mut durable, Cursor::new(ONE_ENTITY), "x", "m").unwrap();
    assert_eq!(durable.stats().unwrap().total_relations, 0);
    assert_eq!(durable.stats().unwrap().total_entities, 1);
}

#[test]
fn manual_data_cannot_be_rebuilt_as_cache_or_silently_overwritten() {
    let root = scratch_db("manual_conflict").with_extension("project");
    let cache = FactStore::default_db_path(&root);
    let path = FactStore::ingest_db_path(&root);
    {
        let mut manual = FactStore::open_ingest(&root).unwrap();
        ingest_jsonl(&mut manual, Cursor::new(ONE_ENTITY), "x", "m").unwrap();
        assert!(!cache.exists());
    }
    assert!(FactStore::open(&path).is_err());
    {
        let mut legacy = FactStore::open(&cache).unwrap();
        ingest_jsonl(&mut legacy, Cursor::new(""), "x", "m").unwrap();
    }
    assert!(matches!(
        FactStore::open_project(&root),
        Err(StoreError::ManualMigration(_))
    ));
    assert_eq!(
        FactStore::open(&cache)
            .unwrap()
            .manual_scope_keys("x")
            .unwrap(),
        ["m"]
    );
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA user_version=1").unwrap();
    assert!(FactStore::open_ingest(&root).is_err());
    assert_eq!(
        conn.query_row("SELECT count(*) FROM raw_entities", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn all_worktree_inputs_use_physical_bytes_even_when_tracked() {
    use siv_store::{
        execute_prepared_extractor, prepare_cli_extractor_for_verifier, run_cli_extractor,
    };
    use std::fs;
    let (ext, proj, manifest) = host_fixture("git_fingerprints", "");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&proj)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    let rt = host_rt(20_000);
    let run = || {
        run_cli_extractor(
            &ext,
            &manifest,
            &rt,
            &proj,
            &mut FactStore::open_in_memory().unwrap(),
            false,
        )
        .unwrap()
    };
    assert_eq!(run().git_fingerprints, 0);
    git(&["init", "-q"]);
    git(&["config", "core.autocrlf", "false"]);
    for name in [
        "b.sql",
        "c.sql",
        "assumed.sql",
        "skip.sql",
        "eol.sql",
        "ident.sql",
        "filter.sql",
        "encoding.sql",
        "deleted.sql",
    ] {
        fs::write(proj.join("db").join(name), "x").unwrap();
    }
    #[cfg(unix)]
    {
        fs::write(proj.join("db/other.txt"), "text").unwrap();
        std::os::unix::fs::symlink("other.txt", proj.join("db/alias.sql")).unwrap();
    }
    git(&["add", "-f", "db"]);
    git(&["update-index", "--assume-unchanged", "db/assumed.sql"]);
    git(&["update-index", "--skip-worktree", "db/skip.sql"]);
    fs::write(proj.join(".gitattributes"), "eol.sql eol=lf\nident.sql ident\nfilter.sql filter=custom\nencoding.sql working-tree-encoding=UTF-8\n").unwrap();
    fs::write(proj.join(".gitignore"), "db/b.sql\n").unwrap();
    fs::remove_file(proj.join("db/deleted.sql")).unwrap();
    fs::write(proj.join("db/untracked.sql"), "y").unwrap();
    let stats = run();
    assert_eq!(stats.files, 10 + usize::from(cfg!(unix)));
    assert_eq!(stats.git_fingerprints, 0);
    let verifier =
        prepare_cli_extractor_for_verifier(&ext, &manifest, &rt, &proj, false, &proj, None)
            .unwrap();
    let stats =
        execute_prepared_extractor(verifier, &mut FactStore::open_in_memory().unwrap(), false)
            .unwrap();
    assert_eq!(stats.git_fingerprints, 0);
    git(&["config", "core.autocrlf", "input"]);
    assert_eq!(run().git_fingerprints, 0);
    fs::remove_dir_all(proj.parent().unwrap()).unwrap();
}

#[test]
fn normalized_git_blob_does_not_mask_a_worktree_byte_change() {
    use siv_ir::manifest::CacheScope;
    use std::fs;
    for scope in [CacheScope::PerFile, CacheScope::PerTarget] {
        let (ext, proj, mut manifest) = host_fixture(
            "git_crlf",
            r#"import json, pathlib
size = len(pathlib.Path("db/a.sql").read_bytes())
print(json.dumps({"kind":"entity","id":"e","type":"T","attrs":{"size":size},"source_file":"db/a.sql"}))
"#,
        );
        manifest.extractor.cache_scope = scope;
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(&proj)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            out.stdout
        };
        git(&["init", "-q"]);
        git(&["config", "core.autocrlf", "false"]);
        git(&["config", "core.safecrlf", "false"]);
        let file = proj.join("db/a.sql");
        let attrs = proj.join(".gitattributes");
        let stage = |data: &[u8]| {
            fs::write(&file, data).unwrap();
            // Keep Git's index timestamp strictly newer even on coarse filesystems.
            fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(10))
                .unwrap();
            git(&["add", "-f", "--", "db/a.sql"]);
            git(&["rev-parse", ":db/a.sql"])
        };

        let mut store = FactStore::open_in_memory().unwrap();
        let mut run = |force| {
            let stats = siv_store::run_cli_extractor(
                &ext,
                &manifest,
                &host_rt(20_000),
                &proj,
                &mut store,
                force,
            )
            .unwrap();
            let rows = store.load_all_entities().unwrap();
            assert_eq!(rows.len(), 1);
            (stats.cache_hits, rows[0].attrs["size"].as_u64().unwrap())
        };
        let oid = stage(b"x\n");
        assert_eq!(run(false), (0, 2));
        assert_eq!(run(false), (1, 2));

        // Normalization was enabled only at staging time. Neither preflight
        // sees a text attribute. The extractor sees the extra byte.
        fs::write(&attrs, "*.sql text\n").unwrap();
        assert_eq!(stage(b"x\r\n"), oid);
        fs::remove_file(&attrs).unwrap();
        let refreshed = run(false);
        assert_eq!(refreshed, (0, 3), "{scope:?}");
        assert_eq!(run(false), (1, 3));
        fs::write(&attrs, "*.sql text\n").unwrap();
        assert_eq!(run(false), (1, 3));
        assert_eq!(run(true), refreshed);
        fs::remove_dir_all(ext.parent().unwrap()).unwrap();
    }
}

#[test]
fn directory_fingerprints_preserve_binary_file_boundaries() {
    use std::fs;
    let (ext, proj, _) = host_fixture("binary_directory", "");
    let dir = proj.join("db");
    // Under NUL separation the two inventories have the same serialisation.
    fs::write(dir.join("a.sql"), b"x\0b.sql\0y").unwrap();
    let one_file = siv_store::compute_dir_hash_filtered(&dir, &[]).unwrap();
    fs::write(dir.join("a.sql"), b"x").unwrap();
    fs::write(dir.join("b.sql"), b"y").unwrap();
    let two_files = siv_store::compute_dir_hash_filtered(&dir, &[]).unwrap();
    assert_ne!(one_file, two_files);
    fs::remove_dir_all(ext.parent().unwrap()).unwrap();
}

#[test]
fn selection_precedes_cache_lookup_and_last_file_removal_requires_opt_in() {
    use siv_ir::manifest::{CacheScope, ExtractorTarget};
    use siv_store::{StoreError, run_cli_extractor};
    use std::fs;

    for kind in [CacheScope::PerFile, CacheScope::PerTarget] {
        let (ext, project, mut manifest) = host_fixture(
            "required_target",
            r#"import json, os, sys
for target in json.load(sys.stdin)["targets"]:
    for path in target["files"]:
        name = os.path.relpath(path).replace(os.sep, "/")
        print(json.dumps({"kind":"entity","id":name,"type":"T","attrs":{},"source_file":name}))
"#,
        );
        manifest.extractor.cache_scope = kind;
        fs::create_dir(project.join("new")).unwrap();
        fs::write(project.join("new/other.txt"), "ignored").unwrap();
        let last = project.join("new/b.sql");
        fs::write(&last, "x").unwrap();
        let mut rt = host_rt(20_000);
        rt.targets.push("new".into());
        let mut store = FactStore::open_in_memory().unwrap();
        let run = |rt: &_, store: &mut FactStore, force| {
            run_cli_extractor(&ext, &manifest, rt, &project, store, force)
        };
        let cold = run(&rt, &mut store, false).unwrap();
        let hot = run(&rt, &mut store, false).unwrap();
        assert_eq!(hot.cache_hits, 2);
        assert_eq!(hot.scopes_extracted, 0);
        assert_eq!(hot.targets, cold.targets);
        assert_eq!(hot.targets.len(), 2);
        assert!(hot.targets.iter().all(|t| t.matched_files == 1));

        fs::remove_file(last).unwrap();
        for force in [false, true] {
            let err = run(&rt, &mut store, force).unwrap_err();
            assert!(
                matches!(&err, StoreError::EmptyTarget { target, .. } if target == "new"),
                "{err}"
            );
            assert!(err.to_string().contains("**/*.sql"));
            assert_eq!(store.load_all_entities().unwrap().len(), 2);
        }

        rt.targets[1] = ExtractorTarget::optional("new");
        let refreshed = run(&rt, &mut store, false).unwrap();
        assert_eq!(refreshed.targets[1].matched_files, 0);
        assert!(refreshed.targets[1].optional);
        let hot = run(&rt, &mut store, false).unwrap();
        assert_eq!(hot.targets, refreshed.targets);
        assert_eq!(hot.scopes_extracted, 0);
        let entities = store.load_all_entities().unwrap();
        assert_eq!(entities.len(), 1);
        assert_eq!(entities[0].id, "db/a.sql");
        rt.targets[1] = ExtractorTarget::optional("absent");
        assert!(matches!(
            run(&rt, &mut store, false),
            Err(StoreError::TargetInaccessible { .. })
        ));
        fs::remove_dir_all(ext.parent().unwrap()).unwrap();
    }
}

#[test]
fn per_file_counts_are_per_target_before_scope_deduplication() {
    let (ext, proj, manifest) = host_fixture("duplicate_selection", "");
    let mut rt = host_rt(20_000);
    rt.targets.push("db/a.sql".into());
    let stats = siv_store::run_cli_extractor(
        &ext,
        &manifest,
        &rt,
        &proj,
        &mut FactStore::open_in_memory().unwrap(),
        false,
    )
    .unwrap();
    assert_eq!(stats.files, 1);
    assert_eq!(stats.scopes_extracted, 1);
    assert_eq!(stats.targets.len(), 2);
    assert!(stats.targets.iter().all(|t| t.matched_files == 1));
    std::fs::remove_dir_all(ext.parent().unwrap()).unwrap();
}

#[test]
fn malformed_relation_reports_the_target_json_column() {
    let mut store = FactStore::open_in_memory().unwrap();
    let edge = r#"{"kind":"relation","name":"T.A.edge","from":"a","to":["b"]}"#;
    ingest_jsonl(&mut store, Cursor::new(edge), "x", "scope").unwrap();
    store
        .connection()
        .execute("UPDATE raw_relations SET to_json='{'", [])
        .unwrap();
    let err = store.load_all_relations().unwrap_err();
    assert!(matches!(
        err,
        StoreError::Sqlite(rusqlite::Error::FromSqlConversionFailure(4, _, _))
    ));
    let msg = err.to_string();
    for expected in [
        "to_json",
        "producer 'x'",
        "scope 'scope'",
        "T.A.edge",
        "from 'a'",
        "siv ingest",
    ] {
        assert!(msg.contains(expected), "{msg}");
    }
    assert!(!msg.contains("--invalidate-cache"));
}

#[test]
fn store_failure_joins_current_extractors_and_stops_later_writes_and_batches() {
    let (ext, project, _) = host_fixture(
        "shared-storage-failure",
        r#"import json, pathlib, sys
sys.stdin.read()
name = sys.argv[1]
print(json.dumps(dict(kind='entity', id=name, type='T', attrs={}, source_file='db/a.sql', line=1)))
pathlib.Path(name + '.done').touch()
"#,
    );
    let plans = ["first", "second", "third"]
        .into_iter()
        .map(|name| {
            let mut manifest = host_manifest(name);
            manifest.extractor.command.push(name.into());
            siv_store::prepare_cli_extractor(&ext, &manifest, &host_rt(20_000), &project, false)
                .unwrap()
        })
        .collect();
    let mut store = FactStore::open_in_memory().unwrap();
    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_first BEFORE INSERT ON main.cache_entries
         WHEN NEW.extractor_id='host-first'
         BEGIN SELECT RAISE(ABORT, 'test storage failure'); END;",
        )
        .unwrap();
    let results = siv_store::extractor::execute_prepared_extractors(
        plans,
        &mut store,
        false,
        std::num::NonZeroUsize::new(2).unwrap(),
    );
    assert_eq!(results.len(), 1);
    let error = results[0].as_ref().unwrap_err();
    assert!(error.is_store_wide() && error.to_string().contains("test storage failure"));
    assert!(store.load_all_entities().unwrap().is_empty());
    assert!(project.join("first.done").exists());
    assert!(project.join("second.done").exists());
    assert!(!project.join("third.done").exists());
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
