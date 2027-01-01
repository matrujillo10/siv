//! Shared semantics matrix (audit §9.5): the same rule semantics evaluated by every engine.
//!
//! `siv` decides the truth of a rule in three places that must agree:
//!
//! * **SMT** (`siv_solver::check_can_exist`, Z3): "can a world containing these facts exist
//!   without violating the rules?" The world is written as a `.siv` `scenario`, with the solver
//!   scope set to the number of instances so no unnamed extra entities exist.
//! * **SQL** (`siv_runner::eval_declarative_rule`): the same facts, as Fact IR JSONL, are projected
//!   into SQLite and the rule is evaluated (PASS/FAIL).
//! * **Rust binder filter** (`siv_runner::eval_attr_filter`, reached through
//!   `project_binder_to_sqlite`): `bind X where <cond> as M.T` and `override ... exclude where
//!   <cond>` decide which raw entities get classified.
//!
//! Every case is driven from `.siv` source text and JSON facts; nothing here builds IR by hand.
//! Each world is rendered twice from one small description (scenario text for SMT, JSONL for SQL
//! and the filter), and `world_renderings_agree` checks the two renderings are the same facts.
//!
//! Two kinds of cases:
//!
//! * [`ScalarCase`]: one condition over the attributes of a single entity, with a table of
//!   samples. Run through SQL, SMT **and** the Rust filter evaluator.
//! * [`WorldCase`]: a rule over a multi-entity world with relations, quantifiers, aggregates,
//!   `reaches`. Run through SQL and SMT; filters cannot express these constructs.
//!
//! ## SMT is existential (open world)
//!
//! `--can-exist` asserts `AllRules and Scenario` (ADR-008): it answers "does a world that
//! *contains* these facts exist?", so extra relation tuples and extra type memberships (a slot
//! holding a `T` may additionally be a `U`) are free. For rules that adding facts can only
//! violate (forall / forbid / `acyclic` / counts that the world already saturates) this equals
//! the exact SQL answer and the case is [`Smt::Exact`]. For rules that adding facts can *repair*
//! (`exists`, positive `reaches`, lower-bound counts) SMT may say "can exist" while SQL says FAIL
//! on the literal fact set; those cases are [`Smt::OpenWorld`] and pin the documented existential
//! answer instead. That is a property of the question being asked, not an encoding bug.
//!
//! ## Known divergences (engines that currently disagree; each is pinned, see `Known`)
//!
//! A case carrying `Known` entries asserts the CURRENT, wrong result of that engine, so it cannot
//! change silently; once the product is fixed the case fails and the entry must be deleted.
//!
//! Fixed (no `Known` entries remain; the cases assert the right value in every engine; D3 below):
//!
//! * D1 `has(x.f) == false` / `== true` in binder filters (cases `has_eq_false`, `has_eq_true`):
//!   boolean expressions are comparison operands in the filter evaluator, as in rules.
//! * D2 enum attribute vs enum attribute with mixed fact spellings (case
//!   `enum_attr_eq_attr_mixed_fact_spellings`): projection stores enum-typed attributes in one
//!   canonical spelling (`TypeEnv::canonical_enum_variant`), for SQL and for filters.
//! * D4 binder filters used to typecheck constructs the evaluator cannot run (`exists`, `count`,
//!   `acyclic`, relation atoms, `in []`) and evaluate them to false; the typechecker now rejects
//!   them (`filters_reject_constructs_the_evaluator_cannot_run`) and the evaluator errors instead
//!   of answering false.
//!
//! ## Integer semantics (D3, resolved)
//!
//! `Int` is a mathematical integer in Z3 but `i64` in the runner. The decided semantics:
//!
//! * Fact values of `Int` attributes are `i64`; anything else is a data-quality `ERROR`
//!   (`projection_rejects_non_i64_int_facts`). Z3 therefore bounds every `Int` attribute symbol to
//!   `[i64::MIN, i64::MAX]` (no world the runner can never see).
//! * The runner evaluates arithmetic (`+`, `-`, scalar `*`, `sum`) exactly over `i64`. When a required
//!   result remains outside that range, the SQL back-end answers `ERROR` (`ErrorKind::IntegerOverflow`)
//!   and a binder filter fails the entity with a data-quality `ERROR`; neither ever yields a
//!   REAL-coerced comparison, a panic or a wrap.
//! * Z3 keeps intermediate arithmetic unbounded, so for the same world it answers with the
//!   mathematical truth. That is the one intentional difference: the runner errs on the side of
//!   `ERROR`, never a wrong PASS/FAIL. Cases express it with [`Sample::overflows`] /
//!   [`WorldCase::overflows`]: the engine's expected outcome is an error
//!   while `expect` stays the mathematical truth that SMT (and the exact-at-the-bound samples) assert.
//!
//! ## Defined by the spec
//!
//! * `sum`/`min`/`max` over an empty set (and `min`/`max` over a set whose attribute is absent
//!   everywhere) are `0` in every engine. This is normative: `docs/spec/siv-language.md` (section
//!   "Aggregates", §4 item 17) defines it, and the cases `*_of_nothing_*` and
//!   `aggregates_over_all_absent_optional_are_zero` pin it.
//!
//! ## Other notes
//!
//! * `-9223372036854775808` cannot be written as a literal (the lexer rejects it), so `i64::MIN`
//!   is only reachable as `i64::MIN + 1` in this table.
//! * The surface `implies` operator is not in every tree. Cases that need it always run in their
//!   `not`/`or` desugared form (`[desugared]` in the labels); the `implies` form itself runs once
//!   the parser accepts it (`implies_supported`) and is reported as pending until then. Filters
//!   have no `implies`, which is why those cases do not run the filter arm in the `implies` form.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use std::path::Path;
use std::process::Command;

use siv_ir::ast::Declaration;
use siv_ir::ir::ResolvedBinder;
use siv_ir::verdict::VerdictStatus;
use siv_lang::{TypeEnv, parse_file, typecheck_files};
use siv_pkg::flatten_binder;
use siv_runner::{eval_declarative_rule, project_binder_to_sqlite};
use siv_solver::{MergedModel, SolverConfig, check_can_exist, merge_l0_package};
use siv_store::{FactStore, ingest_jsonl, parse_jsonl};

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

// ---------------------------------------------------------------------------------------------
// Shared metamodel
// ---------------------------------------------------------------------------------------------

/// One metamodel serves every case. `T` has only optional fields (so a sample may omit any of
/// them), `U` only required ones, `Node` + subsets drive the graph cases.
const MM: &str = r#"
metamodel M {
  enum Status { Active, Pending, Closed }
  entity T {
    f?: Int
    g?: Int
    s?: String
    s2?: String
    e?: Status
    e2?: Status
    b?: Bool
  }
  entity U {
    n: Int
    name: String
    status: Status
  }
  entity Node { name: String }
  subset Pub of Node
  subset Auth of Node
  subset Secret of Node
  relation T.link(T)
  relation T.owns(U)
  relation Node.calls(Node)
}
"#;

// ---------------------------------------------------------------------------------------------
// World description, rendered as scenario text (SMT) and Fact IR JSONL (SQL / filter)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum V {
    Int(i64),
    Str(&'static str),
    Bool(bool),
    /// Enum variant, written as in rules (`Status.Active`); the JSON fact carries the bare variant.
    Enum(&'static str),
    /// Enum variant whose JSON fact keeps the qualified spelling (`"Status.Active"`), which the
    /// projector also accepts as valid. Scenario text is identical to [`V::Enum`].
    EnumQualified(&'static str),
    /// Explicit JSON `null`; the scenario simply omits the (optional) field.
    Null,
}

impl V {
    fn siv(self) -> Option<String> {
        match self {
            V::Int(n) => Some(n.to_string()),
            V::Str(s) => Some(format!(
                "\"{}\"",
                s.replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n")
                    .replace('\t', "\\t")
            )),
            V::Bool(b) => Some(b.to_string()),
            V::Enum(q) | V::EnumQualified(q) => Some(q.to_string()),
            V::Null => None,
        }
    }

    fn json(self) -> serde_json::Value {
        match self {
            V::Int(n) => serde_json::json!(n),
            V::Str(s) => serde_json::json!(s),
            V::Bool(b) => serde_json::json!(b),
            V::Enum(q) => serde_json::json!(q.rsplit('.').next().unwrap()),
            V::EnumQualified(q) => serde_json::json!(q),
            V::Null => serde_json::Value::Null,
        }
    }
}

type Attrs<'a> = &'a [(&'static str, V)];

#[derive(Clone, Debug)]
enum Item {
    Ent {
        ty: &'static str,
        id: &'static str,
        attrs: Vec<(&'static str, V)>,
    },
    Rel {
        /// Entity that declares the relation (fact name is `M.<decl>.<name>`).
        decl: &'static str,
        name: &'static str,
        from: &'static str,
        to: &'static str,
    },
}

fn ent(ty: &'static str, id: &'static str, attrs: Attrs) -> Item {
    Item::Ent {
        ty,
        id,
        attrs: attrs.to_vec(),
    }
}

fn rel(decl: &'static str, name: &'static str, from: &'static str, to: &'static str) -> Item {
    Item::Rel {
        decl,
        name,
        from,
        to,
    }
}

/// `Node`-family instance whose `name` equals its id.
fn node(ty: &'static str, id: &'static str) -> Item {
    Item::Ent {
        ty,
        id,
        attrs: vec![("name", V::Str(id))],
    }
}

fn instance_count(world: &[Item]) -> usize {
    world
        .iter()
        .filter(|i| matches!(i, Item::Ent { .. }))
        .count()
}

fn scenario_text(world: &[Item], expect_pass: bool) -> String {
    let mut out = format!(
        "scenario w on M expect {} {{\n",
        if expect_pass { "pass" } else { "fail" }
    );
    for item in world {
        if let Item::Ent { ty, id, attrs } = item {
            let fields: Vec<String> = attrs
                .iter()
                .filter_map(|(k, v)| v.siv().map(|lit| format!("{k}: {lit}")))
                .collect();
            out.push_str(&format!("  {ty} {id} {{ {} }}\n", fields.join(", ")));
        }
    }
    for item in world {
        if let Item::Rel { name, from, to, .. } = item {
            out.push_str(&format!("  {from}.{name}({to})\n"));
        }
    }
    out.push_str("}\n");
    out
}

/// Fact IR JSONL for the world. `type_prefix` is the fact type namespace of the entities:
/// `M` for already-classified facts, `raw` for facts that only a binder can classify.
/// `canonical_enums` rewrites [`V::EnumQualified`] to the bare spelling the scenario lowering emits.
fn facts_jsonl(world: &[Item], type_prefix: &str, canonical_enums: bool) -> String {
    let mut out = String::new();
    for item in world {
        match item {
            Item::Ent { ty, id, attrs } => {
                let attrs: serde_json::Map<String, serde_json::Value> = attrs
                    .iter()
                    .map(|(k, v)| {
                        let v = match v {
                            V::EnumQualified(q) if canonical_enums => V::Enum(q),
                            other => *other,
                        };
                        ((*k).to_string(), v.json())
                    })
                    .collect();
                out.push_str(
                    &serde_json::json!({
                        "kind": "entity",
                        "id": id,
                        "type": format!("{type_prefix}.{ty}"),
                        "attrs": attrs,
                        "source_file": "matrix",
                        "line": 1,
                    })
                    .to_string(),
                );
            }
            Item::Rel {
                decl,
                name,
                from,
                to,
            } => {
                out.push_str(
                    &serde_json::json!({
                        "kind": "relation",
                        "name": format!("{type_prefix}.{decl}.{name}"),
                        "from": from,
                        "to": to,
                        "source_file": "matrix",
                        "line": 1,
                    })
                    .to_string(),
                );
            }
        }
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Engines
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Engine {
    Sql,
    Smt,
    Filter,
}

/// A pinned, currently wrong result: `engine` returns `actual` although the correct value is the
/// case's `expect`. See the module docs.
#[derive(Clone, Copy, Debug)]
struct Known {
    engine: Engine,
    actual: bool,
    issue: &'static str,
}

struct Compiled {
    env: TypeEnv,
    merged: MergedModel,
}

fn compile_rule(invariant: &str) -> Compiled {
    compile_with_predicates("", invariant)
}

fn compile_with_predicates(predicates: &str, invariant: &str) -> Compiled {
    let src = format!(
        "{MM}\n{predicates}\nrule m.r on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{ {invariant} }}\n}}\n"
    );
    let file = parse_file("case.siv", &src)
        .unwrap_or_else(|e| panic!("parse failed for invariant `{invariant}`: {e}"));
    let env = typecheck_files(std::slice::from_ref(&file))
        .unwrap_or_else(|e| panic!("typecheck failed for invariant `{invariant}`: {e}"));
    let merged = merge_l0_package(&env, &[file])
        .unwrap_or_else(|e| panic!("merge failed for invariant `{invariant}`: {e}"));
    Compiled { env, merged }
}

fn can_parse_rule(invariant: &str) -> bool {
    let src = format!(
        "{MM}\nrule m.r on M {{\n  summary \"s\"\n  docs \"d\"\n  invariant {{ {invariant} }}\n}}\n"
    );
    parse_file("probe.siv", &src).is_ok()
}

/// Resolves a binder declaration through the production flattening path.
fn resolve_binder(binder_src: &str) -> (ResolvedBinder, siv_ir::ast::SivFile) {
    let file = parse_file("binder.siv", binder_src)
        .unwrap_or_else(|e| panic!("binder parse failed: {e}\n{binder_src}"));
    let decl = file
        .declarations
        .iter()
        .find_map(|d| match d {
            Declaration::Binder(b) => Some(b.clone()),
            _ => None,
        })
        .expect("binder declaration");
    let (resolved, _) = flatten_binder(
        Path::new("."),
        Path::new("siv/binder.siv"),
        &decl,
        &BTreeMap::new(),
    )
    .unwrap_or_else(|e| panic!("binder flatten failed: {e}\n{binder_src}"));
    (resolved, file)
}

fn load_facts(jsonl: &str) -> FactStore {
    let mut store = FactStore::open_in_memory().unwrap();
    ingest_jsonl(&mut store, Cursor::new(jsonl), "matrix", "facts.jsonl").unwrap();
    store
}

/// SQL engine: project the facts, evaluate the rule declaratively, PASS == no violation.
/// Returns the error text when evaluation itself fails or the verdict is `ERROR`.
fn try_sql(c: &Compiled, jsonl: &str) -> Result<bool, String> {
    let mut store = load_facts(jsonl);
    let (binder, _) = resolve_binder("binder none { }");
    let proj = project_binder_to_sqlite(&mut store, &c.env, &binder).unwrap();
    assert!(
        proj.data_quality_errors.is_empty(),
        "world must be well-typed data: {:?}",
        proj.data_quality_errors
    );
    let rule = &c.merged.rules[0];
    let verdict = eval_declarative_rule(store.connection(), &c.merged, rule, "s")
        .map_err(|e| e.to_string())?;
    if verdict.status != VerdictStatus::Error {
        let retry = siv_runner::declarative::eval_deferred_for_test(
            store.connection(),
            &c.merged,
            rule,
            "s",
        )
        .expect("the deferred plan must decide every conclusive matrix case");
        assert_eq!(
            verdict, retry,
            "SQL plan disagreement: {:?} on {jsonl}",
            rule.formula
        );
    }
    match verdict.status {
        VerdictStatus::Error => Err(verdict
            .error
            .map(|d| format!("{:?}: {}", d.kind, d.stderr_excerpt))
            .unwrap_or_else(|| "ERROR verdict".to_string())),
        status => Ok(status == VerdictStatus::Pass),
    }
}

/// SMT engine: "can a world with exactly these instances exist under the rule?". The solver scope
/// equals the number of instances so no unnamed extra slots exist.
fn run_smt(c: &Compiled, world: &[Item], expect_pass: bool) -> bool {
    let text = scenario_text(world, expect_pass);
    let file = parse_file("scenario.siv", &text)
        .unwrap_or_else(|e| panic!("scenario parse failed: {e}\n{text}"));
    let Declaration::Scenario(sc) = &file.declarations[0] else {
        panic!("expected scenario in\n{text}");
    };
    let cfg = SolverConfig {
        scope: instance_count(world).max(1),
        ..Default::default()
    };
    let res = check_can_exist(&c.merged, sc, &cfg)
        .unwrap_or_else(|e| panic!("check_can_exist failed: {e}\n{text}"));
    assert!(!res.inconclusive, "solver returned unknown for\n{text}");
    res.can_exist
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilterForm {
    /// `bind sel: raw.T where <cond> as M.T`: classified iff `<cond>`.
    BindWhere,
    /// `bind sel: raw.T as M.T` + `override b.sel { exclude where <cond> ... }`: classified iff
    /// NOT `<cond>`.
    OverrideExclude,
}

/// Rust filter engine: ids of the raw `T` entities that the binder classified into `M.T`.
fn run_filter(form: FilterForm, cond: &str, world: &[Item]) -> BTreeSet<String> {
    try_filter(form, cond, world).unwrap_or_else(|e| panic!("filter evaluation failed: {e}"))
}

/// Like [`run_filter`], but a filter that cannot be decided (data-quality `ERROR`, e.g. `i64`
/// overflow) is returned as `Err(summary)`.
fn try_filter(form: FilterForm, cond: &str, world: &[Item]) -> Result<BTreeSet<String>, String> {
    let binder_body = match form {
        FilterForm::BindWhere => format!("bind sel: raw.T where {cond} as M.T"),
        FilterForm::OverrideExclude => format!(
            "bind sel: raw.T as M.T\n  override b.sel {{\n    exclude where {cond}\n    because \"matrix\"\n  }}"
        ),
    };
    let binder_src = format!("{MM}\nbinder b {{\n  {binder_body}\n}}\n");
    let (binder, file) = resolve_binder(&binder_src);
    let env = typecheck_files(std::slice::from_ref(&file))
        .unwrap_or_else(|e| panic!("binder typecheck failed for `{cond}`: {e}"));
    let mut store = load_facts(&facts_jsonl(world, "raw", false));
    let proj = project_binder_to_sqlite(&mut store, &env, &binder).unwrap();
    if !proj.data_quality_errors.is_empty() {
        return Err(proj.format_data_quality_summary());
    }
    let mut stmt = store
        .connection()
        .prepare("SELECT entity_id FROM mm_members WHERE canonical_type = 'M.T'")
        .unwrap();
    Ok(stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect())
}

// ---------------------------------------------------------------------------------------------
// Verdict bookkeeping
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Failures(Vec<String>);

impl Failures {
    fn judge(&mut self, label: &str, engine: Engine, actual: bool, expect: bool, known: &[Known]) {
        match known.iter().find(|k| k.engine == engine) {
            Some(k) => {
                if k.actual == expect {
                    self.0.push(format!(
                        "{label}: [{engine:?}] misdefined Known entry (`{}`): actual == expected",
                        k.issue
                    ));
                } else if actual != k.actual {
                    self.0.push(format!(
                        "{label}: [{engine:?}] pinned divergence changed: got {actual}, pinned {} (expected-correct {expect}); issue: {}. If the product was fixed, delete the Known entry.",
                        k.actual, k.issue
                    ));
                }
            }
            None => {
                if actual != expect {
                    self.0.push(format!(
                        "{label}: [{engine:?}] got {actual}, expected {expect}"
                    ));
                }
            }
        }
    }

    /// Like [`Failures::judge`] for an engine whose outcome may be an error. `want_error` is the
    /// substring the error must contain when this engine is expected to fail (`None`: it must
    /// answer with `expect`).
    fn judge_outcome(
        &mut self,
        label: &str,
        engine: Engine,
        outcome: Result<bool, String>,
        expect: bool,
        want_error: Option<&str>,
        known: &[Known],
    ) {
        match (outcome, want_error) {
            (Ok(v), None) => self.judge(label, engine, v, expect, known),
            (Err(e), None) => self
                .0
                .push(format!("{label}: [{engine:?}] unexpected error: {e}")),
            (Err(e), Some(needle)) => {
                if !e.contains(needle) {
                    self.0.push(format!(
                        "{label}: [{engine:?}] expected an error containing `{needle}`, got: {e}"
                    ));
                }
            }
            (Ok(v), Some(needle)) => self.0.push(format!(
                "{label}: [{engine:?}] expected an error containing `{needle}`, got the value {v}"
            )),
        }
    }

    fn finish(self) {
        assert!(
            self.0.is_empty(),
            "semantics matrix mismatches:\n{}",
            self.0.join("\n")
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Scalar cases: one condition, one entity, table of samples (SQL + SMT + Rust filter)
// ---------------------------------------------------------------------------------------------

struct Sample {
    label: &'static str,
    attrs: Vec<(&'static str, V)>,
    /// Mathematical truth of the condition on these attributes (what SMT answers).
    expect: bool,
    known: Vec<Known>,
    /// The SQL back-end must answer `ERROR` containing this text (exact `i64` arithmetic overflowed).
    sql_error: Option<&'static str>,
    /// The binder filter must fail the entity (data-quality `ERROR`) with this text.
    filter_error: Option<&'static str>,
}

fn smp(label: &'static str, attrs: Attrs, expect: bool) -> Sample {
    Sample {
        label,
        attrs: attrs.to_vec(),
        expect,
        known: Vec::new(),
        sql_error: None,
        filter_error: None,
    }
}

const OVERFLOW: &str = "integer overflow";

impl Sample {
    /// SQL and the binder filter both fail with an `i64` overflow error, while `expect` stays the
    /// mathematical truth (SMT keeps unbounded intermediates).
    fn overflows(mut self) -> Self {
        self.sql_error = Some(OVERFLOW);
        self.filter_error = Some(OVERFLOW);
        self
    }

    // No divergence is pinned today; kept so the next one found is pinned, not skipped.
    #[allow(dead_code)]
    fn known(mut self, engine: Engine, actual: bool, issue: &'static str) -> Self {
        self.known.push(Known {
            engine,
            actual,
            issue,
        });
        self
    }
}

struct ScalarCase {
    name: &'static str,
    /// Condition text; `{t}` stands for `t.` in rules and for nothing in binder filters
    /// (filters name attributes bare: `schema == "public"`).
    cond: &'static str,
    samples: Vec<Sample>,
    /// `Some(reason)` when the binder filter evaluator cannot express the condition.
    filter_na: Option<&'static str>,
    /// Needs the surface `implies` operator (not in every tree; see `implies_supported`).
    needs_implies: bool,
    /// For `implies` cases: the same condition written with `not`/`or` only. It always runs, in
    /// every engine, so the expectations are verified even before the operator exists.
    desugared: Option<&'static str>,
}

fn scalar(name: &'static str, cond: &'static str, samples: Vec<Sample>) -> ScalarCase {
    ScalarCase {
        name,
        cond,
        samples,
        filter_na: None,
        needs_implies: false,
        desugared: None,
    }
}

impl ScalarCase {
    fn filter_na(mut self, why: &'static str) -> Self {
        self.filter_na = Some(why);
        self
    }
    fn implies(mut self, desugared: &'static str) -> Self {
        self.needs_implies = true;
        self.desugared = Some(desugared);
        self
    }
}

use V::{Bool, Enum, EnumQualified, Int, Null, Str};

fn scalar_cases() -> Vec<ScalarCase> {
    const ABSENT: Attrs<'static> = &[];
    vec![
        // --- missing optional attribute in a comparison (bivalued semantics, spec §4.8) -------
        scalar(
            "eq_over_optional",
            "has(t.f) and {t}f == 1",
            vec![
                smp("present-equal", &[("f", Int(1))], true),
                smp("present-other", &[("f", Int(2))], false),
                smp("absent", ABSENT, false),
                smp("explicit-null", &[("f", Null)], false),
            ],
        ),
        scalar(
            "ne_over_optional_means_has_and_ne",
            "has(t.f) and {t}f != 1",
            vec![
                smp("present-other", &[("f", Int(2))], true),
                smp("present-equal", &[("f", Int(1))], false),
                smp("absent", ABSENT, false),
                smp("explicit-null", &[("f", Null)], false),
            ],
        ),
        scalar(
            "not_eq_over_optional",
            "not (has(t.f) and {t}f == 1)",
            vec![
                smp("absent", ABSENT, true),
                smp("present-other", &[("f", Int(2))], true),
                smp("present-equal", &[("f", Int(1))], false),
            ],
        ),
        scalar(
            "not_ne_over_optional",
            "not (has(t.f) and {t}f != 1)",
            vec![
                smp("absent", ABSENT, true),
                smp("present-equal", &[("f", Int(1))], true),
                smp("present-other", &[("f", Int(2))], false),
            ],
        ),
        scalar(
            "has_optional",
            "has(t.f)",
            vec![
                smp("present", &[("f", Int(7))], true),
                smp("absent", ABSENT, false),
                smp("explicit-null", &[("f", Null)], false),
            ],
        ),
        scalar(
            "not_has_optional",
            "not has(t.f)",
            vec![
                smp("present", &[("f", Int(7))], false),
                smp("absent", ABSENT, true),
                smp("explicit-null", &[("f", Null)], true),
            ],
        ),
        scalar(
            "has_eq_false",
            "has(t.f) == false",
            vec![
                smp("present", &[("f", Int(7))], false),
                smp("absent", ABSENT, true),
                smp("explicit-null", &[("f", Null)], true),
            ],
        ),
        scalar(
            "has_eq_true",
            "has(t.f) == true",
            vec![
                smp("present", &[("f", Int(7))], true),
                smp("absent", ABSENT, false),
                smp("explicit-null", &[("f", Null)], false),
            ],
        ),
        scalar(
            "ordering_over_absent_is_false",
            "has(t.f) and {t}f > 0",
            vec![
                smp("positive", &[("f", Int(1))], true),
                smp("zero", &[("f", Int(0))], false),
                smp("negative", &[("f", Int(-1))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "ge_zero_boundary",
            "has(t.f) and {t}f >= 0",
            vec![
                smp("zero", &[("f", Int(0))], true),
                smp("negative", &[("f", Int(-1))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "lt_zero_boundary",
            "has(t.f) and {t}f < 0",
            vec![
                smp("negative", &[("f", Int(-1))], true),
                smp("zero", &[("f", Int(0))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "le_zero_boundary",
            "has(t.f) and {t}f <= 0",
            vec![
                smp("zero", &[("f", Int(0))], true),
                smp("positive", &[("f", Int(1))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "not_gt_over_absent_is_true",
            "not (has(t.f) and {t}f > 0)",
            vec![
                smp("absent", ABSENT, true),
                smp("zero", &[("f", Int(0))], true),
                smp("positive", &[("f", Int(1))], false),
            ],
        ),
        scalar(
            "or_with_absent_side",
            "(has(t.f) and {t}f == 1) or (has(t.g) and {t}g == 2)",
            vec![
                smp("left-only", &[("f", Int(1))], true),
                smp("right-only", &[("g", Int(2))], true),
                smp("both-absent", ABSENT, false),
                smp("both-present-wrong", &[("f", Int(3)), ("g", Int(3))], false),
            ],
        ),
        scalar(
            "and_with_absent_side",
            "(has(t.f) and {t}f == 1) and (has(t.g) and {t}g == 2)",
            vec![
                smp("both", &[("f", Int(1)), ("g", Int(2))], true),
                smp("left-only", &[("f", Int(1))], false),
                smp("both-absent", ABSENT, false),
            ],
        ),
        scalar(
            "has_guard_then_ne",
            "has(t.f) and {t}f != 1",
            vec![
                smp("present-other", &[("f", Int(2))], true),
                smp("present-equal", &[("f", Int(1))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "not_has_or_positive",
            "not has(t.f) or (has(t.f) and {t}f > 0)",
            vec![
                smp("absent", ABSENT, true),
                smp("positive", &[("f", Int(1))], true),
                smp("negative", &[("f", Int(-1))], false),
            ],
        ),
        scalar(
            "attr_eq_attr",
            "has(t.f) and has(t.g) and {t}f == {t}g",
            vec![
                smp("equal", &[("f", Int(4)), ("g", Int(4))], true),
                smp("different", &[("f", Int(4)), ("g", Int(5))], false),
                smp("one-absent", &[("f", Int(4))], false),
                smp("both-absent", ABSENT, false),
            ],
        ),
        scalar(
            "attr_ne_attr",
            "has(t.f) and has(t.g) and {t}f != {t}g",
            vec![
                smp("different", &[("f", Int(4)), ("g", Int(5))], true),
                smp("equal", &[("f", Int(4)), ("g", Int(4))], false),
                smp("one-absent", &[("f", Int(4))], false),
                smp("both-absent", ABSENT, false),
            ],
        ),
        scalar(
            "not_attr_eq_attr_both_absent",
            "not (has(t.f) and has(t.g) and {t}f == {t}g)",
            vec![
                smp("both-absent", ABSENT, true),
                smp("equal", &[("f", Int(4)), ("g", Int(4))], false),
                smp("different", &[("f", Int(4)), ("g", Int(5))], true),
            ],
        ),
        scalar(
            "attr_lt_attr",
            "has(t.f) and has(t.g) and {t}f < {t}g",
            vec![
                smp("less", &[("f", Int(-3)), ("g", Int(2))], true),
                smp("equal", &[("f", Int(2)), ("g", Int(2))], false),
                smp("one-absent", &[("g", Int(2))], false),
            ],
        ),
        // --- Int: negatives, zero, arithmetic and scaling --------------------------------------
        scalar(
            "eq_negative_literal",
            "has(t.f) and {t}f == -5",
            vec![
                smp("minus-five", &[("f", Int(-5))], true),
                smp("plus-five", &[("f", Int(5))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "eq_zero",
            "has(t.f) and {t}f == 0",
            vec![
                smp("zero", &[("f", Int(0))], true),
                smp("one", &[("f", Int(1))], false),
                smp("absent-is-not-zero", ABSENT, false),
            ],
        ),
        scalar(
            "lt_negative_literal",
            "has(t.f) and {t}f < -1",
            vec![
                smp("minus-two", &[("f", Int(-2))], true),
                smp("minus-one", &[("f", Int(-1))], false),
                smp("zero", &[("f", Int(0))], false),
            ],
        ),
        scalar(
            "add_to_zero",
            "has(t.f) and {t}f + 1 == 0",
            vec![
                smp("minus-one", &[("f", Int(-1))], true),
                smp("zero", &[("f", Int(0))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "sub_two_optionals",
            "has(t.f) and has(t.g) and {t}f - {t}g > 0",
            vec![
                smp("positive-diff", &[("f", Int(3)), ("g", Int(1))], true),
                smp("negative-diff", &[("f", Int(1)), ("g", Int(3))], false),
                smp("zero-diff", &[("f", Int(2)), ("g", Int(2))], false),
                smp("rhs-absent", &[("f", Int(1))], false),
            ],
        ),
        scalar(
            "scale",
            "has(t.f) and 2 * {t}f == 10",
            vec![
                smp("five", &[("f", Int(5))], true),
                smp("four", &[("f", Int(4))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "scale_then_offset_negative_result",
            "has(t.f) and 2 * {t}f - 3 == -1",
            vec![
                smp("one", &[("f", Int(1))], true),
                smp("two", &[("f", Int(2))], false),
            ],
        ),
        scalar(
            "not_arith_over_absent",
            "not (has(t.f) and {t}f + 1 == 1)",
            vec![
                smp("absent", ABSENT, true),
                smp("zero", &[("f", Int(0))], false),
                smp("one", &[("f", Int(1))], true),
            ],
        ),
        // --- chained comparisons ---------------------------------------------------------------
        scalar(
            "chain_open_interval",
            "has(t.f) and 0 < {t}f < 10",
            vec![
                smp("inside", &[("f", Int(5))], true),
                smp("low-edge", &[("f", Int(0))], false),
                smp("high-edge", &[("f", Int(10))], false),
                smp("below", &[("f", Int(-1))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "chain_closed_interval",
            "has(t.f) and 0 <= {t}f <= 10",
            vec![
                smp("low-edge", &[("f", Int(0))], true),
                smp("high-edge", &[("f", Int(10))], true),
                smp("above", &[("f", Int(11))], false),
                smp("negative", &[("f", Int(-1))], false),
            ],
        ),
        scalar(
            "not_chain_over_absent",
            "not (has(t.f) and 0 < {t}f < 10)",
            vec![
                smp("absent", ABSENT, true),
                smp("inside", &[("f", Int(5))], false),
                smp("edge", &[("f", Int(0))], true),
            ],
        ),
        scalar(
            "chain_mixed_operators",
            "has(t.f) and has(t.g) and 0 < {t}f == {t}g",
            vec![
                smp("both-equal-positive", &[("f", Int(2)), ("g", Int(2))], true),
                smp("g-absent", &[("f", Int(2))], false),
                smp("equal-zero", &[("f", Int(0)), ("g", Int(0))], false),
            ],
        ),
        // --- `in` ------------------------------------------------------------------------------
        scalar(
            "in_int_list",
            "has(t.f) and {t}f in [1, 2, 3]",
            vec![
                smp("member", &[("f", Int(2))], true),
                smp("non-member", &[("f", Int(5))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "in_negative_int_list",
            "has(t.f) and {t}f in [-1, 0]",
            vec![
                smp("minus-one", &[("f", Int(-1))], true),
                smp("zero", &[("f", Int(0))], true),
                smp("one", &[("f", Int(1))], false),
            ],
        ),
        scalar(
            "not_in_list_over_absent",
            "not (has(t.f) and {t}f in [1, 2])",
            vec![
                smp("absent", ABSENT, true),
                smp("member", &[("f", Int(1))], false),
                smp("non-member", &[("f", Int(9))], true),
            ],
        ),
        // --- strings -----------------------------------------------------------------------------
        scalar(
            "text_exact_ends",
            r#"has(t.s) and starts_with({t}s, "é") and ends_with({t}s, "_%")"#,
            vec![
                smp("both", &[("s", Str("é🙂_%"))], true),
                smp("no normalization", &[("s", Str("e\u{301}_%"))], false),
                smp("literal-wildcards", &[("s", Str("éxy"))], false),
                smp("wrong-case", &[("s", Str("É_%"))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "text_excludes",
            r#"has(t.s) and not contains({t}s, "a'b")"#,
            vec![
                smp("middle", &[("s", Str("xa'by"))], false),
                smp("end", &[("s", Str("xa'b"))], false),
                smp("empty", &[("s", Str(""))], true),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "text_empty_pattern",
            r#"has(t.s) and ends_with({t}s, "") and starts_with({t}s, "") and contains({t}s, "")"#,
            vec![
                smp("present", &[("s", Str("value"))], true),
                smp("empty", &[("s", Str(""))], true),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "string_with_dots_eq",
            r#"has(t.s) and {t}s == "db.internal""#,
            vec![
                smp("same", &[("s", Str("db.internal"))], true),
                smp("sibling-host", &[("s", Str("api.internal"))], false),
                smp("prefix", &[("s", Str("db"))], false),
                smp("dot-replaced", &[("s", Str("db_internal"))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "string_with_dots_ne",
            r#"has(t.s) and {t}s != "db.internal""#,
            vec![
                smp("sibling-host", &[("s", Str("api.internal"))], true),
                smp("same", &[("s", Str("db.internal"))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "string_in_dotted_list",
            r#"has(t.s) and {t}s in ["db.internal", "api.internal"]"#,
            vec![
                smp("first", &[("s", Str("db.internal"))], true),
                smp("second", &[("s", Str("api.internal"))], true),
                smp("other", &[("s", Str("web.internal"))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "empty_string_eq",
            r#"has(t.s) and {t}s == """#,
            vec![
                smp("empty", &[("s", Str(""))], true),
                smp("non-empty", &[("s", Str("x"))], false),
                smp("absent-is-not-empty", ABSENT, false),
            ],
        ),
        scalar(
            "empty_string_ne",
            r#"has(t.s) and {t}s != """#,
            vec![
                smp("non-empty", &[("s", Str("x"))], true),
                smp("empty", &[("s", Str(""))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "empty_string_is_present",
            "has(t.s)",
            vec![
                smp("empty-is-present", &[("s", Str(""))], true),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "string_with_double_quotes",
            r#"has(t.s) and {t}s == "say \"hi\"""#,
            vec![
                smp("quoted", &[("s", Str("say \"hi\""))], true),
                smp("unquoted", &[("s", Str("say hi"))], false),
            ],
        ),
        scalar(
            "string_with_apostrophe",
            r#"has(t.s) and {t}s == "it's""#,
            vec![
                smp("apostrophe", &[("s", Str("it's"))], true),
                smp("none", &[("s", Str("its"))], false),
            ],
        ),
        scalar(
            "string_looking_like_sql_injection",
            r#"has(t.s) and {t}s == "x' OR '1'='1""#,
            vec![
                smp("literal", &[("s", Str("x' OR '1'='1"))], true),
                smp("plain", &[("s", Str("x"))], false),
            ],
        ),
        scalar(
            "string_with_backslash",
            r#"has(t.s) and {t}s == "a\\b""#,
            vec![
                smp("backslash", &[("s", Str("a\\b"))], true),
                smp("none", &[("s", Str("ab"))], false),
            ],
        ),
        scalar(
            "string_is_case_sensitive",
            r#"has(t.s) and {t}s == "DB""#,
            vec![
                smp("upper", &[("s", Str("DB"))], true),
                smp("lower", &[("s", Str("db"))], false),
            ],
        ),
        scalar(
            "string_unicode",
            r#"has(t.s) and {t}s == "café""#,
            vec![
                smp("accented", &[("s", Str("café"))], true),
                smp("ascii-folded", &[("s", Str("cafe"))], false),
            ],
        ),
        scalar(
            "string_qualified_enum_lookalike",
            r#"has(t.s) and {t}s == "Status.Active""#,
            vec![
                smp("lookalike", &[("s", Str("Status.Active"))], true),
                smp("variant-only", &[("s", Str("Active"))], false),
            ],
        ),
        // --- enums -------------------------------------------------------------------------------
        scalar(
            "enum_attr_eq_literal",
            "has(t.e) and {t}e == Status.Active",
            vec![
                smp("active", &[("e", Enum("Status.Active"))], true),
                smp("pending", &[("e", Enum("Status.Pending"))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "enum_literal_eq_attr",
            "has(t.e) and Status.Active == {t}e",
            vec![
                smp("active", &[("e", Enum("Status.Active"))], true),
                smp("pending", &[("e", Enum("Status.Pending"))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "enum_attr_ne_literal",
            "has(t.e) and {t}e != Status.Active",
            vec![
                smp("pending", &[("e", Enum("Status.Pending"))], true),
                smp("active", &[("e", Enum("Status.Active"))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "enum_literal_ne_attr",
            "has(t.e) and Status.Active != {t}e",
            vec![
                smp("pending", &[("e", Enum("Status.Pending"))], true),
                smp("active", &[("e", Enum("Status.Active"))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "not_enum_eq_over_absent",
            "not (has(t.e) and {t}e == Status.Active)",
            vec![
                smp("absent", ABSENT, true),
                smp("pending", &[("e", Enum("Status.Pending"))], true),
                smp("active", &[("e", Enum("Status.Active"))], false),
            ],
        ),
        scalar(
            "enum_in_list",
            "has(t.e) and {t}e in [Status.Active, Status.Pending]",
            vec![
                smp("active", &[("e", Enum("Status.Active"))], true),
                smp("pending", &[("e", Enum("Status.Pending"))], true),
                smp("closed", &[("e", Enum("Status.Closed"))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "not_enum_in_list_over_absent",
            "not (has(t.e) and {t}e in [Status.Active, Status.Pending])",
            vec![
                smp("absent", ABSENT, true),
                smp("closed", &[("e", Enum("Status.Closed"))], true),
                smp("active", &[("e", Enum("Status.Active"))], false),
            ],
        ),
        scalar(
            "enum_attr_eq_enum_attr",
            "has(t.e) and has(t.e2) and {t}e == {t}e2",
            vec![
                smp(
                    "same",
                    &[("e", Enum("Status.Active")), ("e2", Enum("Status.Active"))],
                    true,
                ),
                smp(
                    "different",
                    &[("e", Enum("Status.Active")), ("e2", Enum("Status.Closed"))],
                    false,
                ),
                smp("one-absent", &[("e", Enum("Status.Active"))], false),
                smp("both-absent", ABSENT, false),
            ],
        ),
        scalar(
            "enum_attr_ne_enum_attr",
            "has(t.e) and has(t.e2) and {t}e != {t}e2",
            vec![
                smp(
                    "different",
                    &[("e", Enum("Status.Active")), ("e2", Enum("Status.Closed"))],
                    true,
                ),
                smp(
                    "same",
                    &[("e", Enum("Status.Active")), ("e2", Enum("Status.Active"))],
                    false,
                ),
                smp("one-absent", &[("e2", Enum("Status.Active"))], false),
            ],
        ),
        scalar(
            "enum_fully_qualified_literal",
            "has(t.e) and {t}e == M.Status.Active",
            vec![
                smp("active", &[("e", Enum("Status.Active"))], true),
                smp("pending", &[("e", Enum("Status.Pending"))], false),
            ],
        ),
        scalar(
            "enum_qualified_fact_spelling_vs_literal",
            "has(t.e) and {t}e == Status.Active",
            vec![
                smp(
                    "qualified-json",
                    &[("e", EnumQualified("Status.Active"))],
                    true,
                ),
                smp(
                    "qualified-json-other",
                    &[("e", EnumQualified("Status.Pending"))],
                    false,
                ),
            ],
        ),
        scalar(
            "enum_qualified_fact_spelling_in_list",
            "has(t.e) and {t}e in [Status.Active, Status.Pending]",
            vec![smp(
                "qualified-json",
                &[("e", EnumQualified("Status.Pending"))],
                true,
            )],
        ),
        scalar(
            "enum_attr_eq_attr_mixed_fact_spellings",
            "has(t.e) and has(t.e2) and {t}e == {t}e2",
            vec![
                smp(
                    "bare-vs-qualified",
                    &[
                        ("e", Enum("Status.Active")),
                        ("e2", EnumQualified("Status.Active")),
                    ],
                    true,
                ),
                smp(
                    "qualified-vs-bare",
                    &[
                        ("e", EnumQualified("Status.Active")),
                        ("e2", Enum("Status.Active")),
                    ],
                    true,
                ),
                smp(
                    "qualified-vs-qualified",
                    &[
                        ("e", EnumQualified("Status.Pending")),
                        ("e2", EnumQualified("Status.Pending")),
                    ],
                    true,
                ),
                smp(
                    "bare-vs-qualified-other-variant",
                    &[
                        ("e", Enum("Status.Active")),
                        ("e2", EnumQualified("Status.Pending")),
                    ],
                    false,
                ),
                smp(
                    "one-absent",
                    &[("e", EnumQualified("Status.Active"))],
                    false,
                ),
            ],
        ),
        scalar(
            "enum_attr_ne_attr_mixed_fact_spellings",
            "has(t.e) and has(t.e2) and {t}e != {t}e2",
            vec![
                smp(
                    "bare-vs-qualified-same-variant",
                    &[
                        ("e", Enum("Status.Active")),
                        ("e2", EnumQualified("Status.Active")),
                    ],
                    false,
                ),
                smp(
                    "bare-vs-qualified-other-variant",
                    &[
                        ("e", Enum("Status.Active")),
                        ("e2", EnumQualified("Status.Pending")),
                    ],
                    true,
                ),
            ],
        ),
        // --- bool --------------------------------------------------------------------------------
        scalar(
            "bool_eq_true",
            "has(t.b) and {t}b == true",
            vec![
                smp("true", &[("b", Bool(true))], true),
                smp("false", &[("b", Bool(false))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "bool_eq_false",
            "has(t.b) and {t}b == false",
            vec![
                smp("false", &[("b", Bool(false))], true),
                smp("true", &[("b", Bool(true))], false),
                smp("absent-is-not-false", ABSENT, false),
            ],
        ),
        scalar(
            "bool_ne_true",
            "has(t.b) and {t}b != true",
            vec![
                smp("false", &[("b", Bool(false))], true),
                smp("true", &[("b", Bool(true))], false),
                smp("absent", ABSENT, false),
            ],
        ),
        scalar(
            "not_bool_eq_true_over_absent",
            "not (has(t.b) and {t}b == true)",
            vec![
                smp("absent", ABSENT, true),
                smp("false", &[("b", Bool(false))], true),
                smp("true", &[("b", Bool(true))], false),
            ],
        ),
        scalar(
            "string_attr_eq_string_attr",
            "has(t.s) and has(t.s2) and {t}s == {t}s2",
            vec![
                smp(
                    "equal-dotted",
                    &[("s", Str("db.internal")), ("s2", Str("db.internal"))],
                    true,
                ),
                smp(
                    "different",
                    &[("s", Str("db.internal")), ("s2", Str("api.internal"))],
                    false,
                ),
                smp("both-empty", &[("s", Str("")), ("s2", Str(""))], true),
                smp("one-absent", &[("s", Str("x"))], false),
                smp("both-absent", ABSENT, false),
            ],
        ),
        scalar(
            "string_attr_ne_string_attr",
            "has(t.s) and has(t.s2) and {t}s != {t}s2",
            vec![
                smp("different", &[("s", Str("a")), ("s2", Str("b"))], true),
                smp("equal", &[("s", Str("a")), ("s2", Str("a"))], false),
                smp("one-absent", &[("s", Str("a"))], false),
            ],
        ),
        scalar(
            "string_with_newline_and_tab",
            r#"has(t.s) and {t}s == "a\nb\tc""#,
            vec![
                smp("control-chars", &[("s", Str("a\nb\tc"))], true),
                smp("spaces", &[("s", Str("a b c"))], false),
            ],
        ),
        scalar(
            "int_extremes_positive",
            "has(t.f) and {t}f == 9223372036854775807 and {t}f > 0",
            vec![
                smp("i64-max", &[("f", Int(i64::MAX))], true),
                smp("i64-max-minus-one", &[("f", Int(i64::MAX - 1))], false),
            ],
        ),
        scalar(
            "int_extremes_negative",
            "has(t.f) and {t}f == -9223372036854775807 and {t}f < 0",
            vec![
                smp("i64-min-plus-one", &[("f", Int(i64::MIN + 1))], true),
                smp("minus-one", &[("f", Int(-1))], false),
            ],
        ),
        scalar(
            "int_large_arithmetic_within_range",
            "has(t.f) and {t}f + {t}f == 2000000000000",
            vec![
                smp("one-trillion", &[("f", Int(1_000_000_000_000))], true),
                smp(
                    "negative-trillion",
                    &[("f", Int(-1_000_000_000_000))],
                    false,
                ),
            ],
        ),
        scalar(
            "int_subtraction_crosses_zero",
            "has(t.f) and has(t.g) and {t}f - {t}g == -3",
            vec![
                smp("crosses", &[("f", Int(2)), ("g", Int(5))], true),
                smp("zero-and-three", &[("f", Int(0)), ("g", Int(3))], true),
                smp("positive-result", &[("f", Int(5)), ("g", Int(2))], false),
            ],
        ),
        scalar(
            "int_overflow_roundtrip_at_i64_max",
            "has(t.f) and {t}f + 1 - 1 == {t}f",
            vec![
                smp("in-range", &[("f", Int(41))], true),
                // `f + 1` is exactly i64::MAX: still representable, so the round trip holds.
                smp("one-below-max", &[("f", Int(i64::MAX - 1))], true),
                // `f + 1` leaves i64: SQL/filter answer ERROR, SMT (unbounded) says true.
                smp("i64-max", &[("f", Int(i64::MAX))], true).overflows(),
            ],
        ),
        scalar(
            "int_overflow_sub_roundtrip_at_i64_min",
            "has(t.f) and {t}f - 1 + 1 == {t}f",
            vec![
                // `f - 1` is exactly i64::MIN: representable.
                smp("min-plus-one", &[("f", Int(i64::MIN + 1))], true),
                smp("in-range", &[("f", Int(-7))], true),
                smp("min-plus-two", &[("f", Int(i64::MIN + 2))], true),
            ],
        ),
        scalar(
            "int_overflow_sub_below_i64_min",
            "has(t.f) and {t}f - 2 < 0",
            vec![
                smp("in-range", &[("f", Int(0))], true),
                // MIN + 1 - 2 = MIN - 1: out of range.
                smp("min-plus-one", &[("f", Int(i64::MIN + 1))], true).overflows(),
                // MIN + 2 - 2 = MIN: exactly representable.
                smp("min-plus-two", &[("f", Int(i64::MIN + 2))], true),
            ],
        ),
        scalar(
            "int_overflow_add_of_two_attributes",
            "has(t.f) and has(t.g) and {t}f + {t}g > 0",
            vec![
                smp(
                    "both-max",
                    &[("f", Int(i64::MAX)), ("g", Int(i64::MAX))],
                    true,
                )
                .overflows(),
                // MAX + (-1) and MAX + 0 are exact.
                smp(
                    "max-and-minus-one",
                    &[("f", Int(i64::MAX)), ("g", Int(-1))],
                    true,
                ),
                smp("max-and-zero", &[("f", Int(i64::MAX)), ("g", Int(0))], true),
                // An absent operand is NULL / no value: comparison is false, never an overflow.
                smp("max-and-absent", &[("f", Int(i64::MAX))], false),
            ],
        ),
        scalar(
            "int_overflow_scale_positive_coeff",
            "has(t.f) and 2 * {t}f > 0",
            vec![
                smp("half-max", &[("f", Int(i64::MAX / 2))], true),
                smp("above-half-max", &[("f", Int(i64::MAX / 2 + 1))], true).overflows(),
                smp("max", &[("f", Int(i64::MAX))], true).overflows(),
                // 2 * (MIN/2) = MIN exactly.
                smp("half-min", &[("f", Int(i64::MIN / 2))], false),
                smp("below-half-min", &[("f", Int(i64::MIN / 2 - 1))], false).overflows(),
            ],
        ),
        scalar(
            "int_overflow_scale_negative_coeff",
            "has(t.f) and -2 * {t}f < 0",
            vec![
                smp("small-positive", &[("f", Int(5))], true),
                smp("negative", &[("f", Int(-5))], false),
                // -2 * (MIN/2) = 2^63 > MAX: out of range, although `-2 * (MAX/2)` fits.
                smp("half-max", &[("f", Int(i64::MAX / 2))], true),
                smp("half-min", &[("f", Int(i64::MIN / 2))], false).overflows(),
                smp("max", &[("f", Int(i64::MAX))], true).overflows(),
            ],
        ),
        scalar(
            "int_overflow_minus_one_scale_at_bounds",
            "has(t.f) and -1 * {t}f < 0",
            vec![
                // -1 * (MIN + 1) = MAX and -1 * MAX = MIN + 1 are exact.
                smp("max", &[("f", Int(i64::MAX))], true),
                smp("min-plus-one", &[("f", Int(i64::MIN + 1))], false),
            ],
        ),
        // --- implies (new surface operator: lowest precedence, right-associative) --------------
        scalar(
            "implies_basic_over_absent",
            "(has(t.f) and {t}f > 0) implies (has(t.g) and {t}g > 0)",
            vec![
                smp("antecedent-absent", ABSENT, true),
                smp("both-hold", &[("f", Int(1)), ("g", Int(1))], true),
                smp("consequent-absent", &[("f", Int(1))], false),
                smp("consequent-false", &[("f", Int(1)), ("g", Int(-1))], false),
                smp("antecedent-false", &[("f", Int(0))], true),
            ],
        )
        .implies("not (has(t.f) and {t}f > 0) or (has(t.g) and {t}g > 0)")
        .filter_na("binder filters have no `implies` (the typechecker rejects it)"),
        scalar(
            "implies_is_right_associative",
            r#"(has(t.f) and {t}f == 1) implies (has(t.g) and {t}g == 1) implies (has(t.s) and {t}s == "x")"#,
            vec![
                // right-assoc: A -> (B -> C) = true when all false; left-assoc would give false
                smp(
                    "all-false",
                    &[("f", Int(0)), ("g", Int(0)), ("s", Str("y"))],
                    true,
                ),
                smp(
                    "a-and-b-but-not-c",
                    &[("f", Int(1)), ("g", Int(1)), ("s", Str("y"))],
                    false,
                ),
                smp(
                    "a-only",
                    &[("f", Int(1)), ("g", Int(0)), ("s", Str("y"))],
                    true,
                ),
            ],
        )
        .implies(r#"not (has(t.f) and {t}f == 1) or (not (has(t.g) and {t}g == 1) or (has(t.s) and {t}s == "x"))"#)
        .filter_na("binder filters have no `implies` (the typechecker rejects it)"),
        scalar(
            "implies_binds_looser_than_or",
            r#"(has(t.f) and {t}f == 1) or (has(t.g) and {t}g == 1) implies (has(t.s) and {t}s == "x")"#,
            vec![
                // (A or B) -> C  (an `A or (B -> C)` parse would make this true)
                smp(
                    "a-holds-c-fails",
                    &[("f", Int(1)), ("g", Int(0)), ("s", Str("y"))],
                    false,
                ),
                smp(
                    "a-holds-c-holds",
                    &[("f", Int(1)), ("g", Int(0)), ("s", Str("x"))],
                    true,
                ),
                smp(
                    "neither",
                    &[("f", Int(0)), ("g", Int(0)), ("s", Str("y"))],
                    true,
                ),
            ],
        )
        .implies(r#"not ((has(t.f) and {t}f == 1) or (has(t.g) and {t}g == 1)) or (has(t.s) and {t}s == "x")"#)
        .filter_na("binder filters have no `implies` (the typechecker rejects it)"),
        scalar(
            "implies_binds_looser_than_and",
            r#"(has(t.f) and {t}f == 1) and (has(t.g) and {t}g == 1) implies (has(t.s) and {t}s == "x")"#,
            vec![
                // (A and B) -> C  (an `A and (B -> C)` parse would make this false)
                smp(
                    "a-false-b-true",
                    &[("f", Int(0)), ("g", Int(1)), ("s", Str("y"))],
                    true,
                ),
                smp(
                    "a-b-true-c-false",
                    &[("f", Int(1)), ("g", Int(1)), ("s", Str("y"))],
                    false,
                ),
            ],
        )
        .implies(r#"not ((has(t.f) and {t}f == 1) and (has(t.g) and {t}g == 1)) or (has(t.s) and {t}s == "x")"#)
        .filter_na("binder filters have no `implies` (the typechecker rejects it)"),
        scalar(
            "implies_binds_looser_than_not",
            "not (has(t.f) and {t}f == 1) implies (has(t.g) and {t}g == 1)",
            vec![
                // (not A) -> B  (a `not (A -> B)` parse would make this false)
                smp("not-a-and-b", &[("f", Int(0)), ("g", Int(1))], true),
                smp("not-a-not-b", &[("f", Int(0)), ("g", Int(0))], false),
                smp("a-holds", &[("f", Int(1)), ("g", Int(0))], true),
            ],
        )
        .implies("(has(t.f) and {t}f == 1) or (has(t.g) and {t}g == 1)")
        .filter_na("binder filters have no `implies` (the typechecker rejects it)"),
    ]
}

// ---------------------------------------------------------------------------------------------
// World cases: relations, quantifiers, aggregates, reaches (SQL + SMT)
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Smt {
    /// The existential SMT answer equals the exact SQL answer on the literal fact set.
    Exact,
    /// Adding facts can repair the rule, so SMT may answer "can exist" where SQL says FAIL; the
    /// documented existential answer is pinned (see module docs).
    OpenWorld(bool, &'static str),
}

struct WorldCase {
    name: &'static str,
    invariant: &'static str,
    world: Vec<Item>,
    /// Exact truth of the rule on the literal facts (SQL's answer).
    expect: bool,
    smt: Smt,
    known: Vec<Known>,
    needs_implies: bool,
    /// The SQL back-end must answer `ERROR` containing this text; `expect` stays the mathematical
    /// truth that SMT answers.
    sql_error: Option<&'static str>,
}

fn world(name: &'static str, invariant: &'static str, world: Vec<Item>, expect: bool) -> WorldCase {
    WorldCase {
        name,
        invariant,
        world,
        expect,
        smt: Smt::Exact,
        known: Vec::new(),
        needs_implies: false,
        sql_error: None,
    }
}

impl WorldCase {
    /// SQL answers `ERROR` (exact `i64` arithmetic overflowed) where SMT answers `expect`.
    fn overflows(mut self) -> Self {
        self.sql_error = Some(OVERFLOW);
        self
    }
    fn open(mut self, sat: bool, why: &'static str) -> Self {
        assert!(
            !self.expect || sat,
            "{}: a world that passes literally must also be satisfiable",
            self.name
        );
        self.smt = Smt::OpenWorld(sat, why);
        self
    }
    fn implies(mut self) -> Self {
        self.needs_implies = true;
        self
    }
}

fn t(id: &'static str) -> Item {
    ent("T", id, &[])
}

fn tf(id: &'static str, attrs: Attrs) -> Item {
    ent("T", id, attrs)
}

fn u(id: &'static str, n: i64) -> Item {
    Item::Ent {
        ty: "U",
        id,
        attrs: vec![
            ("n", Int(n)),
            ("name", Str(id)),
            ("status", Enum("Status.Active")),
        ],
    }
}

fn owns(from: &'static str, to: &'static str) -> Item {
    rel("T", "owns", from, to)
}

fn calls(from: &'static str, to: &'static str) -> Item {
    rel("Node", "calls", from, to)
}

const EXISTS_OWNED_POSITIVE: &str = "for t: T assert exists u: U where (t.owns(u) and u.n > 0)";
const REACH_FORBID: &str = "for p: Pub, s: Secret forbid p.reaches(s, via: calls)";
const REACH_AVOID_AUTH: &str =
    "for p: Pub, s: Secret forbid p.reaches(s, via: calls, avoiding: Auth)";
const EMPTY_U: &str = "assert count(u: U) == 0";
/// Same as `REACH_AVOID_AUTH` but additionally pins the Auth set to what the world lists, so the
/// existential SMT world cannot make an unlisted node an Auth node.
const REACH_AVOID_AUTH_NONE: &str = "for p: Pub, s: Secret assert count(a: Auth) == 0 and not p.reaches(s, via: calls, avoiding: Auth)";
const REACH_AVOID_AUTH_ONE: &str = "for p: Pub, s: Secret assert count(a: Auth) == 1 and not p.reaches(s, via: calls, avoiding: Auth)";

fn world_cases() -> Vec<WorldCase> {
    vec![
        // --- nested forall / exists with where ----------------------------------------------------
        world(
            "exists_where_satisfied",
            EXISTS_OWNED_POSITIVE,
            vec![t("t1"), u("u1", 1), owns("t1", "u1")],
            true,
        ),
        // The two legal scopes differ on the same empty domain. Pin U to
        // zero so an existential SMT world cannot add an unrelated witness.
        world(
            "exists_disjunction_in_body_needs_a_witness",
            "assert count(u: U) == 0 and exists v: U where (v.n > 0 or count(t: T) > 0)",
            vec![t("t1")],
            false,
        ),
        world(
            "exists_disjunction_outside_needs_no_witness",
            "assert count(u: U) == 0 and ((exists v: U where v.n > 0) or count(t: T) > 0)",
            vec![t("t1")],
            true,
        ),
        world(
            "exists_where_witness_fails_filter",
            EXISTS_OWNED_POSITIVE,
            vec![t("t1"), u("u1", 0), owns("t1", "u1")],
            false,
        )
        .open(true, "the t1 slot may also be a U owned by t1 with n > 0"),
        world(
            "exists_where_missing_edge",
            EXISTS_OWNED_POSITIVE,
            vec![t("t1"), u("u1", 5)],
            false,
        )
        .open(
            true,
            "the owns tuple t1->u1 is free in the existential world",
        ),
        world(
            "forall_guarded_by_or_pass",
            "for t: T assert forall u: U where (not t.owns(u) or u.n > 0)",
            vec![t("t1"), u("u1", 1), u("u2", -1), owns("t1", "u1")],
            true,
        ),
        world(
            "forall_guarded_by_or_fail",
            "for t: T assert forall u: U where (not t.owns(u) or u.n > 0)",
            vec![t("t1"), u("u1", -1), owns("t1", "u1")],
            false,
        ),
        world(
            "forall_guarded_by_implies_pass",
            "for t: T assert forall u: U where (t.owns(u) implies u.n > 0)",
            vec![t("t1"), u("u1", 1), u("u2", -1), owns("t1", "u1")],
            true,
        )
        .implies(),
        world(
            "forall_guarded_by_implies_fail",
            "for t: T assert forall u: U where (t.owns(u) implies u.n > 0)",
            vec![t("t1"), u("u1", -1), owns("t1", "u1")],
            false,
        )
        .implies(),
        world(
            "exists_forall_nested_all_owned",
            "assert exists t: T where forall u: U where t.owns(u)",
            vec![
                t("t1"),
                u("u1", 1),
                u("u2", 2),
                owns("t1", "u1"),
                owns("t1", "u2"),
            ],
            true,
        ),
        world(
            "exists_forall_nested_missing_edge",
            "assert exists t: T where forall u: U where t.owns(u)",
            vec![t("t1"), u("u1", 1), u("u2", 2), owns("t1", "u1")],
            false,
        )
        .open(
            true,
            "the owns tuple t1->u2 is free in the existential world",
        ),
        world(
            "exists_forall_nested_vacuous_forall",
            "assert exists t: T where forall u: U where t.owns(u)",
            vec![t("t1")],
            true,
        ),
        world(
            "forall_forall_disjunction_repaired_by_value",
            "assert forall t: T where forall u: U where (t.owns(u) or u.n < 0)",
            vec![t("t1"), u("u1", -1)],
            true,
        ),
        world(
            "forall_forall_disjunction_missing_edge",
            "assert forall t: T where forall u: U where (t.owns(u) or u.n < 0)",
            vec![t("t1"), u("u1", 1)],
            false,
        )
        .open(
            true,
            "the owns tuple t1->u1 is free in the existential world",
        ),
        // --- forbid ---------------------------------------------------------------------------------
        world(
            "forbid_edge_present",
            "for t: T, u: U forbid t.owns(u)",
            vec![t("t1"), u("u1", 1), owns("t1", "u1")],
            false,
        ),
        world(
            "forbid_edge_absent",
            "for t: T, u: U forbid t.owns(u)",
            vec![t("t1"), u("u1", 1)],
            true,
        ),
        world(
            "forbid_when_guard_false",
            "for t: T, u: U when u.n > 0 forbid t.owns(u)",
            vec![t("t1"), u("u1", -1), owns("t1", "u1")],
            true,
        ),
        world(
            "forbid_when_guard_true",
            "for t: T, u: U when u.n > 0 forbid t.owns(u)",
            vec![t("t1"), u("u1", 1), owns("t1", "u1")],
            false,
        ),
        world(
            "forbid_over_optional_absent_guard",
            "for t: T forbid has(t.f) and t.f <= 0",
            vec![t("t1")],
            true,
        ),
        // --- not / exists / forall over a whole type ----------------------------------------------
        world(
            "not_exists_negative_violated",
            "assert not exists u: U where u.n < 0",
            vec![u("u1", -1)],
            false,
        ),
        world(
            "not_exists_negative_zero_ok",
            "assert not exists u: U where u.n < 0",
            vec![u("u1", 0)],
            true,
        ),
        world(
            "not_exists_over_empty_world",
            "assert not exists u: U where u.n < 0",
            vec![],
            true,
        ),
        world(
            "forall_top_level_pass",
            "assert forall u: U where u.n >= 0",
            vec![u("u1", 0), u("u2", 5)],
            true,
        ),
        world(
            "forall_top_level_negative",
            "assert forall u: U where u.n >= 0",
            vec![u("u1", -1)],
            false,
        ),
        world(
            "forall_top_level_vacuous",
            "assert forall u: U where u.n >= 0",
            vec![],
            true,
        ),
        world(
            "relation_symmetry_holds",
            "for a: T, b: T when a.link(b) assert b.link(a)",
            vec![
                t("t1"),
                t("t2"),
                rel("T", "link", "t1", "t2"),
                rel("T", "link", "t2", "t1"),
            ],
            true,
        ),
        world(
            "relation_symmetry_one_direction",
            "for a: T, b: T when a.link(b) assert b.link(a)",
            vec![t("t1"), t("t2"), rel("T", "link", "t1", "t2")],
            false,
        )
        .open(
            true,
            "the reverse link tuple is free in the existential world",
        ),
        // --- aggregates: count -----------------------------------------------------------------------
        world("count_eq_zero_on_empty_world", EMPTY_U, vec![], true),
        world("count_eq_zero_violated", EMPTY_U, vec![u("u1", 1)], false),
        world(
            "count_with_filter_matches",
            "assert count(u: U where u.n > 0) == 2",
            vec![u("u1", 1), u("u2", 2), u("u3", -1)],
            true,
        ),
        world(
            "count_with_filter_mismatch",
            "assert count(u: U where u.n > 0) == 2",
            vec![u("u1", 1), u("u2", -1)],
            false,
        ),
        world(
            "count_with_filter_over_optional_absent",
            "assert count(t: T where has(t.f) and t.f != 1) == 1",
            vec![
                tf("t1", &[("f", Int(1))]),
                tf("t2", &[("f", Int(2))]),
                tf("t3", &[]),
            ],
            true,
        ),
        world(
            "count_with_not_filter_over_optional_absent",
            "assert count(t: T where not (has(t.f) and t.f == 1)) == 2",
            vec![
                tf("t1", &[("f", Int(1))]),
                tf("t2", &[("f", Int(2))]),
                tf("t3", &[]),
            ],
            true,
        ),
        world(
            "count_chained_bounds_inside",
            "assert 1 <= count(u: U) <= 2",
            vec![u("u1", 1)],
            true,
        ),
        world(
            "count_chained_bounds_above",
            "assert 1 <= count(u: U) <= 2",
            vec![u("u1", 1), u("u2", 1), u("u3", 1)],
            false,
        ),
        world(
            "count_scaled",
            "assert 2 * count(u: U) == 4",
            vec![u("u1", 1), u("u2", 1)],
            true,
        ),
        world(
            "count_scaled_mismatch",
            "assert 2 * count(u: U) == 4",
            vec![u("u1", 1)],
            false,
        ),
        world(
            "count_over_entity_includes_subset_members",
            "assert count(n: Node) == 2",
            vec![node("Pub", "p1"), node("Secret", "s1")],
            true,
        ),
        world(
            "count_over_subset",
            "assert count(p: Pub) == 1",
            vec![node("Pub", "p1"), node("Secret", "s1")],
            true,
        ),
        world(
            "count_over_subset_too_few",
            "assert count(p: Pub) == 2",
            vec![node("Pub", "p1"), node("Secret", "s1")],
            false,
        )
        .open(true, "the s1 slot may additionally be a Pub"),
        world(
            "count_related_exact",
            "for t: T assert count(u: U where t.owns(u)) == 2",
            vec![
                t("t1"),
                u("u1", 1),
                u("u2", 2),
                owns("t1", "u1"),
                owns("t1", "u2"),
            ],
            true,
        ),
        world(
            "count_related_too_many",
            "for t: T assert count(u: U where t.owns(u)) == 2",
            vec![
                t("t1"),
                u("u1", 1),
                u("u2", 2),
                u("u3", 3),
                owns("t1", "u1"),
                owns("t1", "u2"),
                owns("t1", "u3"),
            ],
            false,
        ),
        world(
            "count_related_too_few",
            "for t: T assert count(u: U where t.owns(u)) == 2",
            vec![t("t1"), u("u1", 1), u("u2", 2), owns("t1", "u1")],
            false,
        )
        .open(
            true,
            "the owns tuple t1->u2 is free in the existential world",
        ),
        // --- aggregates: sum / min / max ---------------------------------------------------------
        world(
            "sum_cancels_to_zero",
            "assert sum(u.n for u: U) == 0",
            vec![u("u1", 3), u("u2", -3)],
            true,
        ),
        world(
            "sum_nonzero",
            "assert sum(u.n for u: U) == 0",
            vec![u("u1", 3)],
            false,
        ),
        world(
            "sum_with_filter",
            "assert sum(u.n for u: U where u.n > 0) == 3",
            vec![u("u1", 1), u("u2", 2), u("u3", -5)],
            true,
        ),
        world(
            "sum_with_filter_mismatch",
            "assert sum(u.n for u: U where u.n > 0) == 3",
            vec![u("u1", 1), u("u2", -5)],
            false,
        ),
        world(
            "sum_skips_absent_optional",
            "assert sum(t.f for t: T) == 3",
            vec![
                tf("t1", &[("f", Int(1))]),
                tf("t2", &[("f", Int(2))]),
                tf("t3", &[]),
            ],
            true,
        ),
        world(
            "sum_skips_entity_when_any_operand_is_absent",
            "assert sum(t.f + t.g for t: T) == 3",
            vec![
                tf("t1", &[("f", Int(1)), ("g", Int(2))]),
                tf("t2", &[("f", Int(5))]),
                tf("t3", &[("g", Int(7))]),
            ],
            true,
        ),
        world(
            "min_max_positive",
            "assert min(u.n for u: U) == 5 and max(u.n for u: U) == 7",
            vec![u("u1", 5), u("u2", 7)],
            true,
        ),
        world(
            "min_wrong_value",
            "assert min(u.n for u: U) == 7",
            vec![u("u1", 5), u("u2", 7)],
            false,
        ),
        world(
            "min_max_all_negative",
            "assert min(u.n for u: U) == -5 and max(u.n for u: U) == -2",
            vec![u("u1", -5), u("u2", -2)],
            true,
        ),
        world(
            "max_of_negatives_is_not_zero",
            "assert max(u.n for u: U) == 0",
            vec![u("u1", -5), u("u2", -2)],
            false,
        ),
        world(
            "min_max_skip_absent_optional",
            "assert max(t.f for t: T) == -2 and min(t.f for t: T) == -4",
            vec![
                tf("t1", &[("f", Int(-4))]),
                tf("t2", &[]),
                tf("t3", &[("f", Int(-2))]),
            ],
            true,
        ),
        world(
            "max_skips_absent_instead_of_using_zero",
            "assert max(t.f for t: T) == -4",
            vec![tf("t1", &[("f", Int(-4))]), tf("t2", &[])],
            true,
        ),
        world(
            "aggregates_over_all_absent_optional_are_zero",
            "assert sum(t.f for t: T) == 0 and min(t.f for t: T) == 0 and max(t.f for t: T) == 0",
            vec![tf("t1", &[])],
            true,
        ),
        // Aggregates of the empty set are 0 in every engine (normative: spec §4 item 17).
        // `count(u: U) == 0` pins the set empty on the SMT side, whose slots are otherwise free.
        world(
            "sum_of_nothing_is_zero",
            "assert count(u: U) == 0 and sum(u.n for u: U) == 0",
            vec![t("t1")],
            true,
        ),
        world(
            "sum_of_nothing_is_not_one",
            "assert count(u: U) == 0 and sum(u.n for u: U) == 1",
            vec![t("t1")],
            false,
        ),
        world(
            "min_of_nothing_is_zero",
            "assert count(u: U) == 0 and min(u.n for u: U) == 0",
            vec![t("t1")],
            true,
        ),
        world(
            "min_of_nothing_is_not_minus_one",
            "assert count(u: U) == 0 and min(u.n for u: U) == -1",
            vec![t("t1")],
            false,
        ),
        world(
            "max_of_nothing_is_zero",
            "assert count(u: U) == 0 and max(u.n for u: U) == 0",
            vec![t("t1")],
            true,
        ),
        world(
            "max_of_nothing_is_not_one",
            "assert count(u: U) == 0 and max(u.n for u: U) == 1",
            vec![t("t1")],
            false,
        ),
        // --- reaches ---------------------------------------------------------------------------------
        world(
            "reaches_direct_edge",
            REACH_FORBID,
            vec![node("Pub", "p1"), node("Secret", "s1"), calls("p1", "s1")],
            false,
        ),
        world(
            "reaches_two_hops",
            REACH_FORBID,
            vec![
                node("Pub", "p1"),
                node("Node", "m1"),
                node("Secret", "s1"),
                calls("p1", "m1"),
                calls("m1", "s1"),
            ],
            false,
        ),
        world(
            "reaches_long_chain",
            REACH_FORBID,
            vec![
                node("Pub", "p1"),
                node("Node", "m1"),
                node("Node", "m2"),
                node("Node", "m3"),
                node("Secret", "s1"),
                calls("p1", "m1"),
                calls("m1", "m2"),
                calls("m2", "m3"),
                calls("m3", "s1"),
            ],
            false,
        ),
        world(
            "reaches_no_edges",
            REACH_FORBID,
            vec![node("Pub", "p1"), node("Secret", "s1")],
            true,
        ),
        world(
            "reaches_follows_edge_direction",
            REACH_FORBID,
            vec![node("Pub", "p1"), node("Secret", "s1"), calls("s1", "p1")],
            true,
        ),
        world(
            "reaches_self_loop_only",
            REACH_FORBID,
            vec![node("Pub", "p1"), node("Secret", "s1"), calls("p1", "p1")],
            true,
        ),
        world(
            "reaches_cycle_that_never_reaches_target",
            REACH_FORBID,
            vec![
                node("Pub", "p1"),
                node("Node", "m1"),
                node("Node", "m2"),
                node("Secret", "s1"),
                calls("p1", "m1"),
                calls("m1", "m2"),
                calls("m2", "m1"),
            ],
            true,
        ),
        world(
            "reaches_through_cycle_to_target",
            REACH_FORBID,
            vec![
                node("Pub", "p1"),
                node("Node", "m1"),
                node("Node", "m2"),
                node("Secret", "s1"),
                calls("p1", "m1"),
                calls("m1", "m2"),
                calls("m2", "m1"),
                calls("m2", "s1"),
            ],
            false,
        ),
        world(
            "reaches_second_source_is_enough",
            REACH_FORBID,
            vec![
                node("Pub", "p1"),
                node("Pub", "p2"),
                node("Secret", "s1"),
                calls("p2", "s1"),
            ],
            false,
        ),
        world(
            "reaches_when_guard_selects_source",
            "for p: Pub, s: Secret when p.name == \"front\" forbid p.reaches(s, via: calls)",
            vec![
                node("Pub", "front"),
                node("Secret", "s1"),
                calls("front", "s1"),
            ],
            false,
        ),
        world(
            "reaches_when_guard_skips_source",
            "for p: Pub, s: Secret when p.name == \"front\" forbid p.reaches(s, via: calls)",
            vec![
                node("Pub", "back"),
                node("Secret", "s1"),
                calls("back", "s1"),
            ],
            true,
        ),
        world(
            "reaches_required_path_present",
            "for p: Pub, s: Secret assert p.reaches(s, via: calls)",
            vec![
                node("Pub", "p1"),
                node("Node", "m1"),
                node("Secret", "s1"),
                calls("p1", "m1"),
                calls("m1", "s1"),
            ],
            true,
        ),
        world(
            "reaches_required_path_missing",
            "for p: Pub, s: Secret assert p.reaches(s, via: calls)",
            vec![node("Pub", "p1"), node("Secret", "s1")],
            false,
        )
        .open(true, "the calls tuples are free in the existential world"),
        // --- reaches ... avoiding -----------------------------------------------------------------
        world(
            "avoiding_blocks_the_only_path",
            REACH_AVOID_AUTH,
            vec![
                node("Pub", "p1"),
                node("Auth", "a1"),
                node("Secret", "s1"),
                calls("p1", "a1"),
                calls("a1", "s1"),
            ],
            true,
        ),
        world(
            "avoiding_open_path",
            REACH_AVOID_AUTH,
            vec![
                node("Pub", "p1"),
                node("Node", "m1"),
                node("Secret", "s1"),
                calls("p1", "m1"),
                calls("m1", "s1"),
            ],
            false,
        )
        .open(
            true,
            "the m1 slot may additionally be an Auth node, which would block the path",
        ),
        world(
            "avoiding_open_path_with_no_auth_nodes",
            REACH_AVOID_AUTH_NONE,
            vec![
                node("Pub", "p1"),
                node("Node", "m1"),
                node("Secret", "s1"),
                calls("p1", "m1"),
                calls("m1", "s1"),
            ],
            false,
        ),
        world(
            "avoiding_one_blocked_one_open",
            REACH_AVOID_AUTH,
            vec![
                node("Pub", "p1"),
                node("Auth", "a1"),
                node("Node", "m1"),
                node("Secret", "s1"),
                calls("p1", "a1"),
                calls("a1", "s1"),
                calls("p1", "m1"),
                calls("m1", "s1"),
            ],
            false,
        )
        .open(
            true,
            "the m1 slot may additionally be an Auth node, which would block the path",
        ),
        world(
            "avoiding_one_blocked_one_open_with_auth_pinned",
            REACH_AVOID_AUTH_ONE,
            vec![
                node("Pub", "p1"),
                node("Auth", "a1"),
                node("Node", "m1"),
                node("Secret", "s1"),
                calls("p1", "a1"),
                calls("a1", "s1"),
                calls("p1", "m1"),
                calls("m1", "s1"),
            ],
            false,
        ),
        world(
            "avoiding_does_not_block_direct_edge",
            REACH_AVOID_AUTH,
            vec![node("Pub", "p1"), node("Secret", "s1"), calls("p1", "s1")],
            false,
        ),
        world(
            "avoiding_blocks_longer_path",
            REACH_AVOID_AUTH,
            vec![
                node("Pub", "p1"),
                node("Auth", "a1"),
                node("Node", "m1"),
                node("Secret", "s1"),
                calls("p1", "a1"),
                calls("a1", "m1"),
                calls("m1", "s1"),
            ],
            true,
        ),
        world(
            "avoiding_chain_of_guards",
            REACH_AVOID_AUTH,
            vec![
                node("Pub", "p1"),
                node("Auth", "a1"),
                node("Auth", "a2"),
                node("Secret", "s1"),
                calls("p1", "a1"),
                calls("a1", "a2"),
                calls("a2", "s1"),
            ],
            true,
        ),
        world(
            "avoiding_source_in_avoided_set_is_not_blocked",
            "for a: Auth, s: Secret forbid a.reaches(s, via: calls, avoiding: Auth)",
            vec![node("Auth", "a1"), node("Secret", "s1"), calls("a1", "s1")],
            false,
        ),
        world(
            "avoiding_every_auth_node_is_its_own_source",
            "for a: Auth, s: Secret forbid a.reaches(s, via: calls, avoiding: Auth)",
            vec![
                node("Auth", "a1"),
                node("Auth", "a2"),
                node("Secret", "s1"),
                calls("a1", "a2"),
                calls("a2", "s1"),
            ],
            false,
        ),
        world(
            "avoiding_target_in_avoided_set_is_reachable",
            "for p: Pub, a: Auth forbid p.reaches(a, via: calls, avoiding: Auth)",
            vec![
                node("Pub", "p1"),
                node("Node", "m1"),
                node("Auth", "a1"),
                calls("p1", "m1"),
                calls("m1", "a1"),
            ],
            false,
        ),
        // --- acyclic / cycles / self-loops ---------------------------------------------------------
        world("acyclic_empty_world", "assert acyclic(calls)", vec![], true),
        world(
            "acyclic_self_loop",
            "assert acyclic(calls)",
            vec![node("Node", "m1"), calls("m1", "m1")],
            false,
        ),
        world(
            "acyclic_two_cycle",
            "assert acyclic(calls)",
            vec![
                node("Node", "m1"),
                node("Node", "m2"),
                calls("m1", "m2"),
                calls("m2", "m1"),
            ],
            false,
        ),
        world(
            "acyclic_three_cycle",
            "assert acyclic(calls)",
            vec![
                node("Node", "m1"),
                node("Node", "m2"),
                node("Node", "m3"),
                calls("m1", "m2"),
                calls("m2", "m3"),
                calls("m3", "m1"),
            ],
            false,
        ),
        world(
            "acyclic_diamond",
            "assert acyclic(calls)",
            vec![
                node("Node", "m1"),
                node("Node", "m2"),
                node("Node", "m3"),
                node("Node", "a1"),
                calls("m1", "m2"),
                calls("m1", "m3"),
                calls("m2", "a1"),
                calls("m3", "a1"),
            ],
            true,
        ),
        world(
            "reaches_self_forbidden_on_self_loop",
            "for n: Node forbid n.reaches(n, via: calls)",
            vec![node("Node", "m1"), calls("m1", "m1")],
            false,
        ),
        world(
            "reaches_self_forbidden_without_cycle",
            "for n: Node forbid n.reaches(n, via: calls)",
            vec![node("Node", "m1"), node("Node", "m2"), calls("m1", "m2")],
            true,
        ),
        // --- optional attributes across entities / quantifier bodies -------------------------------
        world(
            "optional_compare_across_entities_absent_side",
            "for a: T, b: T when a.link(b) assert has(a.f) and has(b.f) and a.f <= b.f",
            vec![
                tf("t1", &[("f", Int(1))]),
                tf("t2", &[]),
                rel("T", "link", "t1", "t2"),
            ],
            false,
        ),
        world(
            "optional_compare_across_entities_both_present",
            "for a: T, b: T when a.link(b) assert has(a.f) and has(b.f) and a.f <= b.f",
            vec![
                tf("t1", &[("f", Int(1))]),
                tf("t2", &[("f", Int(2))]),
                rel("T", "link", "t1", "t2"),
            ],
            true,
        ),
        world(
            "forbid_over_absent_cross_entity_comparison",
            "for a: T, b: T forbid has(a.f) and has(b.f) and a.f < b.f",
            vec![tf("t1", &[("f", Int(1))]), tf("t2", &[])],
            true,
        ),
        world(
            "exists_over_absent_optional_is_false",
            "assert exists t: T where (has(t.f) and t.f == 1)",
            vec![tf("t1", &[])],
            false,
        ),
        world(
            "exists_over_present_optional",
            "assert exists t: T where (has(t.f) and t.f == 1)",
            vec![tf("t1", &[]), tf("t2", &[("f", Int(1))])],
            true,
        ),
        world(
            "count_where_has",
            "assert count(t: T where has(t.f)) == 1",
            vec![tf("t1", &[("f", Int(0))]), tf("t2", &[])],
            true,
        ),
        world(
            "count_where_not_has",
            "assert count(t: T where not has(t.f)) == 1",
            vec![tf("t1", &[("f", Int(0))]), tf("t2", &[])],
            true,
        ),
        // --- attributes of subset-typed variables -------------------------------------------------
        world(
            "subset_variable_attribute_matches",
            "for p: Pub assert p.name == \"front\"",
            vec![node("Pub", "front")],
            true,
        ),
        world(
            "subset_variable_attribute_mismatch",
            "for p: Pub assert p.name == \"front\"",
            vec![node("Pub", "back")],
            false,
        ),
        // --- Int values far from zero that still fit both engines ---------------------------------
        world(
            "large_int_within_i64_sum",
            "assert sum(u.n for u: U) == 2000000000000",
            vec![u("u1", 1_000_000_000_000), u("u2", 1_000_000_000_000)],
            true,
        ),
        // --- i64 boundary of sums (exact over i64; Z3 stays mathematical) -------------------------
        world(
            "sum_exactly_i64_max",
            "assert sum(u.n for u: U) == 9223372036854775807",
            vec![u("u1", i64::MAX - 1), u("u2", 1)],
            true,
        ),
        world(
            "sum_exactly_i64_min_plus_one",
            "assert sum(u.n for u: U) == -9223372036854775807",
            vec![u("u1", i64::MIN + 1), u("u2", 0)],
            true,
        ),
        world(
            "sum_overflow_is_error_in_sql_unbounded_in_smt",
            "assert sum(u.n for u: U) > 0",
            vec![u("u1", i64::MAX), u("u2", i64::MAX)],
            true,
        )
        .overflows(),
        world(
            "sum_underflow_is_error_in_sql_unbounded_in_smt",
            "assert sum(u.n for u: U) < 0",
            vec![u("u1", i64::MIN + 1), u("u2", i64::MIN + 1)],
            true,
        )
        .overflows(),
        // The exact total fits, only a partial sum would not (row order is unspecified): the
        // answer must not depend on it.
        world(
            "sum_with_overflowing_partial_but_exact_total",
            "assert sum(u.n for u: U) == 6",
            vec![u("u1", i64::MAX), u("u2", 6), u("u3", -i64::MAX)],
            true,
        ),
        world(
            "sum_overflow_inside_a_filtered_set_only_counts_selected_rows",
            "assert sum(u.n for u: U where u.n < 0) == -3",
            vec![u("u1", i64::MAX), u("u2", i64::MAX), u("u3", -3)],
            true,
        ),
        world(
            "arith_overflow_inside_quantifier_is_error",
            "assert forall u: U where u.n + 1 > 0",
            vec![u("u1", i64::MAX)],
            true,
        )
        .overflows(),
        world(
            "arith_inside_aggregate_term_is_checked",
            "assert sum(u.n + 1 for u: U) > 0",
            vec![u("u1", i64::MAX)],
            true,
        )
        .overflows(),
        world(
            "scale_of_count_stays_in_range",
            "assert 2 * count(u: U) == 4",
            vec![u("u1", 1), u("u2", i64::MAX)],
            true,
        ),
    ]
}

// ---------------------------------------------------------------------------------------------
// Drivers
// ---------------------------------------------------------------------------------------------

/// `implies` is a planned surface operator; cases that need it run only once the parser has it.
fn implies_supported() -> bool {
    can_parse_rule("for t: T assert has(t.f) implies has(t.g)")
}

struct Totals {
    checks: usize,
    pending: Vec<&'static str>,
}

fn run_scalar_cases(with_smt: bool, fails: &mut Failures, totals: &mut Totals) {
    let implies_ok = implies_supported();
    for case in scalar_cases() {
        // (variant name, condition, run the Rust filter arm?)
        let mut variants: Vec<(String, &str, bool)> = Vec::new();
        if case.needs_implies {
            variants.push((
                format!("{} [desugared]", case.name),
                case.desugared.expect("implies case needs a desugared form"),
                true,
            ));
            if implies_ok {
                variants.push((case.name.to_string(), case.cond, false));
            } else {
                totals.pending.push(case.name);
            }
        } else {
            variants.push((case.name.to_string(), case.cond, case.filter_na.is_none()));
        }

        for (name, cond, with_filter) in variants {
            let rule_cond = cond.replace("{t}", "t.");
            let filter_cond = cond.replace("{t}", "");
            let compiled = compile_rule(&format!("for t: T assert {rule_cond}"));
            for sample in &case.samples {
                let label = format!("scalar `{name}` [{}]", sample.label);
                let w = vec![ent("T", "t1", &sample.attrs)];

                let sql = try_sql(&compiled, &facts_jsonl(&w, "M", false));
                fails.judge_outcome(
                    &label,
                    Engine::Sql,
                    sql,
                    sample.expect,
                    sample.sql_error,
                    &sample.known,
                );
                totals.checks += 1;

                if with_smt {
                    let smt = run_smt(&compiled, &w, sample.expect);
                    fails.judge(&label, Engine::Smt, smt, sample.expect, &sample.known);
                    totals.checks += 1;
                }

                if with_filter {
                    for form in [FilterForm::BindWhere, FilterForm::OverrideExclude] {
                        let truth = try_filter(form, &filter_cond, &w).map(|classified| {
                            let classified = classified.contains("t1");
                            match form {
                                FilterForm::BindWhere => classified,
                                FilterForm::OverrideExclude => !classified,
                            }
                        });
                        fails.judge_outcome(
                            &format!("{label} ({form:?})"),
                            Engine::Filter,
                            truth,
                            sample.expect,
                            sample.filter_error,
                            &sample.known,
                        );
                        totals.checks += 1;
                    }
                }
            }
        }
    }
}

fn run_world_cases(with_smt: bool, fails: &mut Failures, totals: &mut Totals) {
    let implies_ok = implies_supported();
    for case in world_cases() {
        if case.needs_implies && !implies_ok {
            totals.pending.push(case.name);
            continue;
        }
        let label = format!("world `{}`", case.name);
        let compiled = compile_rule(case.invariant);

        let sql = try_sql(&compiled, &facts_jsonl(&case.world, "M", false));
        fails.judge_outcome(
            &label,
            Engine::Sql,
            sql,
            case.expect,
            case.sql_error,
            &case.known,
        );
        totals.checks += 1;

        if with_smt {
            let smt = run_smt(&compiled, &case.world, case.expect);
            let (smt_expect, smt_label) = match case.smt {
                Smt::Exact => (case.expect, label.clone()),
                Smt::OpenWorld(sat, why) => (sat, format!("{label} (open world: {why})")),
            };
            fails.judge(&smt_label, Engine::Smt, smt, smt_expect, &case.known);
            totals.checks += 1;
        }
    }
}

#[test]
fn matrix_sql_and_filter_match_expected_values() {
    let mut fails = Failures::default();
    let mut totals = Totals {
        checks: 0,
        pending: Vec::new(),
    };
    run_scalar_cases(false, &mut fails, &mut totals);
    run_world_cases(false, &mut fails, &mut totals);
    eprintln!(
        "matrix (SQL + filter): {} checks, pending `implies` cases: {:?}",
        totals.checks, totals.pending
    );
    fails.finish();
}

#[test]
fn matrix_all_engines_agree_and_match_expected_values() {
    if !require_z3() {
        return;
    }
    let mut fails = Failures::default();
    let mut totals = Totals {
        checks: 0,
        pending: Vec::new(),
    };
    run_scalar_cases(true, &mut fails, &mut totals);
    run_world_cases(true, &mut fails, &mut totals);
    eprintln!(
        "matrix (SQL + SMT + filter): {} checks, pending `implies` cases: {:?}",
        totals.checks, totals.pending
    );
    fails.finish();
}

// ---------------------------------------------------------------------------------------------
// Pinned divergences that do not fit a boolean table cell
// ---------------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------------
// Integer semantics (D3): dedicated tests that do not fit a table cell
// ---------------------------------------------------------------------------------------------

/// The binder filter never panics or wraps on `i64` overflow: the entity gets a data-quality
/// `ERROR` that names the offending arithmetic (the same in debug and release builds).
#[test]
fn filter_integer_overflow_is_a_data_quality_error_not_a_panic() {
    let w = [ent("T", "t1", &[("f", Int(i64::MAX))])];
    for form in [FilterForm::BindWhere, FilterForm::OverrideExclude] {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            try_filter(form, "f + 1 - 1 == f", &w)
        }));
        let err = outcome
            .expect("overflow must not panic (debug) nor wrap (release)")
            .expect_err("the filter has no truth value for this entity");
        assert!(err.contains("integer overflow"), "{form:?}: {err}");
        assert!(
            err.contains("f + 1"),
            "{form:?}: names the arithmetic: {err}"
        );
    }
    // Other entities of the same binder are unaffected by data that is fine.
    let ok = [ent("T", "t2", &[("f", Int(i64::MAX - 1))])];
    assert!(
        try_filter(FilterForm::BindWhere, "f + 1 - 1 == f", &ok)
            .unwrap()
            .contains("t2")
    );
}

/// An overflow in a binder filter turns the rules over the bound metamodel into `ERROR`
/// verdicts through the existing data-quality path, and the wire verdict names the binding.
#[test]
fn filter_overflow_makes_affected_rules_error() {
    let binder_src = format!("{MM}\nbinder b {{\n  bind sel: raw.T where f + 1 > 0 as M.T\n}}\n");
    let (binder, file) = resolve_binder(&binder_src);
    let env = typecheck_files(std::slice::from_ref(&file)).unwrap();
    let w = [
        ent("T", "t1", &[("f", Int(i64::MAX))]),
        ent("T", "t2", &[("f", Int(1))]),
    ];
    let mut store = load_facts(&facts_jsonl(&w, "raw", false));
    let proj = project_binder_to_sqlite(&mut store, &env, &binder).unwrap();
    assert_eq!(
        proj.data_quality_errors.len(),
        1,
        "{:?}",
        proj.data_quality_errors
    );
    let g = &proj.data_quality_errors[0];
    assert_eq!(g.canonical_type, "M.T");
    assert_eq!(g.count, 1);
    assert!(g.examples[0].contains("'t1'") && g.examples[0].contains("integer overflow"));
    let v = siv_runner::data_quality_verdict_for_rule(
        "m.r",
        &["M".to_string()],
        &proj.data_quality_errors,
    )
    .expect("rules on M are ERROR");
    assert_eq!(v.status, VerdictStatus::Error);
    // t2 is still classified; t1 is not guessed either way.
    let members: Vec<String> = store
        .connection()
        .prepare("SELECT entity_id FROM mm_members WHERE canonical_type = 'M.T' ORDER BY 1")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(members, vec!["t2".to_string()]);
}

/// SQL: an overflowing `sum` is a rule `ERROR` (`ErrorKind::IntegerOverflow`), never PASS/FAIL, a
/// panic or a crash of the whole run; Z3 (mathematical Int) answers with the mathematical truth.
#[test]
fn sql_sum_overflow_is_a_rule_error_while_smt_is_mathematical() {
    let compiled = compile_rule("assert sum(u.n for u: U) > 0");
    let w = vec![u("u1", i64::MAX), u("u2", i64::MAX)];
    let jsonl = facts_jsonl(&w, "M", false);

    // The verdict itself (not just an error string) is ERROR with the structured kind.
    let mut store = load_facts(&jsonl);
    let (binder, _) = resolve_binder("binder none { }");
    project_binder_to_sqlite(&mut store, &compiled.env, &binder).unwrap();
    let v = eval_declarative_rule(
        store.connection(),
        &compiled.merged,
        &compiled.merged.rules[0],
        "s",
    )
    .unwrap();
    assert_eq!(v.status, VerdictStatus::Error);
    assert!(v.findings.is_empty());
    let detail = v.error.expect("structured error");
    assert_eq!(detail.kind, siv_ir::verdict::ErrorKind::IntegerOverflow);
    assert!(
        detail.stderr_excerpt.contains("rule 'm.r'")
            && detail.stderr_excerpt.contains("integer overflow"),
        "{}",
        detail.stderr_excerpt
    );

    if !require_z3() {
        return;
    }
    assert!(
        run_smt(&compiled, &w, true),
        "Z3 integers are unbounded: the sum is positive"
    );
}

/// SQLite itself would silently turn an overflowing `+` into a REAL and keep comparing; make sure
/// the generated SQL never reaches that path, for every arithmetic position.
#[test]
fn generated_sql_never_uses_bare_sqlite_arithmetic() {
    for inv in [
        "for t: T assert has(t.f) and t.f + 1 > 0",
        "for t: T assert has(t.f) and has(t.g) and t.f - t.g > 0",
        "for t: T assert has(t.f) and 3 * t.f > 0",
        "assert sum(t.f for t: T) > 0",
        "assert 2 * count(t: T) > 0",
    ] {
        let compiled = compile_rule(inv);
        let w = vec![ent(
            "T",
            "t1",
            &[("f", Int(i64::MAX)), ("g", Int(i64::MIN + 1))],
        )];
        let outcome = try_sql(&compiled, &facts_jsonl(&w, "M", false));
        match inv {
            // `2 * count` is tiny; sum of one value fits.
            "assert 2 * count(t: T) > 0" | "assert sum(t.f for t: T) > 0" => {
                assert_eq!(outcome, Ok(true), "{inv}")
            }
            _ => assert!(
                outcome.as_ref().is_err_and(|e| e.contains(OVERFLOW)),
                "{inv}: {outcome:?}"
            ),
        }
    }
}

/// `Int` facts must be exactly an `i64`: anything else is a data-quality `ERROR` on the rules over
/// the entity's metamodel (never a silent REAL/NULL), so the runner never sees a value Z3's
/// `[i64::MIN, i64::MAX]` axiom excludes.
#[test]
fn projection_rejects_non_i64_int_facts() {
    for (label, raw) in [
        ("above i64::MAX", "9223372036854775808"),
        ("below i64::MIN", "-9223372036854775809"),
        ("huge", "100000000000000000000"),
        ("fraction", "1.5"),
        ("float spelling of an integer", "2.0"),
        ("exponent", "1e3"),
        ("string", "\"7\""),
        ("bool", "true"),
    ] {
        let line = format!(
            r#"{{"kind":"entity","id":"u1","type":"M.U","attrs":{{"n":{raw},"name":"u1","status":"Active"}},"source_file":"matrix","line":1}}"#
        );
        let mut store = FactStore::open_in_memory().unwrap();
        if ingest_jsonl(&mut store, Cursor::new(line), "matrix", "facts.jsonl").is_err() {
            // Rejected even earlier (at ingestion): equally fail-closed.
            continue;
        }
        let compiled = compile_rule("assert forall u: U where u.n >= 0");
        let (binder, _) = resolve_binder("binder none { }");
        let proj = project_binder_to_sqlite(&mut store, &compiled.env, &binder).unwrap();
        assert!(
            proj.data_quality_errors
                .iter()
                .any(|g| g.canonical_type == "M.U" && g.field == "n"),
            "{label} ({raw}) must be a data-quality error: {:?}",
            proj.data_quality_errors
        );
    }
    // The extremes themselves are valid.
    for raw in ["9223372036854775807", "-9223372036854775808"] {
        let line = format!(
            r#"{{"kind":"entity","id":"u1","type":"M.U","attrs":{{"n":{raw},"name":"u1","status":"Active"}},"source_file":"matrix","line":1}}"#
        );
        let mut store = FactStore::open_in_memory().unwrap();
        ingest_jsonl(&mut store, Cursor::new(line), "matrix", "facts.jsonl").unwrap();
        let compiled = compile_rule("assert forall u: U where u.n >= 0");
        let (binder, _) = resolve_binder("binder none { }");
        let proj = project_binder_to_sqlite(&mut store, &compiled.env, &binder).unwrap();
        assert!(proj.data_quality_errors.is_empty(), "{raw}");
    }
}

/// Z3 bounds every `Int` attribute to `i64`: a world whose attribute lies outside is not a world
/// the runner can see, so it does not exist for the solver either.
#[test]
fn smt_int_attributes_are_bounded_to_i64() {
    if !require_z3() {
        return;
    }
    for (cond, expect) in [
        (
            "exists t: T where (has(t.f) and t.f > 9223372036854775807)",
            false,
        ),
        (
            "exists t: T where (has(t.f) and t.f < -9223372036854775807 and t.f != -9223372036854775807)",
            true,
        ),
        (
            "exists t: T where (has(t.f) and t.f == 9223372036854775807)",
            true,
        ),
        // Intermediate arithmetic is unbounded (the intentional difference): `f + 1` may exceed i64.
        (
            "exists t: T where (has(t.f) and t.f + 1 > 9223372036854775807)",
            true,
        ),
    ] {
        let compiled = compile_rule(&format!("assert {cond}"));
        // One named `T` (no `f`) plus one free slot that the witness may occupy.
        let text = "scenario w on M expect pass {\n  T t1 {  }\n}\n";
        let file = parse_file("scenario.siv", text).unwrap();
        let Declaration::Scenario(sc) = &file.declarations[0] else {
            unreachable!()
        };
        let cfg = SolverConfig {
            scope: 2,
            ..Default::default()
        };
        let res = check_can_exist(&compiled.merged, sc, &cfg).unwrap();
        assert!(!res.inconclusive);
        assert_eq!(res.can_exist, expect, "`{cond}`");
    }
}

/// Binder filters only support what `eval_attr_filter` implements (attribute comparisons, boolean
/// connectives, `has()`, `in [..]`, `+`/`-`/scaling on Int); everything else is rejected by the
/// typechecker with a diagnostic naming the construct, instead of silently evaluating to `false`
/// (which made `not exists ...` match every entity).
#[test]
fn filters_reject_constructs_the_evaluator_cannot_run() {
    for (cond, construct) in [
        ("exists u: U where u.n > 0", "'exists' quantifier"),
        ("forall u: U where u.n > 0", "'forall' quantifier"),
        ("not exists u: U where u.n > 0", "'exists' quantifier"),
        ("count(u: U) == 0", "'count'"),
        ("sum(u.n for u: U) == 0", "'sum' aggregate"),
        ("acyclic(calls)", "'acyclic'"),
        ("not acyclic(calls)", "'acyclic'"),
        ("t.link(t)", "relation atom 't.link(..)'"),
        ("t.reaches(t)", "'reaches'"),
        ("f in []", "empty list literal is not allowed"),
        ("f > 0 implies f > 1", "'implies'"),
        ("f", "attribute 'f' used as a condition"),
    ] {
        for form in [FilterForm::BindWhere, FilterForm::OverrideExclude] {
            let binder_body = match form {
                FilterForm::BindWhere => format!("bind sel: raw.T where {cond} as M.T"),
                FilterForm::OverrideExclude => format!(
                    "bind sel: raw.T as M.T\n  override b.sel {{\n    exclude where {cond}\n    because \"matrix\"\n  }}"
                ),
            };
            let binder_src = format!("{MM}\nbinder b {{\n  {binder_body}\n}}\n");
            let file = parse_file("b.siv", &binder_src)
                .unwrap_or_else(|e| panic!("`{cond}` no longer parses in a binder filter: {e}"));
            let err = typecheck_files(std::slice::from_ref(&file))
                .expect_err(&format!("`{cond}` must be rejected in a {form:?} filter"))
                .to_string();
            assert!(
                err.contains(construct),
                "`{cond}` ({form:?}): diagnostic must name `{construct}`: {err}"
            );
        }
    }
    // The evaluator itself refuses them too (rather than answering `false`), so a filter that
    // skipped the typechecker can never match everything through `not`.
    let env = compile_rule("assert acyclic(calls)").env;
    for cond in [
        "not exists u: U where u.n > 0",
        "not acyclic(calls)",
        "f in []",
    ] {
        let src = format!("{MM}\nbinder b {{\n  bind sel: raw.T where {cond} as M.T\n}}\n");
        let file = parse_file("b.siv", &src).unwrap();
        let Declaration::Binder(b) = &file.declarations[1] else {
            panic!("binder");
        };
        let siv_ir::ast::BinderItem::Bind(bi) = &b.items[0] else {
            panic!("bind");
        };
        let attrs = BTreeMap::from([("f".to_string(), serde_json::json!(1))]);
        assert!(
            siv_runner::eval_attr_filter(&env, bi.filter.as_ref().unwrap(), &attrs).is_err(),
            "`{cond}` must be an evaluation error, not `false`"
        );
    }
}

/// What filters do support keeps working in both filter forms (the scalar cases above run every
/// supported construct through the filter arm; this one pins the shapes D4 must not reject).
#[test]
fn filters_still_accept_the_supported_constructs() {
    let w = [ent("T", "t1", &[("f", Int(1))]), ent("T", "t2", &[])];
    for (cond, expect) in [
        ("f == 1", vec!["t1"]),
        ("f in [1, 2]", vec!["t1"]),
        ("has(t.f) == false", vec!["t2"]),
        ("has(t.f) == true", vec!["t1"]),
        ("not has(t.f)", vec!["t2"]),
        ("f + 1 == 2 or has(t.g)", vec!["t1"]),
        ("true", vec!["t1", "t2"]),
    ] {
        let got = run_filter(FilterForm::BindWhere, cond, &w);
        let expect: BTreeSet<String> = expect.into_iter().map(String::from).collect();
        assert_eq!(got, expect, "`{cond}`");
    }
}

// ---------------------------------------------------------------------------------------------
// Table hygiene
// ---------------------------------------------------------------------------------------------

/// Every world is rendered twice (scenario text for SMT, JSONL for SQL and filters). They must
/// describe the same facts, with the scenario lowering of `siv-l2` as the independent referee.
#[test]
fn world_renderings_agree() {
    use siv_ir::fact::FactRecord;

    fn normalize(records: Vec<FactRecord>) -> BTreeSet<String> {
        records
            .into_iter()
            .map(|r| match r {
                FactRecord::Entity {
                    id,
                    fact_type,
                    attrs,
                    ..
                } => {
                    let attrs: BTreeMap<_, _> =
                        attrs.into_iter().filter(|(_, v)| !v.is_null()).collect();
                    format!("entity {id} {fact_type} {attrs:?}")
                }
                FactRecord::Relation { name, from, to, .. } => {
                    format!("relation {name} {from} {to:?}")
                }
                FactRecord::Header { .. } => String::new(),
            })
            .collect()
    }

    let env = compile_rule("assert acyclic(calls)").env;
    let mut worlds: Vec<(String, Vec<Item>)> = Vec::new();
    for case in scalar_cases() {
        for sample in &case.samples {
            worlds.push((
                format!("{} [{}]", case.name, sample.label),
                vec![ent("T", "t1", &sample.attrs)],
            ));
        }
    }
    for case in world_cases() {
        worlds.push((case.name.to_string(), case.world.clone()));
    }
    for (label, w) in worlds {
        let text = scenario_text(&w, true);
        let file = parse_file("scenario.siv", &text).unwrap_or_else(|e| panic!("{label}: {e}"));
        let Declaration::Scenario(sc) = &file.declarations[0] else {
            panic!("{label}: expected scenario");
        };
        let lowered = siv_l2::scenario_to_facts(&env, sc)
            .unwrap_or_else(|e| panic!("{label}: scenario lowering failed: {e}"));
        let (mine, _) = parse_jsonl(Cursor::new(facts_jsonl(&w, "M", true))).unwrap();
        assert_eq!(
            normalize(mine),
            normalize(lowered),
            "{label}: JSONL and scenario renderings describe different facts"
        );
    }
}

#[test]
fn matrix_tables_are_well_formed() {
    let scalars = scalar_cases();
    let worlds = world_cases();

    let mut names = BTreeSet::new();
    for n in scalars
        .iter()
        .map(|c| c.name)
        .chain(worlds.iter().map(|c| c.name))
    {
        assert!(names.insert(n), "duplicate case name `{n}`");
    }
    assert!(scalars.iter().all(|c| !c.samples.is_empty()));

    // The tables must exercise both outcomes, otherwise a constant engine would pass.
    let sample_truths: BTreeSet<bool> = scalars
        .iter()
        .flat_map(|c| c.samples.iter().map(|s| s.expect))
        .collect();
    let world_truths: BTreeSet<bool> = worlds.iter().map(|c| c.expect).collect();
    assert_eq!(sample_truths.len(), 2);
    assert_eq!(world_truths.len(), 2);

    // Every pinned divergence names its issue id and genuinely disagrees with the expectation.
    for c in &scalars {
        for s in &c.samples {
            for k in &s.known {
                assert_ne!(k.actual, s.expect, "{} [{}]", c.name, s.label);
                assert!(k.issue.starts_with('D'), "{} [{}]", c.name, s.label);
            }
        }
    }
}

// A single graph can visit the overflowing row before or after a decisive
// witness. Neither insertion order nor the selected SQLite plan is policy.
#[test]
fn overflow_only_blocks_when_the_formula_is_undecided() {
    use siv_ir::verdict::CoverageKind;
    for (bad, good) in [("a", "z"), ("z", "a")] {
        for reverse in [false, true] {
            for (inv, outcome) in [
                (
                    "for u: U when u.n + 1 > 0 assert u.n > 0",
                    VerdictStatus::Pass,
                ),
                (
                    "for u: U when u.n + 1 > 0 assert u.n < 0",
                    VerdictStatus::Error,
                ),
                (
                    "assert exists u: U where ((u.n + 1 < 0) or u.n == 2)",
                    VerdictStatus::Pass,
                ),
                (
                    "assert forall u: U where (u.n + 1 > 0 and u.n != 2)",
                    VerdictStatus::Fail,
                ),
                (
                    "assert exists u: U where (u.n + 1 > 0 and u.n != 2)",
                    VerdictStatus::Error,
                ),
                (
                    "assert exists u: U where (u.n + 1 > 0 or u.n > 0)",
                    VerdictStatus::Pass,
                ),
                (
                    "assert sum(u.n for u: U) > 0 or count(x: U where x.n + 1 > 0) == 1",
                    VerdictStatus::Error,
                ),
                (
                    "for x: U when (exists u: U where u.n + 1 > 0) assert x.n > 10",
                    VerdictStatus::Fail,
                ),
                ("assert exists u: U where u.n + 1 > 0", VerdictStatus::Pass),
                ("assert forall u: U where u.n + 1 < 0", VerdictStatus::Fail),
                (
                    "assert not (exists u: U where u.n + 1 > 0)",
                    VerdictStatus::Fail,
                ),
                (
                    "for x: U assert exists u: U where u.n + 1 > 0",
                    VerdictStatus::Pass,
                ),
                ("assert exists u: U where u.n + 1 < 0", VerdictStatus::Error),
                ("assert forall u: U where u.n + 1 > 0", VerdictStatus::Error),
                (
                    "assert exists u: U where 2 * u.n - 1 > 0",
                    VerdictStatus::Pass,
                ),
                (
                    "assert exists u: U where (u.n + 1 > 0 and u.n < 0)",
                    VerdictStatus::Fail,
                ),
                (
                    "assert forall u: U where (u.n + 1 < 0 or u.n > 0)",
                    VerdictStatus::Pass,
                ),
                (
                    "assert forall u: U where (u.n + 1 > 0 implies u.n > 0)",
                    VerdictStatus::Pass,
                ),
                (
                    "assert sum(u.n for u: U) > 0 or count(x: U) == 2",
                    VerdictStatus::Pass,
                ),
                (
                    "assert count(u: U where u.n + 1 > 0) == 1",
                    VerdictStatus::Error,
                ),
                ("assert max(u.n + 1 for u: U) == 3", VerdictStatus::Error),
                ("assert min(u.n + 1 for u: U) == 3", VerdictStatus::Error),
                (
                    "for u: U when u.n < 5 assert u.n + 1 == 3",
                    VerdictStatus::Pass,
                ),
                (
                    "for u: U when u.n > 5 assert u.n + 1 > 0",
                    VerdictStatus::Error,
                ),
            ] {
                let compiled = compile_rule(inv);
                let mut store =
                    load_facts(&facts_jsonl(&[u(bad, i64::MAX), u(good, 2)], "M", false));
                let (binder, _) = resolve_binder("binder none { }");
                project_binder_to_sqlite(&mut store, &compiled.env, &binder).unwrap();
                let conn = store.connection();
                if reverse {
                    conn.execute_batch("CREATE INDEX by_type_desc ON mm_members(canonical_type, entity_id DESC); PRAGMA reverse_unordered_selects=ON;").unwrap();
                }
                let verdict =
                    eval_declarative_rule(conn, &compiled.merged, &compiled.merged.rules[0], "s")
                        .unwrap();
                assert_eq!(
                    verdict.status, outcome,
                    "{inv} {bad} reverse={reverse}: {verdict:?}"
                );
                if outcome == VerdictStatus::Error {
                    assert_eq!(
                        verdict.error.unwrap().kind,
                        siv_ir::verdict::ErrorKind::IntegerOverflow
                    );
                } else if inv == "assert exists u: U where u.n + 1 > 0" {
                    assert_eq!(verdict.coverage_kind, CoverageKind::Unknown);
                    assert_eq!(verdict.entities_evaluated, None);
                }
            }
        }
    }
}

#[test]
fn absent_optional_is_false_even_during_overflow_recovery() {
    let world = [u("a", i64::MAX), tf("b", &[])];
    for (condition, expected) in [
        ("not (exists t: T where (has(t.f) and t.f == 0))", Ok(true)),
        ("exists t: T where (has(t.f) and t.f != 0)", Err(())),
    ] {
        let inv = format!("assert (exists u: U where u.n + 1 > 0) or ({condition})");
        let actual = try_sql(&compile_rule(&inv), &facts_jsonl(&world, "M", false));
        assert_eq!(
            actual.as_ref().copied().map_err(|_| ()),
            expected,
            "{inv}: {actual:?}"
        );
    }
}

#[test]
fn outer_only_aggregate_arguments_still_reduce_the_inner_rows() {
    let one = facts_jsonl(&[u("a", i64::MAX), tf("b", &[])], "M", false);
    let two = facts_jsonl(&[u("a", i64::MAX), tf("b", &[]), tf("c", &[])], "M", false);
    let empty = facts_jsonl(&[u("a", i64::MAX)], "M", false);
    for body in [
        "count(t: T where u.n > 0)",
        "sum(u.n - 9223372036854775806 for t: T)",
    ] {
        for guard in ["", "(u.n + 1 > 0) or "] {
            for (data, count) in [(&empty, 0), (&one, 1), (&two, 2)] {
                let inv = format!("for u: U assert {guard}{body} == {count}");
                assert_eq!(try_sql(&compile_rule(&inv), data), Ok(true), "{inv}");
            }
        }
    }
}

#[test]
fn decisive_links_agree_across_rules_and_filters_after_overflow() {
    let world = [tf("t1", &[("f", Int(i64::MAX))])];
    let data = facts_jsonl(&world, "M", false);
    for (cond, got) in [
        ("f + 1 > 0 or f > 0", true),
        ("f > 0 or f + 1 > 0", true),
        ("f + 1 > 0 and f < 0", false),
        ("f < 0 and f + 1 > 0", false),
        ("f + 1 < f < 0", false),
    ] {
        let inv = format!(
            "for t: T assert has(t.f) and ({})",
            cond.replace('f', "t.f")
        );
        assert_eq!(try_sql(&compile_rule(&inv), &data), Ok(got), "{inv}");
        assert_eq!(
            run_filter(FilterForm::BindWhere, cond, &world).contains("t1"),
            got,
            "{cond}"
        );
        assert_eq!(
            run_filter(FilterForm::OverrideExclude, cond, &world).contains("t1"),
            !got,
            "{cond}"
        );
    }
}

#[test]
fn absent_optional_settles_comparisons_with_an_overflowing_sibling() {
    let world = [tf("t1", &[("f", Int(i64::MAX))])];
    let data = facts_jsonl(&world, "M", false);
    for cmp in [
        "g + (f + 1) > 0",
        "(f + 1) - g > 0",
        "g != f + 1",
        "f + 1 == g",
        "g < f + 1",
        "f + 1 >= g",
    ] {
        for (negation, expected) in [("", false), ("not ", true)] {
            let cond = format!("{negation}({cmp})");
            let scoped = cmp.replace('f', "t.f").replace('g', "t.g");
            let inv = format!("for t: T assert {negation}(has(t.f) and has(t.g) and {scoped})");
            assert_eq!(try_sql(&compile_rule(&inv), &data), Ok(expected), "{inv}");
            assert_eq!(
                run_filter(FilterForm::BindWhere, &cond, &world).contains("t1"),
                expected,
                "{cond}"
            );
            assert_eq!(
                run_filter(FilterForm::OverrideExclude, &cond, &world).contains("t1"),
                !expected,
                "{cond}"
            );
        }
    }
    let inv = "assert sum(t.g for t: T where has(t.f) and t.f + 1 > 0) == 0";
    assert_eq!(try_sql(&compile_rule(inv), &data), Ok(true), "{inv}");
}

#[test]
fn guarded_scalar_predicates_agree_in_sql_and_z3() {
    let with_smt = require_z3();
    let predicates = r#"
        predicate allowed(method: String) = method in ["GET", "HEAD"]
        predicate safe(method: String, count: Int, enabled: Bool) =
            enabled and count > 0 and allowed(method)
    "#;
    let compiled = compile_with_predicates(
        predicates,
        "for t: T when has(t.s) assert has(t.b) and has(t.f) and safe(t.s, t.f + 1, t.b)",
    );
    use V::{Bool, Int, Str};
    let cases: &[(Attrs, bool)] = &[
        (&[], true),
        (&[("s", Str("GET")), ("b", Bool(true))], false),
        (
            &[("s", Str("HEAD")), ("b", Bool(true)), ("f", Int(0))],
            true,
        ),
        (
            &[("s", Str("HEAD")), ("b", Bool(false)), ("f", Int(0))],
            false,
        ),
        (
            &[("s", Str("GET")), ("b", Bool(true)), ("f", Int(-1))],
            false,
        ),
        (
            &[("s", Str("PUT")), ("b", Bool(true)), ("f", Int(1))],
            false,
        ),
    ];
    for &(attrs, expected) in cases {
        let w = [ent("T", "t1", attrs)];
        assert_eq!(
            try_sql(&compiled, &facts_jsonl(&w, "M", false)),
            Ok(expected),
            "{w:?}"
        );
        if with_smt {
            assert_eq!(run_smt(&compiled, &w, expected), expected, "{w:?}");
        }
    }
}

#[test]
fn boolean_membership_of_text_formulas_agrees_in_sql_and_z3() {
    let with_smt = require_z3();
    for (list, matches, misses) in [
        ("[true]", true, false),
        ("[false]", false, true),
        ("[false, true]", true, true),
    ] {
        let compiled = compile_with_predicates(
            &format!("predicate accepted(ok: Bool) = ok in {list}"),
            r#"for n: Node assert accepted(starts_with(n.name, "π"))"#,
        );
        for (name, expected) in [("π-test", matches), ("test-π", misses)] {
            let world = [ent("Node", "n1", &[("name", V::Str(name))])];
            assert_eq!(
                try_sql(&compiled, &facts_jsonl(&world, "M", false)),
                Ok(expected),
                "{name}: {list}"
            );
            if with_smt {
                assert_eq!(
                    run_smt(&compiled, &world, expected),
                    expected,
                    "{name}: {list}"
                );
            }
        }
    }
}
