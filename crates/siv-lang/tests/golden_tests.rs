//! Golden tests: `.siv` source -> typecheck -> `lower_rule` -> `CoreFormula` printed with its
//! canonical `Display` -> compared with a checked-in `.core.txt` file.
//!
//! They pin the lowered output so that refactors of name resolution / lowering can prove
//! "lowered output unchanged". Regenerate the expected files after an intentional change with
//!
//!     SIV_BLESS=1 cargo test -p siv-lang --test golden_tests
//!
//! and review the resulting diff like any other code change.
//!
//! Inputs:
//! * `tests/golden/cases/*.siv`  -> `tests/golden/cases/*.core.txt` (self-contained cases)
//! * the real rule packages under `examples/` -> `tests/golden/<name>.core.txt`
//!
//! The same sources also feed the `print -> parse` round-trip tests of the surface printer
//! (`Display for Expr`).

use siv_ir::Span;
use siv_ir::ast::*;
use siv_lang::{lower_rule, parse_file, resolve_params, typecheck_files};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn blessing() -> bool {
    std::env::var_os("SIV_BLESS").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Sorted `*.siv` files directly inside `dir` (empty if the directory does not exist).
fn siv_files_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "siv"))
        .collect();
    files.sort();
    files
}

/// Every `*.siv` file below `dir`, sorted.
fn siv_files_recursive(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| e == "siv") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn load(path: &Path, display_root: &Path) -> SivFile {
    let src = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let display = path
        .strip_prefix(display_root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    parse_file(&display, &src).unwrap_or_else(|e| panic!("parse {display}: {e}"))
}

/// Typechecks `files` together and prints the lowered core formula of every rule.
///
/// Each rule is lowered once with its default parameters (skipped when a parameter has no
/// default); each `use` of a rule in a `ruleset` that overrides parameters (or that supplies a
/// parameter without default) is lowered again with those overrides.
fn render(files: &[SivFile]) -> String {
    let env = typecheck_files(files).unwrap_or_else(|e| panic!("typecheck: {e}"));

    let mut uses: Vec<(String, &UseItem)> = Vec::new();
    for f in files {
        for d in &f.declarations {
            if let Declaration::Ruleset(rs) = d {
                for u in &rs.uses {
                    uses.push((rs.name.clone(), u));
                }
            }
        }
    }

    let mut out = String::new();
    for f in files {
        for d in &f.declarations {
            let Declaration::Rule(rule) = d else { continue };
            let name = rule.name.as_dotted();
            if rule.params.iter().all(|p| p.default.is_some()) {
                render_instance(
                    &mut out,
                    &env,
                    rule,
                    &format!("rule {name}"),
                    &HashMap::new(),
                );
            }
            for (ruleset, u) in uses.iter().filter(|(_, u)| u.rule.as_dotted() == name) {
                let overrides: HashMap<String, Literal> = u
                    .args
                    .iter()
                    .map(|(k, v, _)| (k.clone(), v.clone()))
                    .collect();
                if overrides.is_empty() && rule.params.iter().all(|p| p.default.is_some()) {
                    continue; // identical to the default instance above
                }
                let mut keys: Vec<&String> = overrides.keys().collect();
                keys.sort();
                let args = keys
                    .iter()
                    .map(|k| format!("{k}: {}", overrides[*k]))
                    .collect::<Vec<_>>()
                    .join(", ");
                render_instance(
                    &mut out,
                    &env,
                    rule,
                    &format!("rule {name}  [use in ruleset {ruleset}({args})]"),
                    &overrides,
                );
            }
        }
    }
    out
}

fn render_instance(
    out: &mut String,
    env: &siv_lang::TypeEnv,
    rule: &RuleDecl,
    header: &str,
    overrides: &HashMap<String, Literal>,
) {
    writeln!(out, "{header}").unwrap();
    match resolve_params(rule, overrides) {
        Ok(params) if !rule.params.is_empty() => {
            let list = rule
                .params
                .iter()
                .map(|p| format!("{} = {}", p.name, params[&p.name]))
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(out, "  params: {list}").unwrap();
        }
        _ => {}
    }
    match lower_rule(env, rule, overrides) {
        Ok(core) => writeln!(out, "  core: {}", core.formula()).unwrap(),
        Err(e) => writeln!(out, "  error: {e}").unwrap(),
    }
    out.push('\n');
}

/// Compares `actual` with the checked-in file (or rewrites it under `SIV_BLESS=1`).
/// Returns a human-readable failure description on mismatch.
fn check_golden(expected_path: &Path, actual: &str) -> Result<(), String> {
    if blessing() {
        fs::create_dir_all(expected_path.parent().unwrap()).unwrap();
        if fs::read_to_string(expected_path).ok().as_deref() != Some(actual) {
            fs::write(expected_path, actual).unwrap();
            eprintln!("blessed {}", expected_path.display());
        }
        return Ok(());
    }
    let rel = expected_path
        .strip_prefix(env!("CARGO_MANIFEST_DIR"))
        .unwrap_or(expected_path)
        .display();
    let expected = fs::read_to_string(expected_path).map_err(|_| {
        format!("{rel}: expected file is missing; create it with SIV_BLESS=1 cargo test -p siv-lang --test golden_tests")
    })?;
    if expected == actual {
        return Ok(());
    }
    Err(format!(
        "{rel}: lowered output differs from the golden file.\n{}\nIf the change is intended, run SIV_BLESS=1 cargo test -p siv-lang --test golden_tests and review the diff.",
        line_diff(&expected, actual)
    ))
}

/// Minimal line-oriented diff: the first differing line and its neighbourhood.
fn line_diff(expected: &str, actual: &str) -> String {
    let e: Vec<&str> = expected.lines().collect();
    let a: Vec<&str> = actual.lines().collect();
    let first = (0..e.len().max(a.len()))
        .find(|&i| e.get(i) != a.get(i))
        .unwrap_or(0);
    let mut out = format!("first difference at line {}:\n", first + 1);
    for i in first..(first + 3).min(e.len().max(a.len())) {
        if e.get(i) != a.get(i) {
            writeln!(out, "  - {}", e.get(i).copied().unwrap_or("<missing>")).unwrap();
            writeln!(out, "  + {}", a.get(i).copied().unwrap_or("<missing>")).unwrap();
        }
    }
    if e.len() != a.len() {
        writeln!(out, "  (expected {} lines, got {})", e.len(), a.len()).unwrap();
    }
    out
}

fn report(failures: Vec<String>) {
    assert!(failures.is_empty(), "\n{}\n", failures.join("\n\n"));
}

// ---------------------------------------------------------------------------
// Golden cases
// ---------------------------------------------------------------------------

#[test]
fn golden_cases() {
    let cases_dir = golden_dir().join("cases");
    let inputs = siv_files_in(&cases_dir);
    assert!(
        !inputs.is_empty(),
        "no golden cases found in {}",
        cases_dir.display()
    );

    let mut failures = Vec::new();
    for input in &inputs {
        let file = load(input, &cases_dir);
        let actual = render(std::slice::from_ref(&file));
        let expected = input.with_extension("core.txt");
        if let Err(e) = check_golden(&expected, &actual) {
            failures.push(e);
        }
    }

    // A `.core.txt` without a `.siv` input is a stale golden file.
    for entry in fs::read_dir(&cases_dir).unwrap() {
        let p = entry.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if let Some(stem) = name.strip_suffix(".core.txt")
            && !cases_dir.join(format!("{stem}.siv")).exists()
        {
            failures.push(format!(
                "{name}: stale golden file without a matching .siv case"
            ));
        }
    }
    report(failures);
}

/// Real rule packages: metamodels and rules of every golden-set package, lowered with the
/// parameter overrides of the project's `ruleset.siv`.
#[test]
fn golden_set_packages() {
    let root = repo_root().join("examples/golden-set");
    let mut paths = Vec::new();
    let mut packages: Vec<PathBuf> = fs::read_dir(root.join("packages"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    packages.sort();
    for pkg in &packages {
        paths.extend(
            siv_files_in(pkg)
                .into_iter()
                .filter(|p| p.file_name().is_some_and(|n| n == "metamodel.siv")),
        );
        paths.extend(siv_files_in(&pkg.join("rules")));
    }
    paths.push(root.join("project/siv/ruleset.siv"));

    let files: Vec<SivFile> = paths.iter().map(|p| load(p, &root)).collect();
    let actual = render(&files);
    assert!(
        actual.matches("rule ").count() >= 4,
        "the golden set should contribute at least its four rules"
    );
    report(
        check_golden(&golden_dir().join("golden_set.core.txt"), &actual)
            .err()
            .into_iter()
            .collect(),
    );
}

/// The second example package (`reaches ... avoiding` over subsets).
#[test]
fn golden_no_io_in_tx_example() {
    let root = repo_root().join("examples/no-io-in-tx");
    let mut paths = vec![root.join("metamodel.siv")];
    paths.extend(siv_files_in(&root.join("rules")));
    let files: Vec<SivFile> = paths.iter().map(|p| load(p, &root)).collect();
    let actual = render(&files);
    report(
        check_golden(&golden_dir().join("no_io_in_tx.core.txt"), &actual)
            .err()
            .into_iter()
            .collect(),
    );
}

// ---------------------------------------------------------------------------
// Round trip: parse(print(e)) == e (ignoring spans)
// ---------------------------------------------------------------------------

/// Every expression that appears in a declaration (rule guards/bodies, predicates, binder
/// filters/exclusions, exceptions).
fn exprs_of(file: &SivFile) -> Vec<&Expr> {
    let mut out = Vec::new();
    for d in &file.declarations {
        match d {
            Declaration::Predicate(p) => out.push(&p.body),
            Declaration::Rule(r) => {
                out.extend(r.invariant.when.as_ref());
                out.push(&r.invariant.body);
            }
            Declaration::Binder(b) => {
                for item in &b.items {
                    match item {
                        BinderItem::Override(o) => out.push(&o.exclude_where),
                        BinderItem::Bind(bind) => out.extend(bind.filter.as_ref()),
                        BinderItem::Import(_)
                        | BinderItem::BindRelation(_)
                        | BinderItem::Unclassified(_) => {}
                    }
                }
            }
            Declaration::Exceptions(x) => {
                for item in &x.items {
                    out.extend(item.source_filter.as_ref());
                    out.extend(item.when.as_ref());
                }
            }
            Declaration::Metamodel(_)
            | Declaration::OpaqueRule(_)
            | Declaration::Ruleset(_)
            | Declaration::Scenario(_)
            | Declaration::Governance(_) => {}
        }
    }
    out
}

/// Prints `e`, re-parses the text as a predicate body and returns the re-parsed expression.
fn reparse(e: &Expr) -> Result<Expr, String> {
    let text = e.to_string();
    let src = format!("predicate rt() = {text}\n");
    let file = parse_file("roundtrip.siv", &src).map_err(|err| format!("{text}\n  -> {err}"))?;
    match file.declarations.into_iter().next() {
        Some(Declaration::Predicate(p)) => Ok(p.body),
        _ => Err(format!("{text}\n  -> no predicate parsed")),
    }
}

fn check_roundtrip(e: &Expr) -> Result<(), String> {
    let back = reparse(e)?;
    if back.structural_key() != e.structural_key() {
        return Err(format!(
            "round trip changed the expression\n  printed:  {e}\n  original: {}\n  reparsed: {}",
            e.structural_key(),
            back.structural_key()
        ));
    }
    if back.to_string() != e.to_string() {
        return Err(format!("printing is not idempotent: {e} vs {back}"));
    }
    Ok(())
}

#[test]
fn printed_fixture_expressions_reparse_to_the_same_ast() {
    let mut paths = siv_files_in(&golden_dir().join("cases"));
    paths.extend(siv_files_recursive(&repo_root().join("examples")));
    let mut failures = Vec::new();
    let mut checked = 0;
    for p in &paths {
        let file = load(p, &repo_root());
        for e in exprs_of(&file) {
            checked += 1;
            if let Err(err) = check_roundtrip(e) {
                failures.push(format!("{}: {err}", p.display()));
            }
        }
    }
    assert!(
        checked > 50,
        "expected many fixture expressions, saw {checked}"
    );
    report(failures);
}

/// Hand-written expressions aimed at precedence and associativity corner cases. The text is
/// parsed, printed, and parsed again.
#[test]
fn printed_adversarial_expressions_reparse_to_the_same_ast() {
    let cases = [
        // boolean structure
        "(a or b) and c",
        "a or (b and c)",
        "a or b or c",
        "a or (b or c)",
        "(a and b) and c",
        "a and (b and c)",
        "not (a and b)",
        "not not a",
        "(not a) and b",
        "not a == b",
        "(not a) == b",
        // `implies`: lowest precedence, right-associative
        "a implies b implies c",
        "(a implies b) implies c",
        "a or b implies c and d",
        "a or (b implies c)",
        "not (a implies b)",
        "(exists x: T where p implies q) implies r",
        "exists x: T where (p implies q)",
        // non-tail quantifiers need parentheses, compound bodies require explicit scope
        "forall x: T where (a or b)",
        "(forall x: T where a) or b",
        "a or forall x: T where (b or c)",
        "(a or forall x: T where b) or c",
        "a and (exists x: T where b) and c",
        "not exists x: T where p(x)",
        "(not exists x: T where p(x)) and q",
        "forall x: T, y: U.V where exists z: W where x.f == z.g",
        "(forall x: T where a) == (exists y: U where b)",
        // comparisons
        "a < b < c",
        "(a < b) < c",
        "a == (b == c)",
        "a in [1, 2, -3] and b in [\"x.y\", \"z\"] and c in [A.B, true]",
        "a in []",
        // arithmetic
        "a - (b - c) == 0",
        "a - b - c == 0",
        "a + (b + c) == 0",
        "a - (b + c) == 0",
        "2 * x + -3 * y - -4 > 0",
        "2 * (x + y) > 0",
        "2 * (3 * x) > 0",
        "x - -3 > 0",
        "x + (-3) > 0",
        "x.f + 1 == y.g - 1",
        // aggregates
        "count(x: T) + 1 == 2",
        "count(x: T where a or b) == 1",
        "count(x: T where forall y: U where p(x, y)) == 1",
        "sum(2 * x.f + 1 for x: T where x.g > 0) >= max(y.h for y: U)",
        "sum((x.f + 1) for x: T) > min(y.h for y: U where y.k)",
        // calls, relations, has, acyclic, enum refs, strings
        "p(x) and q.r(y, z)",
        "x.reaches(y, via: calls, avoiding: Auth)",
        "x.reaches(y, via: M.calls)",
        "pkg.pred.deep(x, y)",
        "has(x.f) == has(y.g)",
        "acyclic(calls) and acyclic(M.calls)",
        "x.f == M.Color.Red",
        "x.f == Color.Red",
        "x.f == \"a.b\\\"c\\\\d\\n\\t\\r\"",
        "x.f != \"\"",
        // arguments are full expressions
        "p(a or b, not c, forall x: T where q(x))",
        "p(n: a and b, m: (forall x: T where q(x)))",
    ];
    let mut failures = Vec::new();
    for text in cases {
        let src = format!("predicate rt() = {text}\n");
        let file = match parse_file("adversarial.siv", &src) {
            Ok(f) => f,
            Err(e) => {
                failures.push(format!("{text}: input does not parse: {e}"));
                continue;
            }
        };
        let Some(Declaration::Predicate(p)) = file.declarations.first() else {
            unreachable!()
        };
        if let Err(e) = check_roundtrip(&p.body) {
            failures.push(format!("{text}: {e}"));
        }
    }
    report(failures);
}

// --- Randomly generated ASTs (deterministic seed) ---

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}

const IDENTS: &[&str] = &["a", "b", "c", "x1", "y_2", "Foo", "bar"];

fn qi(rng: &mut Rng, min_parts: usize) -> QualIdent {
    let n = min_parts + rng.below(2);
    qi_n(rng, n)
}

fn qi_n(rng: &mut Rng, n: usize) -> QualIdent {
    let parts = (0..n).map(|_| rng.pick(IDENTS).to_string()).collect();
    QualIdent::new(parts, Span::default())
}

fn var_decl(rng: &mut Rng) -> VarDecl {
    VarDecl {
        name: rng.pick(IDENTS).to_string(),
        ty: qi(rng, 1),
        span: Span::default(),
    }
}

fn literal(rng: &mut Rng, in_list: bool) -> Literal {
    match rng.below(4) {
        0 => Literal::String(
            [
                "",
                "a.b",
                "q\"uote",
                "back\\slash",
                "nl\nx",
                "t\tr\r",
                "M.Color.Red",
            ][rng.below(7)]
            .to_string(),
        ),
        1 => Literal::Int(rng.below(7) as i64 - 3),
        2 => Literal::Bool(rng.below(2) == 0),
        // In expression position, 1/2-part names parse as variables/field accesses.
        _ => Literal::EnumRef(qi(rng, if in_list { 1 } else { 3 })),
    }
}

fn args(rng: &mut Rng, depth: u32) -> Vec<Arg> {
    (0..rng.below(3))
        .map(|_| Arg {
            name: (rng.below(3) == 0).then(|| rng.pick(IDENTS).to_string()),
            value: gen_expr(rng, depth),
            span: Span::default(),
        })
        .collect()
}

fn mk(kind: ExprKind) -> Expr {
    Expr {
        kind,
        span: Span::default(),
    }
}

fn boxed(rng: &mut Rng, depth: u32) -> Box<Expr> {
    Box::new(gen_expr(rng, depth))
}

fn gen_expr(rng: &mut Rng, depth: u32) -> Expr {
    let d = depth.saturating_sub(1);
    let choice = if depth == 0 {
        14 + rng.below(5)
    } else {
        rng.below(20)
    };
    mk(match choice {
        19 => ExprKind::Implies(boxed(rng, d), boxed(rng, d)),
        0 => ExprKind::Or(boxed(rng, d), boxed(rng, d)),
        1 => ExprKind::And(boxed(rng, d), boxed(rng, d)),
        2 => ExprKind::Not(boxed(rng, d)),
        3 | 4 => ExprKind::Quant {
            kind: if rng.below(2) == 0 {
                QuantKind::Forall
            } else {
                QuantKind::Exists
            },
            vars: (0..1 + rng.below(2)).map(|_| var_decl(rng)).collect(),
            body: boxed(rng, d),
        },
        5 | 6 => {
            let ops = [
                CmpOp::Eq,
                CmpOp::Ne,
                CmpOp::Lt,
                CmpOp::Le,
                CmpOp::Gt,
                CmpOp::Ge,
                CmpOp::In,
            ];
            ExprKind::CmpChain {
                first: boxed(rng, d),
                rest: (0..1 + rng.below(2))
                    .map(|_| (ops[rng.below(ops.len())], gen_expr(rng, d)))
                    .collect(),
            }
        }
        7 | 8 => ExprKind::Arith {
            op: if rng.below(2) == 0 {
                ArithOp::Add
            } else {
                ArithOp::Sub
            },
            left: boxed(rng, d),
            right: boxed(rng, d),
        },
        9 => ExprKind::Scale {
            coeff: rng.below(9) as i64 - 4,
            expr: boxed(rng, d),
        },
        10 => ExprKind::Count {
            var: var_decl(rng),
            filter: (rng.below(2) == 0).then(|| boxed(rng, d)),
        },
        11 => ExprKind::Aggregate {
            kind: [AggKind::Sum, AggKind::Min, AggKind::Max][rng.below(3)],
            value: boxed(rng, d),
            var: var_decl(rng),
            filter: (rng.below(2) == 0).then(|| boxed(rng, d)),
        },
        12 => ExprKind::MethodCall {
            receiver: rng.pick(IDENTS).to_string(),
            method: rng.pick(IDENTS).to_string(),
            args: args(rng, d),
        },
        13 => ExprKind::Call {
            callee: {
                // Two-part callees parse as method calls.
                let n = [1, 3, 4][rng.below(3)];
                qi_n(rng, n)
            },
            args: args(rng, d),
        },
        // leaves
        14 => ExprKind::Var(rng.pick(IDENTS).to_string()),
        15 => ExprKind::FieldAccess {
            target: rng.pick(IDENTS).to_string(),
            field: rng.pick(IDENTS).to_string(),
        },
        16 => ExprKind::Has {
            target: rng.pick(IDENTS).to_string(),
            field: rng.pick(IDENTS).to_string(),
        },
        17 => ExprKind::List((0..rng.below(3)).map(|_| literal(rng, true)).collect()),
        _ => match rng.below(3) {
            0 => ExprKind::Acyclic(qi(rng, 1)),
            _ => ExprKind::Literal(literal(rng, false)),
        },
    })
}

#[test]
fn printed_random_expressions_reparse_to_the_same_ast() {
    let mut rng = Rng(0x5eed_1234_abcd_ef01);
    let mut failures = Vec::new();
    for _ in 0..20_000 {
        let e = gen_expr(&mut rng, 4);
        if let Err(err) = check_roundtrip(&e) {
            failures.push(err);
            if failures.len() >= 5 {
                break;
            }
        }
    }
    report(failures);
}
