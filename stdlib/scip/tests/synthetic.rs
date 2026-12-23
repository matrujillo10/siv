//! Behaviour real indexers of the pinned versions do not exercise: indexes without
//! `enclosing_range`, the `Import` role, an explicit `kind`, several indexes in one scope.
//! These are built with the `scip` crate and are *not* a substitute for the real fixtures in
//! `real_indexes.rs`; they pin the documented fallbacks.

mod common;

use common::*;
use protobuf::EnumOrUnknown;
use scip::types::SymbolInformation;
use scip::types::symbol_information::Kind;
use serde_json::json;

const P: &str = "scip-python python p 1.0 ";

fn sym(desc: &str) -> String {
    format!("{P}{desc}")
}

fn info(symbol: &str, kind: Kind) -> SymbolInformation {
    let mut s = SymbolInformation::new();
    s.symbol = symbol.to_string();
    s.kind = EnumOrUnknown::new(kind);
    s
}

fn run_docs(docs: Vec<scip::types::Document>) -> Facts {
    let s = Scratch::new();
    write_index(&s.0.join("index.scip"), &index(PROJECT_ROOT_FILE_URI, docs));
    facts_of(&s.0, json!({}))
}

fn func_doc(
    path: &str,
    module: &str,
    funcs: &[(&str, i32, Option<[i32; 4]>)],
) -> scip::types::Document {
    let mut occs = vec![occurrence(
        &sym(&format!("`{module}`/__init__:")),
        &[0, 0, 0],
        DEF,
        &[],
    )];
    for (name, line, enc) in funcs {
        occs.push(occurrence(
            &sym(&format!("`{module}`/{name}().")),
            &[*line, 4, 8],
            DEF,
            enc.as_ref().map(|e| &e[..]).unwrap_or(&[]),
        ));
    }
    document(path, occs)
}

#[test]
fn without_enclosing_ranges_a_function_extends_to_the_next_definition() {
    let mut doc = func_doc("a.py", "a", &[("f", 2, None), ("g", 10, None)]);
    // A reference to g inside f's definition-order extent, one after g (attributed to g, the
    // documented fallback), one before any definition (attributed to nothing).
    for line in [4, 12, 1] {
        doc.occurrences
            .push(occurrence(&sym("`a`/g()."), &[line, 8, 9], READ, &[]));
    }
    let f = run_docs(vec![doc]);
    let (fid, gid) = ("python:p:a/f().", "python:p:a/g().");
    assert_eq!(f.entity(fid).attrs["extent"], json!("definition_order"));
    assert_eq!(f.entity(gid).attrs["extent"], json!("definition_order"));
    f.assert_rel("code.Function.calls", fid, gid);
    f.assert_rel("code.Function.calls", gid, gid);
    assert_eq!(
        f.rels("code.Function.calls"),
        2,
        "the reference at line 2 has no function"
    );
    assert_eq!(
        f.relations[&("code.Function.calls".into(), fid.into(), gid.into())].1,
        5
    );
}

#[test]
fn enclosing_ranges_nest_and_the_innermost_function_wins() {
    let mut doc = func_doc(
        "a.py",
        "a",
        &[
            ("outer", 2, Some([2, 0, 20, 0])),
            ("inner", 5, Some([5, 4, 8, 0])),
            ("t", 30, Some([30, 0, 31, 0])),
        ],
    );
    for line in [6, 10] {
        doc.occurrences
            .push(occurrence(&sym("`a`/t()."), &[line, 8, 9], READ, &[]));
    }
    // After every extent: module level, attributed to nothing.
    doc.occurrences
        .push(occurrence(&sym("`a`/t()."), &[25, 0, 1], READ, &[]));
    let f = run_docs(vec![doc]);
    assert_eq!(
        f.entity("python:p:a/t().").attrs["extent"],
        json!("enclosing_range")
    );
    f.assert_rel(
        "code.Function.calls",
        "python:p:a/inner().",
        "python:p:a/t().",
    );
    f.assert_rel(
        "code.Function.calls",
        "python:p:a/outer().",
        "python:p:a/t().",
    );
    assert_eq!(f.rels("code.Function.calls"), 2);
    assert_eq!(
        f.relations[&(
            "code.Function.calls".into(),
            "python:p:a/inner().".into(),
            "python:p:a/t().".into()
        )]
            .1,
        7
    );
}

#[test]
fn the_import_role_makes_the_owning_module_imported() {
    // `a` mentions `b.f` with the Import role (a `from b import f` seen by an indexer that
    // does not reference the module itself).
    let a = document(
        "a.py",
        vec![
            occurrence(&sym("`a`/__init__:"), &[0, 0, 0], DEF, &[]),
            occurrence(&sym("`b`/f()."), &[0, 14, 15], IMPORT, &[]),
            occurrence(&sym("`ext.lib`/g()."), &[1, 14, 15], IMPORT, &[]),
        ],
    );
    let b = func_doc("b.py", "b", &[("f", 1, Some([1, 0, 3, 0]))]);
    let f = run_docs(vec![a, b]);
    f.assert_rel("code.Module.imports", "python:p:a", "python:p:b");
    // `ext.lib` is a module of the same package that no index defines: not external, no edge.
    assert_eq!(f.rels("code.Module.imports"), 1);
    assert_eq!(f.rels("code.Module.imports_external"), 0);
}

#[test]
fn packages_no_index_defines_are_external_modules() {
    let a = document(
        "a.py",
        vec![
            occurrence(&sym("`a`/__init__:"), &[0, 0, 0], DEF, &[]),
            occurrence(
                "scip-python python requests 2.31 `requests.api`/__init__:",
                &[0, 5, 17],
                READ,
                &[],
            ),
            occurrence(
                "scip-python python requests 2.32 `requests.api`/get().",
                &[3, 0, 3],
                IMPORT,
                &[],
            ),
        ],
    );
    let f = run_docs(vec![a]);
    f.assert_rel(
        "code.Module.imports_external",
        "python:p:a",
        "external:python:requests:requests.api",
    );
    assert_eq!(f.ids_of("code.ExternalModule").len(), 1);
    assert_eq!(f.entity("external:python:requests:requests.api").line, 1);
    // No version anywhere in the ID: both mentions are one module.
    assert!(f.entities.keys().all(|id| !id.contains("2.3")));
}

#[test]
fn an_explicit_kind_makes_a_term_a_function() {
    // scip-go style: an interface method is a term (`Iface#M.`) and only `kind` says so.
    let module = "scip-go gomod m . `m/x`/";
    let doc = document(
        "x.go",
        vec![
            occurrence(module, &[0, 8, 9], DEF, &[]),
            occurrence(&format!("{module}Iface#"), &[2, 5, 10], DEF, &[2, 0, 5, 1]),
            occurrence(&format!("{module}Iface#M."), &[3, 1, 2], DEF, &[3, 1, 12]),
            occurrence(
                &format!("{module}Iface#field."),
                &[4, 1, 6],
                DEF,
                &[4, 1, 12],
            ),
        ],
    );
    let mut doc = doc;
    doc.symbols = vec![
        info(&format!("{module}Iface#"), Kind::Interface),
        info(&format!("{module}Iface#M."), Kind::MethodSpecification),
        info(&format!("{module}Iface#field."), Kind::Field),
    ];
    let f = run_docs(vec![doc]);
    let m = "go:m:`m/x`/Iface#M.";
    assert_eq!(f.entity(m).etype, "code.Function");
    assert_eq!(f.entity(m).attrs["abstract"], json!(true));
    assert!(
        !f.entities.contains_key("go:m:`m/x`/Iface#field."),
        "a field is not a function"
    );
    f.assert_rel("code.Type.has_method", "go:m:`m/x`/Iface#", m);
}

#[test]
fn indexes_of_one_scope_link_across_each_other() {
    // `app`'s index references a function that only `lib`'s index defines.
    let s = Scratch::new();
    let lib_sym = "scip-python python lib 1.0 `lib`/f().";
    write_index(
        &s.0.join("lib/index.scip"),
        &index(
            PROJECT_ROOT_FILE_URI,
            vec![document(
                "lib.py",
                vec![
                    occurrence(
                        "scip-python python lib 1.0 `lib`/__init__:",
                        &[0, 0, 0],
                        DEF,
                        &[],
                    ),
                    occurrence(lib_sym, &[0, 4, 5], DEF, &[0, 0, 2, 0]),
                ],
            )],
        ),
    );
    write_index(
        &s.0.join("app/index.scip"),
        &index(
            PROJECT_ROOT_FILE_URI,
            vec![document(
                "app.py",
                vec![
                    occurrence(
                        "scip-python python app 2.0 `app`/__init__:",
                        &[0, 0, 0],
                        DEF,
                        &[],
                    ),
                    occurrence(
                        "scip-python python app 2.0 `app`/main().",
                        &[0, 4, 8],
                        DEF,
                        &[0, 0, 5, 0],
                    ),
                    occurrence(
                        "scip-python python lib 1.1 `lib`/f().",
                        &[2, 4, 5],
                        READ,
                        &[],
                    ),
                    occurrence(
                        "scip-python python lib 1.1 `lib`/__init__:",
                        &[3, 4, 5],
                        READ,
                        &[],
                    ),
                    occurrence(
                        "scip-python python other 1.1 `zzz`/h().",
                        &[4, 4, 5],
                        READ,
                        &[],
                    ),
                ],
            )],
        ),
    );
    let f = facts_of(&s.0, json!({}));
    f.assert_rel(
        "code.Function.calls",
        "python:app:app/main().",
        "python:lib:lib/f().",
    );
    f.assert_rel("code.Module.imports", "python:app:app", "python:lib:lib");
    assert_eq!(f.entity("python:lib:lib/f().").file, "lib/lib.py");
    assert_eq!(f.entity("python:app:app/main().").file, "app/app.py");
    // `zzz.h` is defined nowhere in the scope: not an endpoint.
    assert_eq!(f.rels("code.Function.calls"), 1);
}

#[test]
fn a_definition_whose_module_no_document_defines_is_skipped() {
    // scip-python files some decorated definitions under the decorator's module
    // (`functools/yield_lines#` defined in a document of another module). Such a symbol is not
    // code of the scope: no entity, and nothing relates to it.
    let mut doc = func_doc("a.py", "a", &[("f", 2, Some([2, 0, 6, 0]))]);
    doc.occurrences.push(occurrence(
        &sym("functools/yield_lines#"),
        &[8, 0, 11],
        DEF,
        &[8, 0, 12, 0],
    ));
    doc.occurrences.push(occurrence(
        &sym("functools/yield_lines#"),
        &[4, 4, 15],
        READ,
        &[],
    ));
    let f = run_docs(vec![doc]);
    assert!(f.entities.keys().all(|id| !id.contains("yield_lines")));
    assert!(f.entities.contains_key("python:p:a/f()."));
    assert_eq!(f.rels("code.Function.uses_type"), 0);
}

#[test]
fn multi_module_and_import_only_documents_skip_ambiguous_import_attribution() {
    let ts_a = "scip-typescript npm pkg 1.0 `types.d.ts`/`\"a\"`/";
    let ts_b = "scip-typescript npm pkg 1.0 `types.d.ts`/`\"b\"`/";
    let ts_helper = "scip-typescript npm pkg 1.0 `types.d.ts`/`\"a\"`/helper().";
    let ts_ext = "scip-typescript npm ext 1.0 `ext.d.ts`/`\"ext\"`/";
    let ts_other = "scip-typescript npm pkg 1.0 src/`other.ts`/";

    let multi = document(
        "types.d.ts",
        vec![
            occurrence(ts_a, &[0, 0, 1], DEF, &[]),
            occurrence(ts_b, &[5, 0, 1], DEF, &[]),
            occurrence(ts_helper, &[1, 0, 6], DEF, &[1, 0, 3, 0]),
            occurrence(ts_helper, &[2, 4, 10], READ, &[]),
            occurrence(ts_other, &[3, 0, 5], READ, &[]),
            occurrence(ts_ext, &[4, 0, 3], READ, &[]),
        ],
    );
    let import_only = document(
        "reexport.ts",
        vec![
            occurrence(ts_other, &[0, 0, 5], READ, &[]),
            occurrence(ts_ext, &[1, 0, 3], READ, &[]),
        ],
    );
    let other = document(
        "src/other.ts",
        vec![occurrence(ts_other, &[0, 0, 1], DEF, &[])],
    );

    let f = run_docs(vec![multi, import_only, other]);
    assert!(f.entities.contains_key("typescript:pkg:a"));
    assert!(f.entities.contains_key("typescript:pkg:b"));
    assert!(f.entities.contains_key("typescript:pkg:src/other.ts"));
    assert_eq!(f.rels("code.Module.imports"), 0);
    assert_eq!(f.rels("code.Module.imports_external"), 0);
    assert_eq!(
        f.ids_of("code.ExternalModule").len(),
        0,
        "skipped imports must not leave orphaned ExternalModule entities"
    );
    f.assert_rel(
        "code.Function.calls",
        "typescript:pkg:`types.d.ts`/`\"a\"`/helper().",
        "typescript:pkg:`types.d.ts`/`\"a\"`/helper().",
    );
}
