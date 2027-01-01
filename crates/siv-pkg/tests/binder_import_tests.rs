//! Binder import semantics (spec rule 9): file-relative resolution, diamond dedup, cycles.

use siv_pkg::{PkgError, flatten_binder, load_project};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Fresh temp project directory with a `siv/deps.toml` that only depends on a tiny
/// ruleset package declaring metamodel `M` (the targets used by the test binders).
fn new_project(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("siv_binder_import_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    write_deps(&root, "");
    write(
        &root,
        "siv/ingest/manual.siv",
        r#"metamodel root { entity T { v: Int } }
metamodel b { entity T { v: Int } }
metamodel c { entity T { v: Int } }
metamodel d { entity T { v: Int } }
metamodel e { entity X { v: Int } entity Y { v: Int } }
metamodel pg { entity Table { v: Int } }
metamodel x { entity T { v: Int } entity E { v: Int } }
metamodel common { entity T { v: Int } }"#,
    );
    write(
        &root,
        "model/siv.ruleset.toml",
        "[package]\nname = \"model\"\nversion = \"0.1.0\"\n\n[ruleset]\nmetamodel = \"metamodel.siv\"\nrules = []\n",
    );
    write(
        &root,
        "model/metamodel.siv",
        "metamodel M {\n  entity R { v: Int }\n  entity B { v: Int }\n  entity C { v: Int }\n  entity D { v: Int }\n  entity X { v: Int }\n  entity XE { v: Int }\n  entity Y { v: Int }\n  entity T { v: Int }\n}\n",
    );
    root
}

/// Writes `siv/deps.toml` with the model ruleset plus `extra` TOML sections.
fn write_deps(root: &Path, extra: &str) {
    write(
        root,
        "siv/deps.toml",
        &format!("[rulesets]\nmodel = {{ path = \"../model\" }}\n\n{extra}"),
    );
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn names(project: &siv_pkg::LoadedProject) -> Vec<String> {
    project
        .resolved_binder
        .bindings
        .iter()
        .filter_map(|b| b.qualified_name.clone())
        .collect()
}

fn count(names: &[String], wanted: &str) -> usize {
    names.iter().filter(|n| n.as_str() == wanted).count()
}

/// Writes `parts/{b,c,d}.siv` forming the diamond root -> {b, c} -> d.
fn write_local_diamond(root: &Path) {
    write(
        root,
        "siv/binder.siv",
        "binder root {\n  import \"../parts/b.siv\"\n  import \"../parts/c.siv\"\n  bind r: root.T as M.R\n}\n",
    );
    write(
        root,
        "parts/b.siv",
        "binder b {\n  import \"./d.siv\"\n  bind b1: b.T as M.B\n}\n",
    );
    write(
        root,
        "parts/c.siv",
        "binder c {\n  import \"./d.siv\"\n  bind c1: c.T as M.C\n}\n",
    );
    write(
        root,
        "parts/d.siv",
        "binder d {\n  bind d1: d.T as M.D\n}\n",
    );
}

#[test]
fn diamond_of_local_binders_flattens_shared_file_once() {
    let root = new_project("diamond_local");
    write_local_diamond(&root);

    let project = load_project(&root).expect("diamond must not conflict nor redeclare binders");
    let names = names(&project);
    assert_eq!(project.resolved_binder.bindings.len(), 4);
    for wanted in ["root.r", "b.b1", "c.c1", "d.d1"] {
        assert_eq!(count(&names, wanted), 1, "{wanted} in {names:?}");
    }

    // The shared file is parsed (and later type-checked) once.
    let binder_path = root.join("siv/binder.siv");
    let src = fs::read_to_string(&binder_path).unwrap();
    let file = siv_lang::parse_file(&binder_path.to_string_lossy(), &src).unwrap();
    let siv_ir::ast::Declaration::Binder(b) = &file.declarations[0] else {
        panic!("expected binder");
    };
    let (_, sub_files) = flatten_binder(&root, &binder_path, b, &BTreeMap::new()).unwrap();
    assert_eq!(sub_files.len(), 3, "b, c, d each loaded once");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn diamond_unit_is_the_file_with_all_its_binder_decls() {
    let root = new_project("diamond_multi_decl");
    write(
        &root,
        "siv/binder.siv",
        "binder root {\n  import \"../parts/b.siv\"\n  import \"../parts/c.siv\"\n}\n",
    );
    write(
        &root,
        "parts/b.siv",
        "binder b {\n  import \"./e.siv\"\n}\n",
    );
    write(
        &root,
        "parts/c.siv",
        "binder c {\n  import \"./e.siv\"\n}\n",
    );
    write(
        &root,
        "parts/e.siv",
        "binder e1 {\n  bind x: e.X as M.X\n}\nbinder e2 {\n  bind y: e.Y as M.Y\n}\n",
    );

    let project = load_project(&root).expect("multi-decl shared file must flatten once");
    let names = names(&project);
    assert_eq!(count(&names, "e1.x"), 1, "{names:?}");
    assert_eq!(count(&names, "e2.y"), 1, "{names:?}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn diamond_of_same_preset_imported_from_two_sub_binders() {
    let root = new_project("diamond_preset");
    write_deps(&root, "[presets]\nshared = { path = \"../pkgs/shared\" }\n");
    write(
        &root,
        "pkgs/shared/siv.preset.toml",
        "[package]\nname = \"shared\"\nversion = \"0.1.0\"\n\n[preset]\nentry = \"preset.siv\"\n",
    );
    write(
        &root,
        "pkgs/shared/preset.siv",
        "binder shared {\n  bind tables: pg.Table as M.T\n  unclassified pg.Table => fail\n}\n",
    );
    write(
        &root,
        "siv/binder.siv",
        "binder root {\n  import preset \"shared\"\n  import \"../parts/b.siv\"\n  import \"../parts/c.siv\"\n}\n",
    );
    write(
        &root,
        "parts/b.siv",
        "binder b {\n  import preset \"shared\"\n}\n",
    );
    write(
        &root,
        "parts/c.siv",
        "binder c {\n  import preset \"shared@0.1\"\n}\n",
    );

    let project = load_project(&root).expect("same preset via several paths must not conflict");
    assert_eq!(project.resolved_binder.bindings.len(), 1);
    assert_eq!(count(&names(&project), "shared.tables"), 1);

    // The project can disambiguate the imported selector without editing the preset.
    write(
        &root,
        "siv/ingest/legacy.siv",
        "metamodel pg { entity Table { v: Int } }",
    );
    assert!(
        load_project(&root)
            .unwrap_err()
            .to_string()
            .contains("ambiguous")
    );
    for alias in ["legacy", "manual"] {
        write(
            &root,
            "siv/runtime.toml",
            &format!("[binding_sources]\n'pg.Table'='{alias}'\n"),
        );
        let loaded = load_project(&root).unwrap();
        assert_eq!(loaded.binding_sources.entities["pg.Table"].alias, alias);
    }
    for bad in [
        "'pg.Table'='absent'",
        "'pg.Table'='manual'\n'pg.Bad'='legacy'",
    ] {
        write(
            &root,
            "siv/runtime.toml",
            &format!("[binding_sources]\n{bad}\n"),
        );
        assert!(
            load_project(&root)
                .unwrap_err()
                .to_string()
                .contains("runtime.toml")
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn misspelled_producer_lists_active_aliases_without_redirecting_the_binding() {
    let root = new_project("unknown_alias");
    write(
        &root,
        "siv/ingest/legacy.siv",
        "metamodel pg { entity Table { v: Int } }",
    );
    for (selector, pin) in [
        ("legcy.pg.Table", ""),
        ("pg.Table", "[binding_sources]\n'pg.Table' = 'legcy'\n"),
    ] {
        write(
            &root,
            "siv/binder.siv",
            &format!("binder root {{ bind tables: {selector} as M.T }}"),
        );
        write(&root, "siv/runtime.toml", pin);
        let error = load_project(&root).unwrap_err().to_string();
        for expected in ["unknown producer 'legcy'", "legacy", "manual", selector] {
            assert!(error.contains(expected), "{error}");
        }
        if !pin.is_empty() {
            assert!(error.contains("siv/runtime.toml"), "{error}");
        }
    }
    // A known producer with a bad type still gets examples from its own schema.
    write(&root, "siv/runtime.toml", "");
    write(
        &root,
        "siv/binder.siv",
        "binder root { bind tables: legacy.pg.Tabl as M.T }",
    );
    let error = load_project(&root).unwrap_err().to_string();
    assert!(
        error.contains("pg.Table") && !error.contains("manual"),
        "{error}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn real_import_cycles_still_fail_with_readable_chain() {
    let root = new_project("cycle");
    write(
        &root,
        "siv/binder.siv",
        "binder root {\n  import \"../parts/b.siv\"\n}\n",
    );
    write(
        &root,
        "parts/b.siv",
        "binder b {\n  import \"./c.siv\"\n}\n",
    );
    write(
        &root,
        "parts/c.siv",
        "binder c {\n  import \"../siv/binder.siv\"\n}\n",
    );

    let err = load_project(&root).expect_err("cycle through the root binder must fail");
    let PkgError::ImportCycle { cycle } = &err else {
        panic!("expected ImportCycle, got {err:?}");
    };
    let chain: Vec<&str> = cycle.split(" -> ").collect();
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(
        chain,
        [
            format!("siv{sep}binder.siv"),
            format!("parts{sep}b.siv"),
            format!("parts{sep}c.siv"),
            format!("siv{sep}binder.siv"),
        ],
        "project-relative chain expected, got: {cycle}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn self_import_is_a_cycle() {
    let root = new_project("self_cycle");
    write(
        &root,
        "siv/binder.siv",
        "binder root {\n  import \"../parts/b.siv\"\n}\n",
    );
    write(
        &root,
        "parts/b.siv",
        "binder b {\n  import \"./b.siv\"\n}\n",
    );

    let err = load_project(&root).unwrap_err();
    assert!(matches!(err, PkgError::ImportCycle { .. }), "{err:?}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn nested_relative_imports_resolve_next_to_the_importing_file() {
    let root = new_project("nested");
    write(
        &root,
        "siv/binder.siv",
        "binder root {\n  import \"../services/*/siv.binder.siv\"\n}\n",
    );
    write(
        &root,
        "services/x/siv.binder.siv",
        "binder svc_x {\n  import \"./extra.siv\"\n  import \"../../shared/common.siv\"\n  bind w: x.T as M.X\n}\n",
    );
    write(
        &root,
        "services/x/extra.siv",
        "binder x_extra {\n  bind e: x.E as M.XE\n}\n",
    );
    write(
        &root,
        "shared/common.siv",
        "binder common {\n  bind c: common.T as M.C\n}\n",
    );
    // A decoy at the project root must NOT be picked up by `./extra.siv`.
    write(
        &root,
        "extra.siv",
        "binder decoy {\n  bind d: decoy.T as M.Decoy\n}\n",
    );

    let project = load_project(&root).expect("nested file-relative imports should resolve");
    let mut got = names(&project);
    got.sort();
    assert_eq!(got, ["common.c", "svc_x.w", "x_extra.e"]);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn zero_match_reports_importing_file_and_migration_hint() {
    let root = new_project("hint");
    // v0 style: pattern written relative to the project root, importer lives in siv/.
    write(
        &root,
        "siv/binder.siv",
        "binder root {\n  import \"./services/*/siv.binder.siv\"\n}\n",
    );
    write(
        &root,
        "services/x/siv.binder.siv",
        "binder svc_x {\n  bind w: x.T as M.X\n}\n",
    );

    let err = load_project(&root).expect_err("v0-style root-relative import must not resolve");
    let PkgError::EmptyImport {
        importing_file,
        hint,
        ..
    } = &err
    else {
        panic!("expected EmptyImport, got {err:?}");
    };
    assert_eq!(importing_file, &root.join("siv/binder.siv"));
    let hint = hint
        .as_deref()
        .expect("hint when root-relative would match");
    assert!(hint.contains("importing file"), "{hint}");
    assert!(hint.contains("1 file(s)"), "{hint}");
    assert!(
        hint.contains("did you mean \"../services/*/siv.binder.siv\"?"),
        "{hint}"
    );
    let msg = err.to_string();
    assert!(msg.contains("importing file"), "{msg}");
    assert!(msg.contains("hint:"), "{msg}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn zero_match_without_root_relative_match_has_no_hint() {
    let root = new_project("no_hint");
    write(
        &root,
        "siv/binder.siv",
        "binder root {\n  import \"../services/*/siv.binder.siv\"\n}\n",
    );

    let err = load_project(&root).unwrap_err();
    let PkgError::EmptyImport { hint, .. } = &err else {
        panic!("expected EmptyImport, got {err:?}");
    };
    assert!(hint.is_none(), "{hint:?}");
    assert!(!err.to_string().contains("hint:"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn absolute_import_paths_are_rejected() {
    let root = new_project("absolute");
    write(
        &root,
        "siv/binder.siv",
        "binder root {\n  import \"/etc/siv.binder.siv\"\n}\n",
    );

    let err = load_project(&root).unwrap_err();
    assert!(matches!(err, PkgError::AbsoluteImport { .. }), "{err:?}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn preset_binders_cannot_import_local_files() {
    let root = new_project("preset_local");
    write_deps(&root, "[presets]\nevil = { path = \"../pkgs/evil\" }\n");
    write(
        &root,
        "pkgs/evil/siv.preset.toml",
        "[package]\nname = \"evil\"\nversion = \"0.1.0\"\n\n[preset]\nentry = \"preset.siv\"\n",
    );
    write(
        &root,
        "pkgs/evil/preset.siv",
        "binder evil {\n  import \"../../../siv/secret.siv\"\n}\n",
    );
    write(
        &root,
        "siv/binder.siv",
        "binder root {\n  import preset \"evil\"\n}\n",
    );

    let err = load_project(&root).unwrap_err();
    assert!(
        matches!(&err, PkgError::PresetLocalImport { preset, .. } if preset == "evil"),
        "{err:?}"
    );

    let _ = fs::remove_dir_all(&root);
}
