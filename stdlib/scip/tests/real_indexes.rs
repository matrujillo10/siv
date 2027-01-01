//! The extractor over indexes produced by the real indexers (scip-python 0.6.8,
//! scip-typescript 0.6.2, scip-go 0.2.10), committed under `l2/fixtures/`.

mod common;

use common::*;
use serde_json::{Value, json};

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

#[test]
fn python_small_calls_imports_implements() {
    let f = facts_of(&fixture("small"), json!({}));
    let m = |n: &str| format!("python:shop:{n}");
    let t = |n: &str| format!("python:shop:`shop.{n}");

    // Modules: one per document, named by the dotted module path.
    for module in [
        "main",
        "shop",
        "shop.adapters",
        "shop.orders",
        "shop.ports",
        "shop.util",
    ] {
        assert_eq!(f.entity(&m(module)).etype, "code.Module", "{module}");
    }
    assert_eq!(f.entity(&m("shop.ports")).file, "shop/ports.py");

    // Types, with `kind` derived without an indexer kind (scip-python leaves it unspecified).
    let notifier = format!("{}/Notifier#", t("ports`"));
    let email = format!("{}/EmailNotifier#", t("adapters`"));
    assert_eq!(s(&f.entity(&notifier).attrs["kind"]), "interface");
    assert_eq!(s(&f.entity(&email).attrs["kind"]), "class");
    assert_eq!(
        (f.entity(&notifier).file.as_str(), f.entity(&notifier).line),
        ("shop/ports.py", 4)
    );
    assert_eq!(
        s(&f.entity(&email).attrs["qualified_name"]),
        "shop.adapters:EmailNotifier"
    );

    // Functions: protocol methods are abstract, `extent` comes from enclosing_range.
    let n_send = format!("{notifier}send().");
    let e_send = format!("{email}send().");
    assert_eq!(f.entity(&n_send).attrs["abstract"], json!(true));
    assert_eq!(f.entity(&e_send).attrs["abstract"], json!(false));
    assert_eq!(s(&f.entity(&e_send).attrs["kind"]), "method");
    assert_eq!(s(&f.entity(&e_send).attrs["extent"]), "enclosing_range");
    let validate = format!("{}/validate().", t("orders`"));
    let place = format!("{}/OrderService#place().", t("orders`"));
    let render = format!("{}/render().", t("util`"));
    assert_eq!(s(&f.entity(&validate).attrs["kind"]), "function");

    // calls: attributed to the enclosing function; a call through the protocol targets the
    // protocol method, and `overrides` links the implementations.
    f.assert_rel("code.Function.calls", &place, &validate);
    f.assert_rel("code.Function.calls", &place, &n_send);
    f.assert_no_rel("code.Function.calls", &place, &e_send);
    f.assert_rel("code.Function.calls", &e_send, &render);
    f.assert_rel("code.Function.calls", "python:shop:main/main().", &place);
    f.assert_rel("code.Function.overrides", &e_send, &n_send);
    assert_eq!(
        f.relations[&(
            "code.Function.calls".into(),
            place.clone(),
            validate.clone()
        )],
        ("shop/orders.py".into(), 13)
    );
    assert_eq!(
        f.relations[&("code.Function.calls".into(), place.clone(), n_send.clone())],
        ("shop/orders.py".into(), 15)
    );

    // implements, imports (internal and external), containment.
    f.assert_rel("code.Type.implements", &email, &notifier);
    f.assert_rel(
        "code.Type.implements",
        &format!("{}/SmsNotifier#", t("adapters`")),
        &notifier,
    );
    f.assert_rel("code.Module.imports", &m("main"), &m("shop.adapters"));
    f.assert_rel("code.Module.imports", &m("main"), &m("shop.orders"));
    f.assert_rel("code.Module.imports", &m("shop.adapters"), &m("shop.ports"));
    f.assert_rel("code.Module.imports", &m("shop.adapters"), &m("shop.util"));
    f.assert_no_rel("code.Module.imports", &m("shop.util"), &m("shop.adapters"));
    f.assert_rel(
        "code.Module.imports_external",
        &m("shop.ports"),
        "external:python:python-stdlib:typing",
    );
    f.assert_rel("code.Module.defines_function", &m("shop.orders"), &validate);
    f.assert_rel("code.Module.defines_type", &m("shop.ports"), &notifier);
    f.assert_rel("code.Type.has_method", &email, &e_send);
    f.assert_rel(
        "code.Function.uses_type",
        &format!("{}/OrderService#__init__().", t("orders`")),
        &notifier,
    );

    // IDs carry no file, line or package version.
    for id in f.entities.keys() {
        assert!(!id.contains("1.0.0") && !id.contains(".py"), "{id}");
    }
}

#[test]
fn typescript_medium_interfaces_constructors_and_ambient_modules() {
    let f = facts_of(&fixture("medium"), json!({}));
    let m = |n: &str| format!("typescript:shop:src/{n}");
    let ports = |n: &str| format!("typescript:shop:src/`ports.ts`/{n}");
    let storage = |n: &str| format!("typescript:shop:src/`storage.ts`/{n}");
    let orders = |n: &str| format!("typescript:shop:src/`orders.ts`/{n}");

    assert_eq!(s(&f.entity(&ports("Store#")).attrs["kind"]), "interface");
    assert_eq!(s(&f.entity(&storage("FileStore#")).attrs["kind"]), "class");
    assert_eq!(
        f.entity(&ports("Store#save().")).attrs["abstract"],
        json!(true)
    );
    assert_eq!(
        s(&f.entity(&ports("Store#save().")).attrs["extent"]),
        "none"
    );
    assert_eq!(
        s(&f.entity(&orders("OrderService#`<constructor>`().")).attrs["kind"]),
        "constructor"
    );

    let place = orders("OrderService#place().");
    f.assert_rel("code.Function.calls", &place, &orders("validate()."));
    f.assert_rel("code.Function.calls", &place, &ports("Store#save()."));
    f.assert_rel("code.Function.calls", &place, &ports("Notifier#send()."));
    f.assert_rel(
        "code.Function.calls",
        &storage("AuditedStore#save()."),
        &ports("Notifier#send()."),
    );
    f.assert_rel(
        "code.Function.calls",
        &storage("FileStore#load()."),
        &storage("FileStore#file()."),
    );
    // `new X()` references the constructor.
    f.assert_rel(
        "code.Function.calls",
        "typescript:shop:src/`main.ts`/main().",
        &storage("FileStore#`<constructor>`()."),
    );
    f.assert_rel(
        "code.Type.implements",
        &storage("FileStore#"),
        &ports("Store#"),
    );
    f.assert_rel(
        "code.Type.implements",
        &storage("AuditedStore#"),
        &ports("Store#"),
    );
    f.assert_rel(
        "code.Function.overrides",
        &storage("FileStore#save()."),
        &ports("Store#save()."),
    );

    f.assert_rel("code.Module.imports", &m("main.ts"), &m("storage.ts"));
    f.assert_rel("code.Module.imports", &m("storage.ts"), &m("ports.ts"));
    f.assert_no_rel("code.Module.imports", &m("ports.ts"), &m("storage.ts"));
    // Node built-ins import as ambient modules of `@types/node`; the namespace `path` inside
    // the `"path"` module is not a second module.
    f.assert_rel(
        "code.Module.imports_external",
        &m("storage.ts"),
        "external:typescript:@types/node:fs",
    );
    f.assert_rel(
        "code.Module.imports_external",
        &m("storage.ts"),
        "external:typescript:@types/node:path",
    );
    assert_eq!(f.ids_of("code.ExternalModule").len(), 2);
    assert_eq!(f.entity("external:typescript:@types/node:fs").line, 1);
    assert_eq!(
        f.entity("external:typescript:@types/node:fs").file,
        "src/storage.ts"
    );
}

#[test]
fn go_package_symbols_interfaces_and_multi_file_packages() {
    let f = facts_of(&fixture("large").join("ledger-go"), json!({}));
    let pkg = |p: &str| format!("go:example.com/ledger:example.com/ledger/{p}");
    let sym = |p: &str, n: &str| format!("go:example.com/ledger:`example.com/ledger/{p}`/{n}");

    // A Go package is one module, however many files it spans.
    assert_eq!(f.entity(&pkg("store")).etype, "code.Module");
    f.assert_rel(
        "code.Module.defines_function",
        &pkg("store"),
        &sym("store", "Memory#Append()."),
    );
    f.assert_rel(
        "code.Module.defines_function",
        &pkg("store"),
        &sym("store", "Memory#Entries()."),
    );
    assert_eq!(
        f.entity(&sym("store", "Memory#Append().")).file,
        "store/memory.go"
    );
    assert_eq!(
        f.entity(&sym("store", "Memory#Entries().")).file,
        "store/query.go"
    );

    // scip-go gives kinds: struct, interface, and the interface methods as abstract functions.
    assert_eq!(
        s(&f.entity(&sym("ledger", "Store#")).attrs["kind"]),
        "interface"
    );
    assert_eq!(
        s(&f.entity(&sym("store", "Memory#")).attrs["kind"]),
        "struct"
    );
    assert_eq!(
        s(&f.entity(&sym("ledger", "Entry#")).attrs["kind"]),
        "struct"
    );
    let append = sym("ledger", "Store#Append.");
    assert_eq!(f.entity(&append).etype, "code.Function");
    assert_eq!(f.entity(&append).attrs["abstract"], json!(true));
    f.assert_rel("code.Type.has_method", &sym("ledger", "Store#"), &append);

    // Implicit interface satisfaction, at type and method level.
    f.assert_rel(
        "code.Type.implements",
        &sym("store", "Memory#"),
        &sym("ledger", "Store#"),
    );
    f.assert_rel(
        "code.Function.overrides",
        &sym("store", "Memory#Append()."),
        &append,
    );
    f.assert_rel(
        "code.Function.overrides",
        &sym("store", "Memory#Entries()."),
        &sym("ledger", "Store#Entries."),
    );

    // Calls through the interface and across packages.
    f.assert_rel("code.Function.calls", &sym("ledger", "Post()."), &append);
    f.assert_rel(
        "code.Function.calls",
        &sym("ledger", "Balance()."),
        &sym("ledger", "Store#Entries."),
    );
    let main = sym("cmd/ledgerd", "main().");
    f.assert_rel("code.Function.calls", &main, &sym("store", "NewMemory()."));
    f.assert_rel("code.Function.calls", &main, &sym("ledger", "Post()."));
    f.assert_rel("code.Function.calls", &main, &sym("ledger", "Balance()."));
    assert_eq!(
        f.relations[&(
            "code.Function.calls".into(),
            main.clone(),
            sym("ledger", "Post().")
        )]
            .1,
        12
    );

    f.assert_rel("code.Module.imports", &pkg("cmd/ledgerd"), &pkg("store"));
    f.assert_rel("code.Module.imports", &pkg("cmd/ledgerd"), &pkg("ledger"));
    f.assert_rel("code.Module.imports", &pkg("store"), &pkg("ledger"));
    f.assert_no_rel("code.Module.imports", &pkg("ledger"), &pkg("store"));
    for (from, to) in [("cmd/ledgerd", "fmt"), ("ledger", "fmt"), ("store", "sync")] {
        f.assert_rel(
            "code.Module.imports_external",
            &pkg(from),
            &format!("external:go:github.com/golang/go/src:{to}"),
        );
    }
    assert_eq!(
        f.entity(&pkg("cmd/ledgerd")).attrs["package"],
        json!("example.com/ledger")
    );
}

#[test]
fn one_scope_resolves_several_indexes_in_three_languages() {
    let f = facts_of(&fixture("large"), json!({}));
    let languages: std::collections::BTreeSet<String> = f
        .entities
        .values()
        .filter(|e| e.etype == "code.Module")
        .map(|e| s(&e.attrs["language"]).to_string())
        .collect();
    assert_eq!(
        languages.into_iter().collect::<Vec<_>>(),
        ["go", "python", "typescript"]
    );
    // source_file is the indexed source, relative to the project, below each index's directory.
    for e in f
        .entities
        .values()
        .filter(|e| e.etype != "code.ExternalModule")
    {
        assert!(
            ["billing-py/", "gateway-ts/", "ledger-go/"]
                .iter()
                .any(|p| e.file.starts_with(p)),
            "{}",
            e.file
        );
        assert!(!e.file.ends_with(".scip"));
    }
    // Inheritance and abstract classes.
    f.assert_rel(
        "code.Type.implements",
        "typescript:gateway:src/`routes.ts`/HealthHandler#",
        "typescript:gateway:src/`handler.ts`/Handler#",
    );
    f.assert_rel(
        "code.Function.overrides",
        "typescript:gateway:src/`routes.ts`/EchoHandler#handle().",
        "typescript:gateway:src/`handler.ts`/Handler#handle().",
    );
    f.assert_rel(
        "code.Type.implements",
        "python:billing:`billing.repo`/InMemoryRepo#",
        "python:billing:`billing.repo`/Repository#",
    );
    f.assert_rel(
        "code.Type.implements",
        "python:billing:`billing.models`/Invoice#",
        "python:billing:`billing.models`/Entity#",
    );
    f.assert_rel(
        "code.Module.imports_external",
        "typescript:gateway:src/server.ts",
        "external:typescript:@types/node:http",
    );
    f.assert_rel(
        "code.Module.imports_external",
        "python:billing:billing.service",
        "external:python:python-stdlib:json",
    );
    // A nested function is attributed to its own extent, not to the enclosing method.
    f.assert_rel(
        "code.Function.calls",
        "python:billing:`billing.service`/InvoiceService#create().",
        "python:billing:`billing.service`/InvoiceService#to_money().",
    );
}

#[test]
fn output_is_deterministic_and_matches_the_certified_facts() {
    for size in ["small", "medium", "large"] {
        let a = run(&fixture(size), json!({}));
        let b = run(&fixture(size), json!({}));
        assert_eq!(a.stdout, b.stdout, "{size}");
        let expected =
            std::fs::read_to_string(fixture(size).parent().unwrap().join("expected.facts.jsonl"))
                .unwrap();
        assert_eq!(
            a.stdout, expected,
            "{size}: regenerate l2/fixtures/{size}/expected.facts.jsonl"
        );
    }
}

#[test]
fn ids_are_stable_when_every_line_shifts() {
    // Shift every range of the real Python index down by 7 lines (as if a header comment had
    // been added to each file): IDs and edges must not change, only lines.
    let scratch = Scratch::new();
    let dir = scratch.0.join("p");
    copy_dir(&fixture("small"), &dir);
    let path = dir.join("index.scip");
    let mut idx = protobuf::Message::parse_from_bytes(&std::fs::read(&path).unwrap())
        .map(|i: scip::types::Index| i)
        .unwrap();
    let shift = |v: &mut Vec<i32>| {
        if !v.is_empty() {
            v[0] += 7;
            if v.len() == 4 {
                v[2] += 7;
            }
        }
    };
    for d in &mut idx.documents {
        for o in &mut d.occurrences {
            shift(&mut o.range);
            shift(&mut o.enclosing_range);
        }
    }
    write_index(&path, &idx);
    let before = facts_of(&fixture("small"), json!({}));
    let after = facts_of(&dir, json!({}));
    assert_eq!(
        before.entities.keys().collect::<Vec<_>>(),
        after.entities.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        before.relations.keys().collect::<Vec<_>>(),
        after.relations.keys().collect::<Vec<_>>()
    );
    for (id, e) in &before.entities {
        assert_eq!(after.entities[id].line, e.line + 7, "{id}");
        assert_eq!(after.entities[id].attrs, e.attrs, "{id}");
    }
}

#[test]
fn external_imports_can_be_turned_off() {
    let f = facts_of(&fixture("medium"), json!({"external_imports": false}));
    assert!(f.ids_of("code.ExternalModule").is_empty());
    assert_eq!(f.rels("code.Module.imports_external"), 0);
    assert!(f.rels("code.Module.imports") > 0);
}

#[test]
fn source_root_maps_documents_when_the_index_lives_elsewhere() {
    // The index sits in `idx/` but its documents are relative to the project root.
    let scratch = Scratch::new();
    let dir = scratch.0.join("p");
    copy_dir(&fixture("small"), &dir);
    std::fs::create_dir_all(dir.join("idx")).unwrap();
    std::fs::rename(dir.join("index.scip"), dir.join("idx/index.scip")).unwrap();
    let f = facts_of(&dir, json!({"source_root": "."}));
    assert_eq!(f.entity("python:shop:shop.ports").file, "shop/ports.py");
    // Without it, documents are taken relative to the index's own directory.
    let f = facts_of(&dir, json!({}));
    assert_eq!(f.entity("python:shop:shop.ports").file, "idx/shop/ports.py");
}

#[test]
fn a_second_scope_in_the_same_payload_is_extracted_independently() {
    let scratch = Scratch::new();
    let proj = scratch.0.join("p");
    copy_dir(&fixture("large"), &proj);
    let t = |d: &str| {
        let path = proj.join(d);
        let files: Vec<String> = scip_files(&path)
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        json!({"scope_key": d, "path": path.to_string_lossy(), "files": files})
    };
    let payload = json!({
        "project_root": proj.to_string_lossy(),
        "cache_scope": "per_target",
        "options": {},
        "targets": [t("billing-py"), t("ledger-go")],
    });
    let o = run_payload(&payload.to_string());
    assert_eq!(o.code, 0, "{}", o.stderr);
    let f = Facts::parse(&o.stdout);
    assert!(
        f.entities
            .keys()
            .any(|id| id.starts_with("python:billing:"))
    );
    assert!(
        f.entities
            .keys()
            .any(|id| id.starts_with("go:example.com/ledger:"))
    );
    assert!(!f.entities.keys().any(|id| id.starts_with("typescript:")));
}

/// Every relation is emitted under its canonical name `<metamodel>.<Receiver>.<relation>` as
/// declared in `schema.siv`, and every declared relation of the fixtures is exercised: a rule
/// binder (`bind relation code.Function.calls as ...`) resolves the name verbatim, a short
/// `Function.calls` would silently bind nothing.
#[test]
fn relations_use_the_qualified_names_declared_in_the_schema() {
    let schema = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("schema.siv"),
    )
    .unwrap();
    let declared: std::collections::BTreeSet<String> = schema
        .lines()
        .filter_map(|l| l.trim().strip_prefix("relation "))
        .map(|l| format!("code.{}", l.split('(').next().unwrap()))
        .collect();
    assert_eq!(declared.len(), 10, "{declared:?}");
    let mut seen = std::collections::BTreeSet::new();
    for size in ["small", "medium", "large"] {
        let f = facts_of(&fixture(size), json!({}));
        for (name, _, _) in f.relations.keys() {
            assert!(
                declared.contains(name),
                "{size}: undeclared relation {name}"
            );
            seen.insert(name.clone());
        }
    }
    assert_eq!(seen, declared, "a declared relation no fixture produces");
}

#[test]
fn namespaces_are_the_segment_prefixes_of_module_names() {
    // Python: dotted names. `shop` is the package module and a prefix of every other module.
    let f = facts_of(&fixture("small"), json!({}));
    let ns = |n: &str| format!("namespace:python:shop:{n}");
    let m = |n: &str| format!("python:shop:{n}");
    assert_eq!(f.entity(&ns("shop")).etype, "code.Namespace");
    assert_eq!(
        s(&f.entity(&ns("shop.orders")).attrs["name"]),
        "shop.orders"
    );
    assert_eq!(s(&f.entity(&ns("shop")).attrs["language"]), "python");
    assert_eq!(s(&f.entity(&ns("shop")).attrs["package"]), "shop");
    for module in [
        "shop",
        "shop.adapters",
        "shop.orders",
        "shop.ports",
        "shop.util",
    ] {
        f.assert_rel("code.Namespace.contains", &ns("shop"), &m(module));
    }
    // `main` is a module of its own: its namespace is itself, not a prefix of `shop.*`.
    f.assert_rel("code.Namespace.contains", &ns("main"), &m("main"));
    f.assert_no_rel("code.Namespace.contains", &ns("shop"), &m("main"));
    // A namespace is a prefix at a segment boundary only: `shop.ord` is not one.
    f.assert_no_rel(
        "code.Namespace.contains",
        &ns("shop.orders"),
        &m("shop.ports"),
    );
    assert!(!f.entities.contains_key(&ns("shop.ord")));
    // Namespace facts point at the first module they contain.
    assert_eq!(f.entity(&ns("shop")).file, "shop/__init__.py");

    // TypeScript and Go: `/`-separated paths.
    let f = facts_of(&fixture("large"), json!({}));
    f.assert_rel(
        "code.Namespace.contains",
        "namespace:typescript:gateway:src",
        "typescript:gateway:src/server.ts",
    );
    f.assert_rel(
        "code.Namespace.contains",
        "namespace:go:example.com/ledger:example.com/ledger/cmd",
        "go:example.com/ledger:example.com/ledger/cmd/ledgerd",
    );
    f.assert_rel(
        "code.Namespace.contains",
        "namespace:go:example.com/ledger:example.com/ledger",
        "go:example.com/ledger:example.com/ledger/store",
    );
    // The same prefix of two packages is two namespaces.
    f.assert_no_rel(
        "code.Namespace.contains",
        "namespace:typescript:gateway:src",
        "python:billing:billing.cli",
    );
}
