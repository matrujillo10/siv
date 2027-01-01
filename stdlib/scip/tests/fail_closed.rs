//! Fail-closed behaviour: any input the extractor cannot trust exits 1, names the file, and
//! writes nothing to stdout (never partial facts).

mod common;

use common::*;
use scip::types::{Index, ProtocolVersion};
use serde_json::{Value, json};
use std::path::Path;

fn assert_fails(o: &Outcome, file: &str, needle: &str) {
    assert_eq!(o.code, 1, "stderr: {}", o.stderr);
    assert_eq!(o.stdout, "", "nothing may reach stdout");
    assert!(o.stderr.starts_with("error: "), "{}", o.stderr);
    assert!(o.stderr.contains(file), "must name {file}: {}", o.stderr);
    assert!(
        o.stderr.contains(needle),
        "must mention {needle:?}: {}",
        o.stderr
    );
    assert_eq!(o.stderr.lines().count(), 1, "one error line: {}", o.stderr);
}

/// A project dir holding a copy of the real Python index, and the index path.
fn small() -> (Scratch, std::path::PathBuf) {
    let scratch = Scratch::new();
    let dir = scratch.0.join("p");
    copy_dir(&fixture("small"), &dir);
    (scratch, dir)
}

fn read_index(path: &Path) -> Index {
    protobuf::Message::parse_from_bytes(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn truncated_index_is_rejected() {
    let (_s, dir) = small();
    let path = dir.join("index.scip");
    let bytes = std::fs::read(&path).unwrap();
    // External documentation changes the file length, not the document prefix.
    // Pin the old midpoint (protobuf EOF) and the projected midpoint (partial range).
    for cut in [bytes.len() - 1, 5_642, 30] {
        std::fs::write(&path, &bytes[..cut]).unwrap();
        let o = run(&dir, json!({}));
        assert_fails(&o, "index.scip", "corrupt or truncated");
    }
    std::fs::write(&path, &bytes[..5_409]).unwrap();
    assert_fails(
        &run(&dir, json!({})),
        "index.scip",
        "a range of 1 integers (expected 3 or 4)",
    );
}

#[test]
fn garbage_and_empty_files_are_rejected() {
    let (_s, dir) = small();
    let path = dir.join("index.scip");
    std::fs::write(&path, b"this is not a protobuf index, just text\n").unwrap();
    assert_fails(
        &run(&dir, json!({})),
        "index.scip",
        "not a valid SCIP index",
    );
    std::fs::write(&path, b"").unwrap();
    assert_fails(&run(&dir, json!({})), "index.scip", "no metadata");
}

#[test]
fn unsupported_protocol_version_is_rejected() {
    let (_s, dir) = small();
    let path = dir.join("index.scip");
    let mut idx = read_index(&path);
    idx.metadata.as_mut().unwrap().version = unknown_enum::<ProtocolVersion>(7);
    write_index(&path, &idx);
    assert_fails(
        &run(&dir, json!({})),
        "index.scip",
        "unsupported SCIP protocol version 7",
    );
}

#[test]
fn one_bad_index_fails_the_whole_run() {
    let scratch = Scratch::new();
    let proj = scratch.0.join("p");
    copy_dir(&fixture("large"), &proj);
    let bad = proj.join("gateway-ts/index.scip");
    let bytes = std::fs::read(&bad).unwrap();
    std::fs::write(&bad, &bytes[..bytes.len() / 2]).unwrap();
    assert_fails(
        &run(&proj, json!({})),
        "gateway-ts/index.scip",
        "corrupt or truncated",
    );
}

fn with_document_path(path: &str) -> (Scratch, std::path::PathBuf) {
    let (s, dir) = small();
    let idx_path = dir.join("index.scip");
    let mut idx = read_index(&idx_path);
    idx.documents[1].relative_path = path.to_string();
    write_index(&idx_path, &idx);
    (s, dir)
}

#[test]
fn documents_outside_the_project_root_are_rejected() {
    for (path, needle) in [
        ("../outside.py", "contains `..`"),
        ("shop/../../outside.py", "contains `..`"),
        ("/etc/passwd", "absolute"),
        ("C:/windows/x.py", "absolute"),
        ("shop\\evil.py", "uses `\\`"),
        ("", "empty relative_path"),
    ] {
        let (_s, dir) = with_document_path(path);
        assert_fails(&run(&dir, json!({})), "index.scip", needle);
    }
}

#[test]
fn documents_must_land_inside_the_scope_directory() {
    // The scope is `a/`, but `source_root` maps the documents to `b/`: the host could not
    // attribute those facts to the scope, so the run fails instead of emitting them.
    let scratch = Scratch::new();
    let proj = scratch.0.join("p");
    copy_dir(&fixture("small"), &proj.join("a"));
    let o = run_target(&proj, &proj.join("a"), json!({"source_root": "b"}));
    assert_fails(&o, "a/index.scip", "outside the scope directory");
}

#[test]
fn declared_project_root_must_agree_with_where_the_index_lives() {
    let (_s, dir) = small();
    let path = dir.join("index.scip");
    let mut idx = read_index(&path);

    // Indexed at a parent of the project: documents are relative to a directory outside it.
    let parent = dir.parent().unwrap();
    idx.metadata.as_mut().unwrap().project_root = format!("file://{}", parent.display());
    write_index(&path, &idx);
    assert_fails(
        &run(&dir, json!({})),
        "index.scip",
        "ancestor of the project root",
    );

    // Indexed at a sibling directory of this project that the index is not stored in.
    let proj = dir.parent().unwrap().join("q");
    copy_dir(&dir, &proj.join("svc"));
    let mut idx = read_index(&proj.join("svc/index.scip"));
    idx.metadata.as_mut().unwrap().project_root = format!("file://{}", proj.display());
    write_index(&proj.join("svc/index.scip"), &idx);
    assert_fails(
        &run(&proj, json!({})),
        "svc/index.scip",
        "different directory of this project",
    );

    // ... unless `source_root` says so.
    let o = run(&proj, json!({"source_root": "."}));
    assert_eq!(o.code, 0, "{}", o.stderr);

    // A root that is not a file URI.
    idx.metadata.as_mut().unwrap().project_root = "https://example.com/repo".to_string();
    write_index(&proj.join("svc/index.scip"), &idx);
    assert_fails(
        &run(&proj, json!({})),
        "svc/index.scip",
        "not a file:// URI",
    );
}

#[test]
fn a_root_from_another_machine_is_accepted() {
    // The committed fixtures were indexed under /tmp/siv-scip-fixtures/...: unverifiable here.
    let f = run(&fixture("small"), json!({}));
    assert_eq!(f.code, 0, "{}", f.stderr);
}

fn synthetic(dir: &Path, docs: Vec<scip::types::Document>) {
    write_index(&dir.join("index.scip"), &index(PROJECT_ROOT_FILE_URI, docs));
}

#[test]
fn definitions_of_unsupported_indexers_are_rejected() {
    let s = Scratch::new();
    synthetic(
        &s.0,
        vec![document(
            "A.java",
            vec![occurrence(
                "scip-java maven g 1.0 a/B#",
                &[0, 6, 7],
                DEF,
                &[],
            )],
        )],
    );
    assert_fails(
        &run(&s.0, json!({})),
        "index.scip",
        "unsupported indexer scheme \"scip-java\"",
    );
}

#[test]
fn malformed_symbols_and_ranges_are_rejected() {
    let s = Scratch::new();
    synthetic(
        &s.0,
        vec![document(
            "a.py",
            vec![occurrence(
                "scip-python python p 1.0 no_descriptor_end",
                &[0, 0, 1],
                DEF,
                &[],
            )],
        )],
    );
    assert_fails(
        &run(&s.0, json!({})),
        "index.scip",
        "cannot parse SCIP symbol",
    );

    for (range, needle) in [
        (vec![0, 5], "a range of 2 integers"),
        (vec![3, 5, 2], "invalid range"),
        (vec![-1, 0, 2], "invalid range"),
    ] {
        synthetic(
            &s.0,
            vec![document(
                "a.py",
                vec![occurrence(
                    "scip-python python p 1.0 `a`/__init__:",
                    &range,
                    DEF,
                    &[],
                )],
            )],
        );
        assert_fails(&run(&s.0, json!({})), "index.scip", needle);
    }
}

#[test]
fn bad_options_and_payloads_are_rejected() {
    let (_s, dir) = small();
    let o = run(&dir, json!({"extern_imports": true}));
    assert_eq!((o.code, o.stdout.as_str()), (1, ""));
    assert!(
        o.stderr.contains("unknown option \"extern_imports\""),
        "{}",
        o.stderr
    );

    let o = run(&dir, json!({"source_root": "../x"}));
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("source_root"), "{}", o.stderr);

    let mut payload: Value = json!({
        "project_root": dir.to_string_lossy(),
        "cache_scope": "per_file",
        "options": {},
        "targets": [{"scope_key": "index.scip", "path": dir.join("index.scip").to_string_lossy(),
                     "files": [dir.join("index.scip").to_string_lossy()]}],
    });
    let o = run_payload(&payload.to_string());
    assert_eq!((o.code, o.stdout.as_str()), (1, ""));
    assert!(
        o.stderr.contains("cache_scope = \"per_target\""),
        "{}",
        o.stderr
    );

    payload["cache_scope"] = json!("per_target");
    let o = run_payload(&payload.to_string());
    assert_eq!((o.code, o.stdout.as_str()), (1, ""));
    assert!(o.stderr.contains("must be a directory"), "{}", o.stderr);

    // A listed file outside the project root.
    let other = Scratch::new();
    std::fs::write(other.0.join("x.scip"), b"").unwrap();
    payload["targets"] = json!([{"scope_key": ".", "path": dir.to_string_lossy(),
                                 "files": [other.0.join("x.scip").to_string_lossy()]}]);
    let o = run_payload(&payload.to_string());
    assert_eq!((o.code, o.stdout.as_str()), (1, ""));
    assert!(o.stderr.contains("outside project_root"), "{}", o.stderr);
}

#[test]
fn malformed_is_implementation_relationship_symbols_are_rejected() {
    use protobuf::EnumOrUnknown;
    use scip::types::symbol_information::Kind;
    use scip::types::{Relationship, SymbolInformation};

    let make_info = |symbol: &str, kind: Kind, target: &str| {
        let mut rel = Relationship::new();
        rel.symbol = target.to_string();
        rel.is_implementation = true;
        let mut si = SymbolInformation::new();
        si.symbol = symbol.to_string();
        si.kind = EnumOrUnknown::new(kind);
        si.relationships.push(rel);
        si
    };

    // Type `is_implementation` target checked in `build_types`.
    let s = Scratch::new();
    let mut doc = document(
        "a.py",
        vec![
            occurrence(
                "scip-python python p 1.0 `a`/__init__:",
                &[0, 0, 0],
                DEF,
                &[],
            ),
            occurrence(
                "scip-python python p 1.0 `a`/C#",
                &[1, 6, 7],
                DEF,
                &[1, 0, 2, 0],
            ),
        ],
    );
    doc.symbols.push(make_info(
        "scip-python python p 1.0 `a`/C#",
        Kind::Class,
        "scip-python python p 1.0 no_descriptor_end",
    ));
    synthetic(&s.0, vec![doc]);
    assert_fails(
        &run(&s.0, json!({})),
        "index.scip",
        "cannot parse SCIP symbol",
    );

    // Function `is_implementation` target checked in `structural_relations`.
    let s = Scratch::new();
    let mut doc = document(
        "a.py",
        vec![
            occurrence(
                "scip-python python p 1.0 `a`/__init__:",
                &[0, 0, 0],
                DEF,
                &[],
            ),
            occurrence(
                "scip-python python p 1.0 `a`/f().",
                &[1, 4, 5],
                DEF,
                &[1, 0, 2, 0],
            ),
        ],
    );
    doc.symbols.push(make_info(
        "scip-python python p 1.0 `a`/f().",
        Kind::Function,
        "scip-python python p 1.0 no_descriptor_end",
    ));
    synthetic(&s.0, vec![doc]);
    assert_fails(
        &run(&s.0, json!({})),
        "index.scip",
        "cannot parse SCIP symbol",
    );
}

#[test]
fn python_fixtures_keep_symbols_without_external_documentation() {
    let orderdesk =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/code/services/orderdesk");
    for (dir, count) in [
        (orderdesk, 14),
        (fixture("large").join("billing-py"), 10),
        (fixture("small"), 8),
    ] {
        let index = read_index(&dir.join("index.scip"));
        assert_eq!(index.external_symbols.len(), count);
        for symbol in index.external_symbols {
            assert!(!symbol.symbol.is_empty());
            assert!(symbol.documentation.is_empty());
            assert!(symbol.signature_documentation.is_none());
        }
    }
}
