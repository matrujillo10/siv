# `.siv` Language Specification (`v0` Implemented · `v1` Deltas Annotated)

> **Status note:** Everything documented here is implemented by the current parser/typechecker; items tagged `v1` were added after `v0`. A not-yet-implemented amendment would be marked **`[Planned: …]`**; none is outstanding at the moment.

`.siv` is a small, strongly typed, declarative language for defining **Metamodels**, **Rule Front-ends**, and **project composition (`ruleset`, `binder`, `exceptions`)**. SIV checks declarative consistency within an explicit solver scope and compares the built-in SQL and SMT results on generated worlds during certification. A timeout or an unknown solver result can leave a check inconclusive. Opaque rules use authored scenarios.

> **Note:** Dependency lists (`siv/deps.toml`), local runtime settings (`siv/runtime.toml`), and package manifests (`siv.<kind>.toml`) use **TOML**. Verification `regime` and `blind_spots` are declared per **Back-end**, not on the `.siv` Front-end.

---

## 1. Core Examples

### Metamodel (`enum`, `entity`, `subset`, `relation`)
```text
metamodel DataModel {
  enum DeletePolicy { Soft, Physical }

  entity Table {
    name: String
    schema: String
    delete_policy: DeletePolicy
  }

  entity Column {
    name: String
    indexed: Bool
  }

  entity Operation {
    name: String
  }

  // Typed subsets of an entity (an entity may belong to multiple subsets)
  subset TenantScoped of Table
  entity DataRecord { delete_policy?: DeletePolicy }
  subset PurgeEligible of DataRecord

  relation Table.has(Column)
  relation Operation.deletes(DataRecord)
}
```

### Permission to record existing violations

An ordinary rule, prohibition or opaque rule may declare `allow baseline` once in its body, alongside `summary` and `docs`. Temporal rules cannot opt into baselines. The default is off. This permission belongs to the author. It changes which findings projects can record under [monotonic baselines](../reference/baselines.md) without changing the rule’s truth conditions or test expectations.

The analyzer keeps the rule in global satisfiability, type and bound-class occupancy, and unguarded tuple checks. An eligible rule alone cannot make another rule’s explicit `when` guard unreachable. For example, a limit of 10 that permits baselines leaves a guard on scores over 10 meaningful. The guarded rule must still satisfy its own obligation under the ordinary rules that disallow baselines. The redundancy check cannot rely on an obligation that projects can baseline to prove another rule unnecessary. It still tests whether other rules that disallow baselines imply the eligible rule.

Declarative rules may qualify that permission with `allow baseline when f.complexity <= baseline.f.complexity`. Both sides refer to the same required `Int` field of the same top-level `for` variable. The right side reads the measurement stored by `baseline freeze`. This comparison is applied to an existing finding after exception handling. It cannot turn a passing rule into a failure. The stored value stays fixed until the entry is removed. See [frozen measurements](../reference/baselines.md#frozen-measurements).

### Parameterized rules and conditional assertions
```text
rule multi_tenant.require_column(column_name: String = "tenant_id") on DataModel {
  summary "Every tenant-scoped table must have the tenant identifier column"
  docs "./rules/require_column.md"

  invariant {
    for table: TenantScoped
    assert exists col: Column where (table.has(col) and col.name == column_name)
  }
}

rule multi_tenant.no_physical_delete on DataModel {
  summary "Only purge-eligible records may be physically deleted"
  docs "./rules/no_physical_delete.md"

  invariant {
    for op: Operation,
        rec: DataRecord
    when not exists allowed: PurgeEligible where allowed == rec
    forbid op.deletes(rec)
  }
}
```

### Prohibition rules

Write a `prohibition rule` when **every** tuple selected by `for` and the optional `when` violates policy. The selection is the entire invariant. For example, a project that has no physical tables satisfies this prohibition.

```text
prohibition rule policy.no_physical on DataModel {
  summary "Physical deletion is disabled"
  docs "./rules/no_physical.md"
  invariant {
    for t: Table
    when t.delete_policy == DeletePolicy.Physical
  }
}
```

To prohibit a whole group, use a single variable and omit `when`, e.g. `invariant { for t: TenantScoped }`. An explicit total prohibition allows that group to be empty. Two conditional prohibitions that together force the same group to be empty signal a conflict. A requirement that a prohibited group contain an instance also conflicts.

An ordinary guard made unreachable by an explicit prohibition can make its rule redundant. Guards that are impossible under ordinary constraints still fail.

Migrate `for x: A when P forbid true` (or `for x: A when P assert false`) by changing the declaration to `prohibition rule` and deleting `forbid true`. Keep ordinary `forbid Q` when some selected tuples can comply. An ordinary rule that contradicts its own selection fails consistency analysis. In L2 tests, demonstrate an offending tuple and a passing scenario with no matches.

#### Upgrading governed projects

A single `siv govern evaluate` invocation reads both snapshots with the same parser. Moving directly from `forbid true` to `prohibition rule` leaves no shared syntax. Use separate reviewed revisions.

1. With the previous binary, keep the ordinary rule and replace the literal `forbid true` with `assert false`. Preserve the domain, guard and rule name. Run the existing tests and governance checks and land this intermediate revision, including the equivalent package pin for each consumer.
2. With the new binary, replace the declaration with `prohibition rule` and remove `assert false`. Compare against the intermediate revision with `siv govern evaluate --against HEAD --l1` for a local, uncommitted migration. Check completeness, approval status and the candidate exit code. Test the candidate package again. Treat the intermediate version only as a readable reference for the new binary. Its ordinary assertion can fail the new consistency analysis if left active on the candidate.

If a dependency cannot supply an intermediate version, keep the previous toolchain until its publisher provides a compatible migration. A parse error provides no governance evidence.

### Temporal rules

A `temporal rule` compares the current model with one explicit previous snapshot. For example, a complexity limit of 10 can allow a previously complex function to stay level or improve. The following rule applies to paired functions. A separate policy may constrain additions.

```text
temporal rule code.ratchet on Code {
  summary "Keep existing complexity at or below the limit or previous value"
  docs "complexity.md"
  invariant {
    for f: Function
    when exists(previous.f)
    assert f.complexity <= 10 or f.complexity <= previous.f.complexity
  }
}
```

- `for f: Function` ranges over the current snapshot. `for f: previous.Function` includes previously present functions even if they have disappeared. A temporal extractor supplies one-to-one pairs and the `modified(f)` flag for each pair. For unpaired entities, `modified(f)` is false. Two equal identifiers alone establish no correspondence.
- `exists(f)` checks for a current entity. `exists(previous.f)` checks for a previous entity. One side is guaranteed by the domain. Guard a read from the opposite side with its positive existence test in `when` or earlier in the same conjunction. A test for modification alone does not grant access.
- Optional fields require their own presence test on the relevant side. For example, `when exists(previous.f) and has(previous.f.annotation)` makes `previous.f.annotation` available. A current-side guard does not prove past presence. Aggregate values retain the usual missing-value handling.
- The names `added`, `modified` and `deleted` are reserved for built-in predicates across all packages. To migrate a user predicate called `modified`, rename its declaration and its calls to `is_modified` or another descriptive name. A field such as `f.modified` can keep its name.
- `added(f)` abbreviates `not exists(previous.f)`. `deleted(f)` abbreviates `not exists(f)`. To forbid deletions, use `temporal prohibition rule` with `for f: previous.Function when deleted(f)`.
- Quantifiers and aggregates accept a previous domain. For instance, `sum(previous.f.complexity for f: previous.Function)` reads every previous function, including deletions. Historical scalar values use the `previous.` prefix. Relations describe the current model.
- Project exceptions and baselines cannot target temporal rules. Explicit baseline requests are refused and bulk freeze skips these rules. A persistent exemption for one increase could hide another increase or become unused in the next comparison. This applies to both fingerprints and predicates.
- The first top-level subject determines the finding’s file and line. If any subject comes from the previous snapshot, JSON includes `tuple_snapshots` alongside `tuple` in declaration order. For example, `["previous", "current"]` identifies a historical location. Human output marks it `[previous]`. SARIF reports that entity as a logical location with `siv.previousLocation` evidence instead of annotating the current checkout.
- The solver checks the current policy once over both snapshots. Its scope bounds the union of logical identities. One pair consumes one slot. An addition and a deletion consume two slots, even if they share a name.

### Cross-Layer Arithmetic & Multi-Metamodel Rules
```text
rule timeout_chain.ordered on ServiceBoundary {
  summary "Timeouts must strictly increase from worker to gateway to ingress"
  docs "./rules/timeout_chain.md"

  invariant {
    for worker: Worker,
        gateway: Gateway,
        ingress: Ingress
    when gateway.fronts(worker)
     and ingress.exposes(gateway)
    assert worker.timeout_ms < gateway.timeout_ms < ingress.timeout_ms
  }
}

rule deploy.safe_rolling_migrations on DataModel, DeployModel {
  summary "Rolling deployments require backward-compatible schema migrations"
  docs "./rules/safe_rolling_migrations.md"

  invariant {
    for dep: DeployModel.Deployment,
        mig: DeployModel.Migration,
        tbl: DataModel.Table
    when dep.strategy == Strategy.Rolling
     and dep.deploys(tbl)
     and mig.migrates(tbl)
    assert mig.backward_compatible == true
  }
}
```

### Guarded Properties (`implies`)
```text
rule data.physical_delete_requires_archive on DataModel {
  summary "Tables that are physically deleted must live in the archive schema"
  docs "./rules/physical_delete_requires_archive.md"

  invariant {
    assert forall t: Table
      where (t.delete_policy == DeletePolicy.Physical implies t.schema == "archive")
  }
}
```

### Quantifier scope

Use parentheses to say which tests belong to a witness. Suppose a rule allows an empty team to have no reviewer.

| Expression | Result when the team is empty and there are no reviewers |
| --- | --- |
| `exists r: Reviewer where (r.available or team.empty)` | False. There is no reviewer to witness the condition. |
| `(exists r: Reviewer where r.available) or team.empty` | True. The team can satisfy the second test independently. |

A bare `exists` or `forall` with a `where` body followed by `and`, `or` or `implies` is a parse error. Group the compound body or the whole quantifier. For example, `(exists r: Reviewer where r.available or team.empty)` also expresses the first reading above. Delimit each nested quantifier independently. Parentheses around a surrounding call or a negation leave the inner scope unresolved. A simple tail quantifier such as `team.empty or exists r: Reviewer where r.available` and the shorthand `exists(Reviewer)` need no extra grouping.

For migration, wrap the entire former `where` body to preserve the previous meaning. Check the rule with both an empty domain and a witness that satisfies just one test. Governed projects can land this grouping change with the previous toolchain before upgrading the verifier that reads both snapshots.

### Typed predicate parameters

A predicate can combine entity parameters with positional `Int`, `String` and `Bool` arguments. Primitive names refer to scalar types. Qualify an entity that shares one of these names, as in `M.String`. Results are always boolean. The typechecker inlines each call before SQL or Z3 runs, retaining the caller's variable bindings and rule parameters.

Illustrative fragment for an HTTP policy whose `method` may be absent.

```text
predicate read_method(method: String) = method in ["GET", "HEAD"]
predicate allowed(method: String, retries: Int, enabled: Bool) =
    enabled and retries <= 3 and read_method(method)

rule http.retry_policy on HTTP {
  summary "Require a safe method for retries"
  docs "docs/retries.md"

  invariant {
    for r: Request
    when r.retries > 0
    assert has(r.method) and allowed(r.method, r.retries, r.enabled)
  }
}
```

Guard optional scalar arguments with `has()`. A positive `when has(r.method)` filter skips requests lacking a method. The `assert has(r.method) and ...` form above fails those requests instead. A guard for a different entity, a negated guard or a guard on another branch of `or` does not establish presence. Coefficients inside predicates may resolve to integer literals or `Int` rule parameters. Passing a field as a coefficient would allow nonlinear arithmetic and is rejected.

A predicate that receives an entity must guard each optional field inside its own body, as in `predicate safe(r: Request) = has(r.method) and read_method(r.method)`. Guarding `r.method` at every call site does not make an unguarded body valid. For two entity parameters `a` and `b`, a guard on `a.method` protects only that parameter, even in a call passing the same request twice. A scalar argument such as `read_method(r.method)` is checked where the caller reads the field.

A missing optional field on the aggregate row contributes no value to `sum`, `min` or `max`. An outer field still needs its own guard. For example, `when has(o.extra) assert sum(i.qty + o.extra for i: Item where i.order(o)) <= 100` may skip an item without a quantity. Without the guard, a missing order-level surcharge could drop every contribution. Aggregate filters require ordinary presence checks.

When migrating `forall c: Container where (has(c.port) implies c.port > 0)`, the inner expression can be written as `not (has(c.port) and c.port <= 0)`. A missing port remains acceptable. The same rewrite works for `not has(c.port) or c.port > 0`. Use `has(c.port) and c.port > 0` if absence itself should fail.

For governed projects, the same verifier must load the base and candidate. First commit the explicit guards under the earlier binary and compare rule identities, evaluated subjects and findings on both present and absent examples. The base must contain those guards before upgrading the verifier. Introduce scalar predicate parameters only after upgrading. This sequence lets both versions accept the intermediate revision.

### Text predicates

`starts_with(value, pattern)`, `ends_with(value, pattern)` and `contains(value, pattern)` take two positional `String` arguments and return `Bool`. These names are reserved for built-in predicates. Tests are case-sensitive and use the exact sequence of Unicode characters. There is no normalization, wildcard expansion or regular expression syntax. An empty pattern matches every present string, including the empty string.

For example, `when starts_with(c.name, "siv-extract-")` selects crates by their naming convention. For an optional attribute, `when has(r.path) and contains(r.path, "/public/")` skips missing paths. Use `assert has(r.path) and ends_with(r.path, ".json")` to require a path and its suffix.

The pattern must reduce to a literal after rule parameters are resolved and predicates are inlined. Comparing two runtime fields with `contains(a.path, b.name)` is a type error. In raw binder filters use a field and a literal, as in `bind py.Class where ends_with(name, "Middleware") as Web.Wrapper`. A missing field makes the text test false. The producer must declare a `String` field. Enum labels have their own type.

In a raw binder filter, compare an optional Boolean field to a literal before combining it with a text test. For example, `enabled == true and contains(name, "api")` selects enabled entries with a matching name. Comparing `enabled == contains(name, "api")` directly is rejected because a missing flag could otherwise match a false text test.

The solver checks these predicates in the same bounded analysis as string equality. It constructs concrete strings satisfying the selected prefix, suffix and substring tests for certification.

### Graphs (`acyclic`, `reaches`), Predicates, Aggregates & Opaque Rules
```text
rule arch.no_import_cycles on CodeGraph {
  summary "Modules must not have circular imports"
  docs "./rules/no_import_cycles.md"

  invariant {
    assert acyclic(imports)
  }
}

rule security.no_unauthenticated_pii on SystemGraph {
  summary "No public endpoint may reach PII storage without passing through an auth guard"
  docs "./rules/no_unauthenticated_pii.md"

  invariant {
    for ep: PublicEndpoint,
        store: PiiStorage
    forbid ep.reaches(store, via: calls, avoiding: AuthGuard)
  }
}

predicate is_head(m: Migration) =
  not exists child: Migration where child.parents(m)

rule schema.single_migration_head on MigrationGraph {
  summary "Migration history must have exactly one head"
  docs "./rules/single_migration_head.md"

  invariant {
    assert count(m: Migration where is_head(m)) == 1
  }
}

opaque rule quality.no_copy_paste on CodeGraph {
  summary "No duplicated code blocks exceeding 30 tokens"
  reason "Token similarity heuristics fall outside decidable L0/L1 logic"
  docs "./rules/no_copy_paste.md"
}
```

An executable `backend.toml` must target an `opaque rule` in its own package.
A declarative rule runs only on the built-in evaluator. To migrate a former
second implementation, remove the manifest or declare an independent opaque
rule with its own expectations.

### Project Composition (`ruleset`, `binder`, `exceptions`)
```text
ruleset acme_billing {
  use multi_tenant.require_column(column_name: "org_id")
  use multi_tenant.no_physical_delete
  use retention.purge_expired
  use timeout_chain.ordered
}

binder acme_billing {
  import preset "postgres-multi-tenant@1.2"
  import preset "python-k8s-timeout-chain@1.0"
  import "../services/*/siv.binder.siv"

  override postgres_multi_tenant.default_tables {
    exclude where name in ["global_currencies", "country_codes"]
    because "Shared read-only reference catalogs"
  }

  bind purge_jobs: StorageAsset.PurgeJob as DataModel.Operation

  bind invoice_pdfs: storage.BucketObject where prefix == "invoices/"
    as DataModel.DataRecord, StorageAsset.StoredFile

  bind expired_invoice_pdfs: storage.BucketObject where prefix == "invoices/" and status == "ExpiredRetention"
    as DataModel.PurgeEligible

  bind relation StorageAsset.PurgeJob.purges
    as DataModel.Operation.deletes

  unclassified postgres.Table => fail
  unclassified python.HttpClientCall => fail
}

exceptions acme_billing {
  except legacy_archive on retention.purge_expired for invoice_pdfs
    when path == "invoices/legacy.pdf"
    because "Archive migration in progress"
}
```

The retention policy allows physical deletion of expired invoices and requires a purge job for them. The example exception excuses a missing purge for one file at runtime. It leaves the rule unchanged in every solver query. If the archive no longer needs that exception, remove it when runtime reports it as stale.

#### Producer names in a project binder

During project loading, `siv check` and `siv run` resolve each raw source against the producer schemas. This includes `unclassified` policies and fields read in `where` and `exclude where`. A missing source or field is an error even when the producer emits no facts. Schemas remain separate, so a field declared by another producer cannot satisfy a filter.

A unique name like `raw.Node` works without a prefix. If several schemas declare it, prefix its canonical name with the extractor alias from `siv/runtime.toml` or the manual producer name from `siv/ingest/<name>.siv`. Quote an alias that contains punctuation. Each binding selects facts from that producer only.

```text
binder app {
  bind services: api.raw.Node where enabled == true as M.Node
  bind resources: "other-api".raw.Node as M.Resource
  bind relation api.raw.Node.calls as M.Node.calls
  unclassified api.raw.Node => fail
}
```

For a preset or imported binder that uses a canonical source such as `raw.Node`, the consuming project can select the producer without editing package files. Put the following in `siv/runtime.toml`.

```toml
[binding_sources]
"raw.Node" = "api"
"raw.Node.calls" = "api"
```

Each entry applies to all occurrences of the exact unqualified raw selector, including its unclassified policy. A qualified selector keeps its explicit producer. Unknown, unused or conflicting selections are errors. Pin entity and relation sources independently.

An unqualified source matching a declared model relation still means an implication between model relations. To select a raw relation with the same name, write the producer prefix. When an exception refers to a binding with a quoted producer, use the binding label, for example `for resources`.

### L2 Test Scenario (`scenario` — stack-agnostic, human-auditable)
Place shared author scenarios in `l2/scenarios/*.siv`. Each scenario evaluates every rule. Write the fully qualified rule name and expected result for every assertion. For example, suppose `app.v_positive` and `app.w_positive` independently require positive values for their respective fields.

```text
scenario both_good on M expect pass {
  Item i { v: 1, w: 1 }
}
scenario only_w_bad on M expect { app.v_positive: pass, app.w_positive: fail } {
  Item i { v: 1, w: -1 }
}
scenario both_bad on M expect { app.v_positive: fail, app.w_positive: fail } {
  Item i { v: -1, w: -1 }
}
```

- Only `scenario` declarations belong in `l2/scenarios/*.siv`. Define models, predicates and rules in the package files listed in `siv.ruleset.toml`. A helper in a test file cannot supply missing production definitions.
- `expect pass` asserts PASS for every rule. A map must contain at least one entry. Duplicate and unknown names are errors.
- An unlisted PASS earns no credit. Any unlisted failure or technical error blocks certification. Multiple rules can share a failing example.
- The shared suite must demonstrate both outcomes for every rule. An ordinary rule with a `for` domain needs a passing example that selects at least one subject. A global rule, a `prohibition rule` or an opaque rule can pass without a subject count. An opaque backend must match the author's answers.
- Move all author cases, including regression mutants, from `l2/positive/`, `l2/negative/` and `l2/mutants/` into `l2/scenarios/`. Delete the old directories. Replace every package-wide `expect fail` with named expectations, even in single-rule packages. Retaining an old directory or an anonymous failure blocks testing and certification. Standalone `siv check --can-exist` inputs may still use `expect fail` because the solver checks whether the facts can coexist.
- Run `siv test`, then `siv certify` again. Check `expected_rules`, `observations` and `missing_expectations` in JSON. Earlier certificates no longer apply.

#### Paired scenarios

When the evaluated rules include a temporal rule, supply both blocks in every shared scenario. Use `previous {}` for an explicitly empty base or `current {}` for complete removal. SIV still evaluates all rules, including those omitted from the expectation map.

```text
scenario stable on Code expect pass {
  previous { Function before { complexity: 12 } }
  current { Function now { complexity: 12 } }
  pair now with before modified false
}
scenario increase on Code expect { code.ratchet: fail } {
  previous { Function before { complexity: 12 } }
  current { Function now { complexity: 13 } }
  pair now with before modified true
}
```

Each block has its own instance names and type checks. A pair names the current instance first, followed by the previous instance and a mandatory Boolean. Unknown instances, duplicate pairings and incompatible entity types are errors. After binding, the complete set of root entity types must match on both sides of each pair. Subset memberships may change. Unpaired instances model additions and deletions. Current-only rules use the current block. For protected replay, add snapshot blocks to the original scenarios before activating temporal rules.

When **any active rule in the composition** is temporal, migrate every standalone `siv check --can-exist` input too, even if it mentions only unrelated ordinary types. Put existing instances in `current { ... }`. Add `previous { ... }` and explicit pairs as appropriate. With `previous {}` each named current instance represents an addition. The solver may still add unnamed witnesses within scope. It cannot supply an implicit predecessor for a named addition.

---

## 2. Minimal Semantic Core (`siv-ir`) & Desugaring

Every `.siv` formula lowers deterministically to a minimal decidable core over finite domains:
- **Types:** `Bool`, `Int`, `String`, `Enum`, `Entity`, `Subset ⊆ Entity` (no `Float`, no regex in L0/L1).
- **Fixed text tests:** `starts_with`, `ends_with`, `contains` with a literal pattern.
- **Atoms:** `attr(var, field)`, `rel(name, receiver, args...)`, `reaches(from, to, via_rel, avoiding_subset?)`.
- **Linear Integer Arithmetic & Aggregates:** `+`, `-`, `const * expr`, `==`, `!=`, `<`, `<=`, `>`, `>=`, and finite `count`, `sum`, `min`, `max` (nonlinear products are rejected). `Int` is a mathematical integer for static analysis and an exact `i64` at run time; see "Integer semantics" in §4.8.
- **Logic:** `not`, `and`, `or`, `implies`, finite `forall(var: Type, Formula)`, finite `exists(var: Type, Formula)`.

| `.siv` Surface Syntax | Lowered `siv-ir` Core |
|---|---|
| `for x: A when P assert Q` | `forall(x: A, implies(P, Q))` |
| `for x: A assert Q` | `forall(x: A, Q)` |
| `for x: A when P forbid Q` | `forall(x: A, implies(P, not(Q)))` |
| `prohibition rule` with `for x: A when P` | `forall(x: A, implies(P, false))` |
| `prohibition rule` with `for x: A` | `forall(x: A, false)` |
| `for x: A forbid Q` | `forall(x: A, not(Q))` |
| `exists(T)` | `exists(witness: T, true)` with a fresh variable |
| `P implies Q` | `implies(P, Q)` |
| `forall x: A where (P implies Q)` | `forall(x: A, implies(P, Q))` (the `where` clause *is* the body, not a filter) |
| `a.rel(b, c)` | `rel("rel", a, b, c)` |
| `acyclic(rel)` | `forall(x, not(reaches(x, x, via: rel)))` |
| `predicate p(x: T) = E` | Compile-time inlining at each call, resolved in the *caller's* scope (recursion forbidden; see Semantics rule 14) |
| `a < b < c` | `and(a < b, b < c)` |
| `x in [v1, v2]` | `or(x == v1, x == v2)` |
| `except R for S when C` | Model Merger rewrites `R` to `forall(x, implies(not(x in S and C), Body_R(x)))` |

---

## 3. Formal Grammar (EBNF)

```ebnf
file            = { declaration } ;
declaration     = metamodel_decl
                | predicate_decl
                | rule_decl
                | prohibition_decl
                | opaque_rule_decl
                | ruleset_decl
                | binder_decl
                | exceptions_decl
                | scenario_decl ;

(* --- Metamodel --- *)
metamodel_decl  = "metamodel" IDENT "{" { mm_member } "}" ;
mm_member       = enum_decl | entity_decl | subset_decl | relation_decl ;
enum_decl       = "enum" IDENT "{" IDENT { "," IDENT } [ "," ] "}" ;
entity_decl     = "entity" IDENT "{" { field_decl } "}" ;
field_decl      = IDENT [ "?" ] ":" type_ref ;                       (* `?` marks optional fields *)
subset_decl     = "subset" IDENT "of" qual_ident ;
relation_decl   = "relation" qual_ident "." IDENT "(" qual_ident ")" ; (* binary relations only; arity != 1 rejected in v1 *)

(* --- Named Predicate (non-recursive macro) --- *)
predicate_decl  = "predicate" IDENT "(" [ var_decl { "," var_decl } ] ")" "=" expr ;

(* --- Rules --- *)
rule_decl       = [ "temporal" ] "rule" qual_ident [ param_list ] "on" qual_ident { "," qual_ident } "{"
                    [ "allow" "baseline" [ "when" IDENT "." IDENT "<=" "baseline" "." IDENT "." IDENT ] ]
                    "summary" STRING
                    "docs" STRING
                    invariant_blk
                  "}" ;
prohibition_decl = [ "temporal" ] "prohibition" "rule" qual_ident [ param_list ] "on" qual_ident { "," qual_ident } "{"
                    [ "allow" "baseline" [ "when" IDENT "." IDENT "<=" "baseline" "." IDENT "." IDENT ] ]
                    "summary" STRING
                    "docs" STRING
                    "invariant" "{" "for" var_decl { "," var_decl } [ "when" expr ] "}"
                  "}" ;
opaque_rule_decl = "opaque" "rule" qual_ident "on" qual_ident { "," qual_ident } "{"
                    [ "allow" "baseline" ]
                    "summary" STRING
                    "reason" STRING
                    "docs" STRING
                  "}" ;
param_list      = "(" param { "," param } ")" ;
param           = IDENT ":" prim_type [ "=" literal ] ;

invariant_blk   = "invariant" "{"
                    [ "for" var_decl { "," var_decl } ]
                    [ "when" expr ]
                    ( "assert" | "forbid" ) expr
                  "}" ;
var_decl        = IDENT ":" qual_ident ;

(* --- Expressions (Precedence: implies < or < and < not < cmp < arith < primary) --- *)
expr            = implies_expr ;
implies_expr    = or_expr [ "implies" implies_expr ] ;               (* right-associative *)
or_expr         = and_expr { "or" and_expr } ;
and_expr        = not_expr { "and" not_expr } ;
not_expr        = "not" not_expr | quant_expr | cmp_expr ;
quant_expr      = "exists" "(" qual_ident ")"
                | quant_prefix not_expr ;
quant_prefix    = ( "exists" | "forall" ) var_decl { "," var_decl } "where" ;
(* A bare quant_prefix not_expr must not be immediately followed by "and", "or" or "implies".
   In a direct parenthesized quantifier the body instead extends to the closing parenthesis. *)
cmp_expr        = arith_expr { cmp_op arith_expr } ;          (* supports chaining: a < b < c *)
cmp_op          = "==" | "!=" | "<" | "<=" | ">" | ">=" | "in" ;
arith_expr      = term { ( "+" | "-" ) term } ;
term            = [ ( INT | IDENT ) "*" ] primary ;           (* IDENT must be an Int rule parameter *)

primary         = acyclic_expr
                | has_expr
                | count_expr
                | agg_expr
                | method_or_field
                | "previous" "." IDENT "." IDENT
                | call_expr
                | list_literal
                | literal
                | "(" quant_prefix expr ")"
                | "(" expr ")" ;

acyclic_expr    = "acyclic" "(" qual_ident ")" ;
has_expr        = "has" "(" [ "previous" "." ] IDENT "." IDENT ")" ;
count_expr      = "count" "(" var_decl [ "where" expr ] ")" ;
agg_expr        = ( "sum" | "min" | "max" ) "(" arith_expr "for" var_decl [ "where" expr ] ")" ;
method_or_field = IDENT "." IDENT [ "(" [ arg_list ] ")" ] ;
call_expr       = qual_ident "(" [ arg_list ] ")" ;
arg_list        = arg { "," arg } ;
arg             = [ IDENT ":" ] expr ;
list_literal    = "[" [ literal { "," literal } ] "]" ;

(* --- Composition: Ruleset, Binder, Exceptions --- *)
ruleset_decl    = "ruleset" IDENT "{" { use_item } "}" ;
use_item        = "use" qual_ident [ "(" arg_assign { "," arg_assign } ")" ] ;
arg_assign      = IDENT ":" literal ;

(* Reusable binder presets in `siv.preset.toml` packages reuse `binder_decl` *)
binder_decl     = "binder" IDENT "{" { binder_item } "}" ;
binder_item     = import_item | override_item | bind_item | bind_rel_item | unclassified_item ;
import_item     = "import" [ "preset" ] STRING ;
override_item   = "override" qual_ident "{" "exclude" "where" expr "because" STRING "}" ;
bind_item       = "bind" [ IDENT ":" ] qual_ident [ "where" expr ] "as" qual_ident { "," qual_ident } ;
bind_rel_item   = "bind" "relation" qual_ident "as" qual_ident { "," qual_ident } ;
unclassified_item = "unclassified" qual_ident "=>" ( "fail" | "warn" | "allow" ) ;

exceptions_decl = "exceptions" IDENT "{" { except_item } "}" ;
except_item     = "except" ( qual_ident except_scope
                           | IDENT "on" qual_ident ( except_scope | "fingerprint" STRING ) )
                  "because" STRING
                  [ "metadata" "{" { IDENT "=" STRING } "}" ]
                  { "comment" STRING "by" STRING STRING } ;
except_scope    = "for" qual_ident [ "where" expr ] [ "when" expr ] ;

(* --- L2 Test Scenario --- *)
scenario_decl   = "scenario" IDENT "on" qual_ident { "," qual_ident }
                  "expect" ( expected_status | "{" rule_expect { "," rule_expect } "}" )
                  "{" ( { scenario_item } | paired_scenario ) "}" ;
paired_scenario = "previous" "{" { scenario_item } "}"
                  "current" "{" { scenario_item } "}" { scenario_pair } ;
scenario_pair   = "pair" IDENT "with" IDENT "modified" ( "true" | "false" ) ;
rule_expect     = qual_ident ":" expected_status ;
expected_status = "pass" | "fail" ;
scenario_item   = instance_decl | rel_fact ;
instance_decl   = qual_ident IDENT "{" [ field_init { "," field_init } [ "," ] ] "}" ;
field_init      = IDENT ":" literal ;
rel_fact        = IDENT "." IDENT "(" [ IDENT { "," IDENT } ] ")" ;

(* --- Lexicals --- *)
qual_ident      = IDENT { "." IDENT } ;
prim_type       = "String" | "Int" | "Bool" ;
type_ref        = prim_type | qual_ident ;
literal         = STRING | INT | "true" | "false" | qual_ident ;
```

---

## 4. Type & Scoping Rules

1. **No undeclared variables:** every variable must be introduced by `for`, `exists`, `forall`, `count`/`sum`/`min`/`max`, or rule parameters. The shorthand `exists(T)` introduces no visible variable. It is true exactly when the entity or subset `T` has at least one member. The closing parenthesis ends the check, so `exists(Test) and P` means `(exists t: Test where true) and P`. To constrain the witness, write `exists t: Test where ...`. Like other quantifiers, use parentheses when comparing the result, e.g. `(exists(Test)) == configured`.
2. **Non-recursive predicates:** a `predicate` may invoke another `predicate`, never itself (directly or indirectly); all predicates inline prior to L0/L1.
3. **Strict typing:** no implicit coercions (`Enum` values never compare against `String`; `Int` only compares against `Int`). A coefficient on the left of `*` must be an integer literal or an `Int` rule parameter. SIV uses the instantiated parameter value, including any ruleset override, before generating SQL or SMT. For example, with `rate: Int = 2`, `rate * count(t: Test)` is equivalent to `2 * count(t: Test)` unless overridden. Attributes, entity variables and aggregates cannot act as coefficients. Write `rate * (x.a + x.b)` to scale a sum.
4. **Subset subtyping:** `subset TenantScoped of Table` inherits all fields and relations of `Table` and is accepted wherever `Table` is expected.
5. **Exact receiver & argument typing:** `relation Gateway.fronts(Worker)` rejects reversed receiver/arguments at type-check time.
6. **Qualified disambiguation:** if a rule spans `on M1, M2` and both metamodels declare an entity with the same name, explicit qualification (`M1.Service` vs. `M2.Service`) is required. A qualifier only disambiguates *among the metamodels listed in `on`*: `M3.Service` in a rule that is not `on M3` is an error (it does not silently reach a metamodel the rule did not declare). Inside a metamodel's own declarations unqualified names see that metamodel only, while a qualified name may name another metamodel (`relation Deployment.deploys(DataModel.Table)`).
7. **Static validation of composition:** `ruleset`, `binder`, and `exceptions` are type-checked at compile time, in the scope of the rules and bindings they refer to:
   - **`ruleset`:** every `use` names a declared rule (or opaque rule) and appears at most once per ruleset. Arguments must name declared parameters of that rule, may not repeat, and must be literals of the parameter's type; a parameter without a default must be supplied. (Opaque rules take no parameters.)
   - **`binder`:** `bind` targets and `bind relation` targets must resolve to declared entities, subsets, and relations; enum references in `where` / `exclude where` filters must resolve, and a field compared with an enum must have that enum type when the field's type is known. Filters are matched against raw extractor attributes by a dedicated evaluator and are a strict sublanguage of rule formulas; anything outside it is a type error (see item 16).
   - **`exceptions`:** `except R for ...` must name a declared, non-opaque rule. A named declaration uses `except label on R`. It may instead specify `fingerprint "sha256:…"` with the full 64 hex digits for a declared rule, including an opaque rule. Fingerprints match at runtime by rule and ordered subject IDs. The following scope checks apply to predicates. The `for` target must resolve to a binding in the checked binders: its label (`for pdfs`), its qualified name (`for app.pdfs`), the source type of an unfiltered binding, or the source type together with the binding's exact `where` filter (compared structurally). The binding's targets must match one of the rule's `for` variables. The `where` filter is checked like a binder filter. The `when` guard must be `Bool` and is checked in the scope of the excepted object: bare names (`status`) are fields of the matching `for` variable (qualified `rec.status` also works), enum literals resolve against the binding's metamodels, and rule parameters are not in scope. `implies` is accepted in `when`; it is not accepted in the `where` filter, which is a binder filter in the sense of item 16 (write `not A or B` there). The same checks apply to exceptions on disabled rules. `siv check` warns about these declarations and fails under `--strict`. The runner marks their usage as inactive. Exceptions never affect the logical model.
8. **Optional fields & strict bivalued semantics (`v1`):**
   - Fields without `?` are **required**: a missing value or wrong runtime type produces a grouped, bounded data-quality `ERROR` (`ErrorKind::DataQuality`, `backend_id = "projection:<rule>"`) on affected rules (and is rejected in `scenario` declarations at type-check time). In `v1`, attribution is conservative at **metamodel granularity** (a bad entity in metamodel `M` marks active rules declared `on M` as `ERROR`, leaving rules on other metamodels to evaluate normally; bad entities in metamodels with no active rules are surfaced in `GuaranteeReport.data_quality_unattributed` and force exit `3` after emitting the report).
   - Fields with `?` (`timeout_ms?: Int`) may be absent (`has(x.timeout_ms) == false`). `has(x.f)` requires `x` to be a bound entity variable and `f` to be an optional field declared with `?` (calling `has()` on a required field or non-entity variable is a type error).
   - **Explicit presence (breaking change).** Before reading an optional attribute in a rule, predicate or exception guard, use a positive `has(x.f)` in the rule's `when` or to the left of `and` in the same expression. The guard must refer to the same binding. A quantifier reusing the name `x` creates a new binding. Neither `or`, `not`, `implies` nor a comparison like `has(x.f) == true` introduces a guard. This also applies to boolean attributes used as conditions, arithmetic, quantifiers and aggregate filters. Aggregate **values** retain the missing-value semantics of item 17. Raw binder filters follow item 16.
   - Preserve earlier absent-as-false comparisons when migrating. Replace each atom `x.f != v` with `(has(x.f) and x.f != v)`. Preserve the position of negation. For example, `not (has(x.f) and x.f == v)` remains true for a missing value. For multiple fields use one guard per field. For a chained comparison guard each individual comparison before joining them. For a governed project, land these guards using the previous binary before adopting the stricter typechecker.
   - **Cross-engine conformance matrix.** The same rule semantics is evaluated in three places: SMT (`--can-exist` scenarios, Z3), SQL (declarative evaluation over projected facts) and the Rust evaluator for binder `where` / `override ... exclude where` filters (comparisons, `and`/`or`/`not`, `in`, `has()`, literals). `crates/siv-cli/tests/semantics_matrix.rs` drives one table of cases, written as `.siv` source text and JSON facts, through every engine that can express each case and asserts that they agree with each other and with the expected truth value: absent optional fields, strings with dots/quotes/empty, enums on either side of `==`/`!=`/`in`, `not`/`forbid`/nested quantifiers, aggregates over empty sets, `reaches` with and without `avoiding`, chained comparisons and negative/zero `Int`. `--can-exist` is existential (it asks whether a world *containing* the scenario can exist), so for rules that extra facts could repair (`exists`, positive `reaches`, lower-bound counts) it may say "can exist" where SQL fails the literal fact set; the matrix marks those cases explicitly. `sum`, `min` and `max` over an empty set are `0` in every engine, as item 17 specifies. An engine disagreement that is not yet fixed is pinned in the test file (`Known` entries) until it is; none remains: `D1`, `D2` and `D4` are fixed, and `D3` (integer overflow) is resolved by the integer semantics below, the matrix asserting `ERROR` for the runner engines where Z3 answers the mathematical truth.
   - **Integer semantics (`v1`).** `siv`'s principle is *never a silently wrong verdict*: an outcome that cannot be decided is `ERROR`, never `PASS`/`FAIL`.
     - *Fact values.* The value of an `Int` attribute in a fact is a 64-bit signed integer. A JSON number outside `[-9223372036854775808, 9223372036854775807]`, a non-integer (`1.5`, and the float spellings `2.0` / `1e3` too), or a non-number is the same data-quality `ERROR` as any other mistyped attribute. Integer literals in `.siv` source are `i64` as well (the exact minimum `-9223372036854775808` cannot be written as a literal).
     - *Rule evaluation is exact over `i64`.* The runner evaluates `+`, `-`, scalar `*` and `sum` exactly. If a necessary intermediate result does not fit in `i64`, the rule's verdict is `ERROR` (`ErrorKind::IntegerOverflow`, `integer_overflow`; the message names the rule and the overflowing operation) for the SQL back-end; it is never a REAL-coerced comparison, a panic or a wrap-around. Results that land exactly on `i64::MIN` / `i64::MAX` are representable and evaluate normally (`f + 1 - 1 == f` holds for `f = i64::MAX - 1`; `sum` of two values totalling `i64::MAX` is fine). `sum` is order-independent: only the exact total matters, not a partial sum. `min`/`max`/`count` cannot overflow. An absent optional operand is not an overflow (the comparison is `false`, as above). An overflow can leave a predicate undecided. `exists` succeeds with a definite witness, and `forall` fails with a definite counterexample, in either row order. A false conjunction term, a true disjunction term or a false implication guard can also settle a result. A required unknown result still fails with `integer_overflow`, including any unresolved subject verdict or exception match. If only a supplemental tally is unknown and there are no exceptions, `entities_evaluated` is unknown. SIV never presents a partial count as exact.
     - *Execution.* Successful queries use the ordinary indexed plans. After checked arithmetic aborts, SIV discards partial rows and retries that rule once on the same graph using SQL three-valued logic. Both plans retain indexed relationship lookups for eligible existential conjunctions. The retry may scan every eligible candidate. An unresolved result names the first overflow observed in the initial query, which may have been masked by other evidence on retry. If only the complete supplemental count is undecidable, report `coverage_kind: unknown` and `entities_evaluated: null`.
     - *Binder filters.* `where` / `exclude where` arithmetic uses the same exact `i64` rule. A true disjunct or a false conjunct settles a filter even if another operand overflows. This includes the conjunction of links in a comparison chain. If overflow still makes the filter undecidable *for that entity*, the entity is not classified through that binding and is reported as a data-quality `ERROR` (`canonical_type` = the binding's target, `field` = `binder filter <binding>`, `expected_ty` = `exact i64 arithmetic`), so rules over the target metamodel are `ERROR` (and the report fails closed with exit `3` when no active rule covers it), exactly like a mistyped attribute.
     - *Static analysis (Z3) keeps mathematical integers, bounded at the facts.* Every `Int` attribute symbol is constrained to `[i64::MIN, i64::MAX]` (`(assert (and (>= attr (- 9223372036854775808)) (<= attr 9223372036854775807)))`), so L0/L1 and `--can-exist` never invent a world the runner can never see (`can exist` of `t.f > 9223372036854775807` is unsatisfiable). Intermediate arithmetic (`f + 1`, `2 * f`, aggregates) is *not* bounded in SMT. Z3 can determine a mathematical result beyond `i64`. The runner reports `ERROR` only when it needs that out-of-range result to decide. L2 certification skips Z3 worlds on which the runner reports `integer_overflow` (they cannot judge a Back-end) and fails closed on unresolved arithmetic in scenario files.
   - In `v1`, emitting the same entity `id` from two different extractors fails closed during projection with `EntityIdCollision` (cross-extractor enrichment of one entity ID is not supported in `v1`).
9. **Binder imports (`v1`; breaking change from `v0`):**
   - **File-relative paths.** A relative `import "<path>"` resolves against the directory containing the *importing* `.siv` file, not the project root (in `v0` it resolved against the project root). For the root binder `siv/binder.siv` that directory is `siv/`, so a project-root layout is imported as `import "../services/*/siv.binder.siv"`; a sub-binder `services/x/siv.binder.siv` imports its sibling with `import "./extra.siv"`. Paths may use `.` and `..` segments and `*` path-segment globs (matched in sorted order). There is no fallback to project-root resolution.
   - **Errors.** A pattern matching zero files is an `EmptyImport` error naming the importing file and the directory searched; when the same pattern *would* match relative to the project root (the `v0` meaning), the error adds a migration hint suggesting the equivalent file-relative path. Absolute paths are rejected (`AbsoluteImport`).
   - **Presets.** `import preset "<name>[@<req>]"` is unaffected. A preset's binder may import other presets but not local files (`PresetLocalImport`): presets are distributed packages and must not read project files.
   - **Diamond imports.** Each binder *unit* is flattened exactly once: a unit is a whole `.siv` file (all of its `binder` declarations) or a whole preset, identified by canonical path / preset name. A unit reachable through several import paths (`A -> B -> D`, `A -> C -> D`, or the same preset imported twice) contributes its bindings once and does not conflict with itself. A unit that (transitively) imports itself is an `ImportCycle` error showing the project-relative chain.
10. **Relation arity (`v1`):** Only binary relations (`relation Recv.name(Target)`, arity 1) are accepted; 0-ary and n-ary relations are rejected at type-check time.
11. **`implies` (`v1`):** `A implies B` is a first-class boolean operator; both operands must be `Bool`. It has the lowest precedence of the boolean operators and is right-associative (`a implies b implies c` is `a implies (b implies c)`; `a or b implies c` is `(a or b) implies c`). It lowers to the core `implies`, so it is evaluated identically by the SMT and SQL back-ends. In `forall x: T where (cond implies prop)` the `where` clause is the quantifier **body**, not a filter on the domain; write `cond implies prop` to restrict a property to the entities satisfying `cond` (writing `forall x: T where (cond and prop)` instead asserts `cond` for every entity). `implies` is a contextual keyword, like `and`, `or`, and `not`: the lexer treats it as an identifier and the parser recognizes it between operands.
12. **Unique declarations (`v1`):** a repeated name is a type error reported at the later declaration, which also names the location of the first. Names are unique per kind: metamodels, predicates, rules (rules and opaque rules share one namespace), rulesets, binders, `exceptions` blocks, and scenarios, across all checked files. Inside a metamodel, enums, entities, and subsets share one type namespace (so `entity T` after `subset T`, or an enum and an entity with the same name, are errors), relations are unique per receiver and name, entity fields are unique per entity, and enum variants are unique per enum. Rule and predicate parameters, a rule's parameters together with its `for` variables, the variables bound by one `exists`/`forall`, `use` items in one ruleset, and the fields set on one scenario instance may not repeat. Re-binding a name in a *nested* quantifier remains legal. Note that the parser itself accepts multiple declarations per `.siv` file (for example, several `rule` declarations in a ruleset file or several `binder` blocks with distinct names in an imported local sub-binder file, see item 11), while the package loader (`siv-pkg`) additionally enforces single-block cardinality on project and preset entry files (`siv/ruleset.siv`, `siv/binder.siv`, `siv/exceptions.siv`, and `preset.siv`) so no entry block can be silently ignored.
13. **Variables and field types in diagnostics (`v1`):** referring to a name that is neither a variable in scope nor an enum (`m.x` with no `m`) reports `unknown variable 'm'`, with a did-you-mean when an in-scope variable is a close spelling. Entity fields hold `String`, `Int`, `Bool`, or an enum; a field whose type is an entity or subset is rejected with a hint to declare a `relation` instead.
14. **One name-resolution pass (`v1`):** the typechecker resolves every name once, and lowering only consumes the result; there is no second resolution and no fallback, so a name the typechecker did not resolve is an internal error, never a silently different formula. Resolution produces canonical names: variables are identified by binding site, entity/subset/relation names by their canonical `Metamodel.Name`, and enum literals by `(canonical enum, variant)`. Consequences specified here:
    - *Predicates are resolved in the caller's scope.* A predicate body is checked and inlined once per call, in the `on` metamodels of the rule that calls it, with the declared parameter types resolved there. The same predicate may therefore be used from rules over different (even homonymous-type) metamodels, and an ambiguity or a type error inside a body is reported at the call that causes it (`... (in predicate 'p' called at <span>)`). A predicate no checked rule calls is accepted if it is valid against all declared metamodels together, or against any single metamodel.
    - *Relation identity.* A relation is keyed by its receiver's canonical name, `{receiver canonical}.{name}` (`DataModel.Table.has_column`), so two metamodels that both declare `Node` and `Node.next` no longer collide. Declaring the same receiver and relation name twice, in the same or in different metamodels, is an error naming the first declaration. When a call `x.r(y)` matches relations declared on both a type and one of its subsets, the declaration on the most specific receiver wins. A bare `via: r` / `acyclic(r)` / `bind relation r` that matches several declarations is ambiguous and must be qualified.
    - *Enum literals* (`Color.Red` or `M.Color.Red`) are canonical in the core: `Metamodel.Enum.Variant`, printed fully qualified. They carry no source span, so the core formula is a pure function of the rule's meaning and the certification key needs no span stripping. Back-ends accept an enum literal on either side of `==` / `!=`.
    - *Boolean equality.* `==` and `!=` between two `Bool` operands work for formulas, required attributes and explicitly guarded optional attributes. For example, `has(x.b) and x.b == p(x)` requires the value to exist and match the predicate.
15. **Relation bindings and exceptions in the merger (`v1`):** a `bind relation <source> as <targets>` whose source starts with a declared metamodel (`StorageAsset.PurgeJob.purges`) must resolve to a declared relation; an unresolved one is a hard error rather than being skipped. Any other source (`k8s.Service.fronts`) is a raw extractor relation, projected at run time, and implies no L1 constraint. Exception `when` guards are resolved by the same pass as rule bodies (bare field names, quantifiers included), and metamodel names are read from canonical names structurally, never by splitting on `.`.
    *Runtime constraints.* Direct entity types and entity bindings establish membership, including subset ancestors. `bind relation` projects edges only. Source and destination IDs must be nonempty and resolve after assembly. The destination list must be nonempty. Every direct or implied model relation checks its receiver and argument types against those memberships. A filter or override may remove one path to membership while another binding supplies it. Missing membership aborts projection before rule evaluation. A cycle or diamond of relation bindings projects each canonical relation once per input edge.

16. **Binder and exception `where` filters (`v1`):** the condition of `bind ... where`, `override ... exclude where` and `except ... for <type> where` is matched against the *raw attributes of one extractor entity* by a dedicated evaluator (`siv_runner::eval_attr_filter`), so it is a strict sublanguage of rule formulas. There is no other entity to quantify over and no relation to follow. A filter may contain exactly:
    - the boolean connectives `and`, `or`, `not`, and the literals `true` / `false`;
    - `has(x.f)` (the field is present and not `null`; the variable name `x` is ignored, attributes are the entity's own);
    - `starts_with(f, "pre")`, `ends_with(f, "post")` and `contains(f, "part")` on a raw String field, bare or qualified, with a literal pattern,
    - comparison chains with `==`, `!=`, `<`, `<=`, `>`, `>=` (`1 < n < 10` means `1 < n and n < 10`), and membership `a in [v1, v2, ...]` with a **non-empty** literal list (the same rule as in rules; `in []` is rejected, and `in [..]` must end its chain);
    - as comparison operands: attribute names (bare `f` or qualified `x.f`), `String` / `Int` / `Bool` literals, enum references (`Status.Active`, `M.Status.Active`), `+` / `-` and integer scaling `k * e` with a literal coefficient over `Int` operands, and any boolean expression above, so `has(x.f) == false` and `(a > 1) == (b > 1)` behave as they do in rules (`==` / `!=` only; a boolean cannot be an operand of ordering, `+`, `-` or scaling). In a raw binder filter, comparing a known optional `Bool` field directly against a compound boolean formula via `==` / `!=` is a type error (compare against a `Bool` literal). For required `Bool` attributes or untyped `eval_attr_filter` calls with a boolean formula on either side of `==` / `!=`, an absent `Bool` attribute counts as `false`.

    Everything else is a **type error** naming the construct: `forall` / `exists`, `count`, `sum` / `min` / `max`, `acyclic`, relation atoms (`x.link(y)`), `reaches`, user-defined predicate calls, `implies`, a bare attribute used as a condition (write `f == true`), and a list literal anywhere but the right-hand side of `in`. In raw binder filters, an attribute comparison such as `timeout_ms > 0` evaluates to `false` when the attribute is absent. Declarative rules require an explicit presence guard for optional reads (item 8). The filter evaluator rejects unsupported expressions before evaluation so that `not <unsupported expression>` cannot accidentally match every entity.

    *Enum-typed attributes have one canonical spelling.* Facts may spell an enum value `Active`, `Status.Active` or `M.Status.Active`; all denote the same variant, and any other spelling (unknown variant, a qualifier naming another enum) is a data-quality error as for any mistyped attribute. Projection rewrites enum-typed attributes to the bare variant, so `t.e == t.e2` holds for `e = "Active"`, `e2 = "Status.Active"`. It does so in two separate steps, which know different types:
    - *Classification.* While a binding's `where` / `exclude where` filter is evaluated, a field is enum-typed according to the entity's own type and that binding's targets only. Types given by other entity bindings are not visible to the filter, and classification is not repeated once they are known. The rewritten value is used for that filter alone.
    - *Final normalization.* The stored value, which SQL rules and back-ends read, is computed once per entity from the raw value and every type established by direct and bound entity membership. Edges cannot change a stored attribute.

    In both steps a field that any of the types considered declares with a non-enum type (`String`) keeps its raw text. An attribute is stored once per entity, so when its final types declare a field both as an enum and as a non-enum type, a value spelled `Status.Active` would mean different things to each: it is a data-quality `ERROR` on the fields of both types. The bare `Active` is accepted only when it is a valid value for every type involved: it is for an enum with that variant and a `String`, but not for an `Int` or `Bool` field, nor for another enum without that variant. *Compatibility:* values that were previously accepted with one of the two readings now fail. As with any data-quality error, the `ERROR` (`data_quality`) applies to every active rule whose `on` list names the metamodel of an affected type, even if the rule never reads the conflicting attribute. Scenarios and the counterexample synthesizer already emit the bare variant.
17. **Aggregates (`v1`):** `count`, `sum`, `min` and `max` are total: they are defined over every set of entities, including an empty one.
    - `count(x: T [where P])` is the number of entities of type `T` satisfying `P` (`0` when there are none).
    - `sum(e for x: T [where P])`, `min(...)` and `max(...)` range over the entities of type `T` satisfying `P` for which `e` is defined. An entity whose term `e` mentions an optional field that is absent is **skipped** (it contributes nothing to the sum and is not a candidate for the minimum or maximum).
    - When no entity remains (the type has no instance, `P` excludes all of them, or `e` is absent on all of them) `sum`, `min` and `max` are all **`0`**. The value `0` for an empty `min` / `max` is a convention, not an identity element: `max(u.n for u: U) < 1` holds on an empty set, and so does `min(u.n for u: U) > -1`. Write `count(u: U) > 0 and ...` when emptiness must not satisfy the property.
    - SMT, SQL and every other engine agree on this (cases `sum_of_nothing_is_zero`, `min_of_nothing_is_zero`, `max_of_nothing_is_zero`, `aggregates_over_all_absent_optional_are_zero`, `sum_skips_entity_when_any_operand_is_absent` of the conformance matrix).
