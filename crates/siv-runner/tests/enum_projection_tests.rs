//! Enum attributes of entities typed by `bind relation` (promotion): one canonical spelling in
//! storage, rules and Back-end input, and a fail-closed `ERROR` when another type of the same
//! entity reads the field as a `String`.

use serde_json::json;
use siv_ir::ast::Declaration;
use siv_ir::verdict::VerdictStatus;
use siv_runner::{
    ProjectionResult, RuleSubject, build_least_privilege_input, data_quality_verdict_for_rule,
    eval_declarative_rule, project_binder_to_sqlite,
};
use siv_solver::{MergedModel, merge_l0_package};
use siv_store::{FactStore, ingest_jsonl};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;

const SRC: &str = r#"
metamodel M {
  enum Status { Pending, Done }
  entity Root {}
  entity Tag {}
  entity Item { a: Status  b: Status }
  subset Hot of Item
  relation Root.owns(Item)
  relation Root.pre(Tag)
  relation Root.hot(Hot)
  relation Item.tags(Tag)
}
metamodel N {
  entity Log {}
  entity Rec { a: String  b: String }
  relation Log.logs(Rec)
}
rule m.ne on M { summary "s" docs "d" invariant { for i: Item assert i.a != i.b } }
rule m.eq on M { summary "s" docs "d" invariant { for i: Item assert i.a == i.b } }
rule m.lit on M { summary "s" docs "d" invariant { for i: Item assert i.a != Status.Pending } }
rule n.lit on N { summary "s" docs "d" invariant { for r: Rec assert r.a != "Status.Pending" } }
rule n.eq on N { summary "s" docs "d" invariant { for r: Rec assert r.a == r.b } }
"#;

/// Every valid way to write a variant, plus a second variant.
const SPELLINGS: [&str; 5] = [
    "Pending",
    "Status.Pending",
    "M.Status.Pending",
    "Done",
    "Status.Done",
];

const OWNS: &str = "bind relation raw.owns as M.Root.owns";
const LOGS: &str = "bind relation raw.logs as N.Log.logs";

fn variant(spelling: &str) -> &str {
    spelling.rsplit('.').next().unwrap()
}

struct Projected {
    env: siv_lang::TypeEnv,
    model: MergedModel,
    store: FactStore,
    proj: ProjectionResult,
}

/// Projects `items` (`id`, `a`, `b`) as facts of type `item_type`. Each one is the destination of a
/// `raw.owns`, `raw.logs`, `raw.pre` and `raw.hot` edge and the source of a `raw.tags` edge; only
/// the relations that `binder` binds have any effect.
fn project(item_type: &str, binder: &str, items: &[(String, &str, &str)]) -> Projected {
    let file = siv_lang::parse_file("mm.siv", SRC).unwrap();
    let env = siv_lang::typecheck_files(std::slice::from_ref(&file)).unwrap();
    let model = merge_l0_package(&env, &[file]).unwrap();

    let file = siv_lang::parse_file("b.siv", &format!("binder app {{\n{binder}\n}}")).unwrap();
    let Declaration::Binder(decl) = &file.declarations[0] else {
        unreachable!();
    };
    let (binder, _) = siv_pkg::flatten_binder(
        std::path::Path::new("."),
        std::path::Path::new("siv/binder.siv"),
        decl,
        &BTreeMap::new(),
    )
    .unwrap();

    let entity = |id: &str, ty: &str, attrs: serde_json::Value| json!({"kind": "entity", "id": id, "type": ty, "attrs": attrs, "source_file": "f", "line": 1});
    let edge = |name: &str, from: &str, to: &str| json!({"kind": "relation", "name": name, "from": from, "to": to, "source_file": "f", "line": 1});
    let mut facts = vec![
        entity("hub", "raw.Hub", json!({})),
        entity("tag", "raw.Tag", json!({})),
    ];
    for (id, a, b) in items {
        facts.push(entity(id, item_type, json!({"a": a, "b": b})));
        for rel in ["raw.owns", "raw.logs", "raw.pre", "raw.hot"] {
            facts.push(edge(rel, "hub", id));
        }
        facts.push(edge("raw.tags", id, "tag"));
    }
    let lines: Vec<String> = facts.iter().map(|f| f.to_string()).collect();
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(lines.join("\n")), "ext", "f").unwrap();
    let proj = project_binder_to_sqlite(&mut store, &env, &binder).unwrap();
    Projected {
        env,
        model,
        store,
        proj,
    }
}

impl Projected {
    fn stored(&self, id: &str, attr: &str) -> String {
        self.store
            .connection()
            .query_row(
                "SELECT val_text FROM mm_attrs WHERE entity_id = ?1 AND attr_name = ?2",
                [id, attr],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn members(&self, ty: &str) -> BTreeSet<String> {
        self.store
            .connection()
            .prepare("SELECT entity_id FROM mm_members WHERE canonical_type = ?1")
            .unwrap()
            .query_map([ty], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn findings(&self, rule: &str) -> BTreeSet<String> {
        let rule = self.model.rules.iter().find(|r| r.name == rule).unwrap();
        let v = eval_declarative_rule(self.store.connection(), &self.model, rule, "s").unwrap();
        assert!(v.error.is_none(), "{:?}", v.error);
        v.findings.into_iter().map(|f| f.entity_id).collect()
    }

    /// `(entity, a, b)` as a Back-end attached to `rule` receives them.
    fn backend_attrs(&self, rule: &str) -> BTreeSet<(String, String, String)> {
        let rule = self.model.rules.iter().find(|r| r.name == rule).unwrap();
        let input = build_least_privilege_input(
            self.store.connection(),
            RuleSubject::Formal(rule),
            &self.env,
            BTreeMap::new(),
        )
        .unwrap();
        let text = |v: &serde_json::Value| v.as_str().unwrap().to_string();
        input
            .entities
            .iter()
            .map(|e| (e.id.clone(), text(&e.attrs["a"]), text(&e.attrs["b"])))
            .collect()
    }

    /// Data-quality groups as `(Type.field, number of entities)`.
    fn dq(&self) -> Vec<(String, usize)> {
        self.proj
            .data_quality_errors
            .iter()
            .map(|g| (format!("{}.{}", g.canonical_type, g.field), g.count))
            .collect()
    }

    fn dq_status(&self, metamodel: &str) -> Option<VerdictStatus> {
        data_quality_verdict_for_rule(
            "r",
            &[metamodel.to_string()],
            &self.proj.data_quality_errors,
        )
        .map(|v| v.status)
    }
}

fn all_pairs() -> Vec<(String, &'static str, &'static str)> {
    let mut out = Vec::new();
    for a in SPELLINGS {
        for b in SPELLINGS {
            out.push((format!("{a}|{b}"), a, b));
        }
    }
    out
}

fn ids_where(
    pairs: &[(String, &'static str, &'static str)],
    pred: impl Fn(&str, &str) -> bool,
) -> BTreeSet<String> {
    pairs
        .iter()
        .filter(|(_, a, b)| pred(a, b))
        .map(|(id, _, _)| id.clone())
        .collect()
}

/// However an entity becomes an `M.Item`, its enum attributes are stored, compared and handed to
/// Back-ends as the bare variant.
#[test]
fn enum_attributes_are_canonical_on_every_typing_route() {
    let pairs = all_pairs();
    for (route, item_type, binder) in [
        ("direct type", "M.Item", ""),
        ("entity binding", "raw.X", "bind items: raw.X as M.Item"),
        ("promoted as destination", "raw.X", OWNS),
        (
            "promoted as source",
            "raw.X",
            "bind relation raw.tags as M.Item.tags",
        ),
        (
            "promoted through a chain",
            "raw.X",
            "bind relation raw.pre as M.Root.pre\nbind relation M.Root.pre as M.Root.owns",
        ),
        (
            "promoted into a subset",
            "raw.X",
            "bind relation raw.hot as M.Root.hot",
        ),
    ] {
        let p = project(item_type, binder, &pairs);
        assert!(p.dq().is_empty(), "{route}");
        for (id, a, b) in &pairs {
            assert_eq!(p.stored(id, "a"), variant(a), "{route}: {id}.a");
            assert_eq!(p.stored(id, "b"), variant(b), "{route}: {id}.b");
        }
        let expected: BTreeSet<(String, String, String)> = pairs
            .iter()
            .map(|(id, a, b)| (id.clone(), variant(a).into(), variant(b).into()))
            .collect();
        assert_eq!(p.backend_attrs("m.ne"), expected, "{route}: back-end input");

        assert_eq!(
            p.findings("m.ne"),
            ids_where(&pairs, |a, b| variant(a) == variant(b)),
            "{route}: `a != b`"
        );
        assert_eq!(
            p.findings("m.eq"),
            ids_where(&pairs, |a, b| variant(a) != variant(b)),
            "{route}: `a == b`"
        );
        assert_eq!(
            p.findings("m.lit"),
            ids_where(&pairs, |a, _| variant(a) == "Pending"),
            "{route}: `a != Status.Pending`"
        );
    }
}

/// One stored value cannot be both the bare variant (enum view) and the exact text (`String`
/// view). When the two differ the entity is a data-quality error in both metamodels; it is never
/// resolved in favour of one view.
#[test]
fn enum_and_string_views_of_one_value_fail_closed_when_they_disagree() {
    let items = [
        ("qualified".to_string(), "Status.Pending", "Pending"),
        ("bare".to_string(), "Pending", "Done"),
    ];
    let both = vec![("M.Item.a".to_string(), 1), ("N.Rec.a".to_string(), 1)];
    for (split, item_type, binder) in [
        (
            "enum bound, String promoted",
            "raw.X",
            format!("bind items: raw.X as M.Item\n{LOGS}"),
        ),
        (
            "String bound, enum promoted",
            "raw.X",
            format!("bind recs: raw.X as N.Rec\n{OWNS}"),
        ),
        ("both promoted", "raw.X", format!("{OWNS}\n{LOGS}")),
        ("String direct, enum promoted", "N.Rec", OWNS.to_string()),
        (
            "String direct, enum bound",
            "N.Rec",
            "bind items: N.Rec as M.Item".to_string(),
        ),
    ] {
        let p = project(item_type, &binder, &items);
        // Only the entity whose spelling the views read differently, and in both of them.
        assert_eq!(p.dq(), both, "{split}");
        for g in &p.proj.data_quality_errors {
            assert!(g.examples[0].contains("'qualified'"), "{split}: {g:?}");
            assert!(g.examples[0].contains("Status.Pending"), "{split}: {g:?}");
        }
        assert_eq!(p.dq_status("M"), Some(VerdictStatus::Error), "{split}");
        assert_eq!(p.dq_status("N"), Some(VerdictStatus::Error), "{split}");
        assert_eq!(p.dq_status("Other"), None, "{split}");
        assert_eq!(p.stored("qualified", "a"), "Status.Pending", "{split}");

        // The bare variant is the same text in both views, so there is nothing to report.
        let p = project(item_type, &binder, &items[1..]);
        assert!(p.dq().is_empty(), "{split}");
        assert_eq!(p.stored("bare", "a"), "Pending", "{split}");
    }
}

/// Controls: what promotion must not change.
#[test]
fn promotion_leaves_string_views_invalid_values_and_excluded_entities_alone() {
    // A field that is only ever a `String` keeps its exact text, enum-looking or not.
    let pairs = all_pairs();
    let p = project("raw.X", LOGS, &pairs);
    assert!(p.dq().is_empty());
    for (id, a, _) in &pairs {
        assert_eq!(p.stored(id, "a"), *a);
    }
    assert_eq!(p.findings("n.eq"), ids_where(&pairs, |a, b| a != b));
    assert_eq!(
        p.findings("n.lit"),
        ids_where(&pairs, |a, _| a == "Status.Pending")
    );

    // An invalid spelling is not rewritten and stays an error of the enum type only.
    let bogus = [("x".to_string(), "Bogus", "Other.Pending")];
    let enum_only = vec![("M.Item.a".to_string(), 1), ("M.Item.b".to_string(), 1)];
    for binder in [OWNS.to_string(), format!("{OWNS}\n{LOGS}")] {
        let p = project("raw.X", &binder, &bogus);
        assert_eq!(p.dq(), enum_only, "{binder}");
        assert_eq!(p.stored("x", "a"), "Bogus", "{binder}");
        assert_eq!(p.stored("x", "b"), "Other.Pending", "{binder}");
    }

    // An excluded entity is not promoted, so its values are not enum values.
    let p = project(
        "raw.X",
        &format!(
            "bind items: raw.X as M.Item\noverride app.items {{\n  exclude where b == \"Done\"\n  because \"b\"\n}}\n{OWNS}"
        ),
        &[
            ("out".to_string(), "Status.Pending", "Done"),
            ("in".to_string(), "Status.Pending", "Pending"),
        ],
    );
    assert!(p.dq().is_empty());
    assert_eq!(p.stored("out", "a"), "Status.Pending");
    assert_eq!(p.stored("in", "a"), "Pending");
    assert_eq!(p.findings("m.ne"), BTreeSet::from(["in".to_string()]));
}

/// Classification and final normalization are separate steps. A binding's filter sees the entity
/// as its own type plus that binding's targets, never the types `bind relation` adds later; the
/// stored value uses all of them.
#[test]
fn binding_filters_do_not_see_types_added_by_promotion() {
    // `M.Tag` declares no `a`, so this filter compares the text the extractor wrote.
    let binder = format!("bind tags: raw.X where a == \"Status.Pending\" as M.Tag\n{OWNS}");
    let p = project(
        "raw.X",
        &binder,
        &[
            ("qualified".to_string(), "Status.Pending", "Done"),
            ("bare".to_string(), "Pending", "Done"),
        ],
    );
    assert!(p.dq().is_empty());
    assert_eq!(
        p.members("M.Tag"),
        BTreeSet::from(["qualified".to_string()])
    );
    assert_eq!(
        p.members("M.Item"),
        BTreeSet::from(["bare".to_string(), "qualified".to_string()])
    );
    for id in ["qualified", "bare"] {
        assert_eq!(p.stored(id, "a"), "Pending", "{id}");
    }
}

/// An edge gives types to its endpoints only when both are allowed. If the other endpoint is
/// excluded the edge is dropped, the entity never becomes an `M.Item`, and its text is untouched.
#[test]
fn dropped_edges_do_not_normalize_their_endpoints() {
    let items = [("x".to_string(), "Status.Pending", "Pending")];
    let tags = "bind relation raw.tags as M.Item.tags";

    let p = project("raw.X", tags, &items);
    assert_eq!(p.members("M.Item"), BTreeSet::from(["x".to_string()]));
    assert_eq!(p.stored("x", "a"), "Pending");

    let excluded = format!(
        "bind tags: raw.Tag as M.Tag\noverride app.tags {{\n  exclude where true\n  because \"t\"\n}}\n{tags}"
    );
    let p = project("raw.X", &excluded, &items);
    assert!(p.dq().is_empty());
    assert!(p.members("M.Item").is_empty());
    assert_eq!(p.stored("x", "a"), "Status.Pending");
}
