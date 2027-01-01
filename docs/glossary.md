# SIV glossary

The Python application serves a user profile. Its controller calls the users service, which needs a site ID and calls the sites service for a name. The team allows service-to-service imports and keeps database queries in each module’s `db/` package.

The examples follow the original query in `app/users/service.py:5`, the correction using `find_user()` and a separate baseline exercise. Entries marked **planned** describe possible future behavior. The example runs static checks only.

## Foundation

| Term | Meaning | Python example |
|---|---|---|
| **System** | The components and boundaries governed by a set of policies. | The users and sites modules each have a controller, a service and a database package. They share utilities from `app.common`. |
| **Invariant** | A condition that should hold throughout the system. | Every SQL query belongs in a database package, even when a service needs just one value. |
| **Rule** | An executable check of an invariant over the available facts. | `arch.queries_in_db` requires each mapped query to have `layer == "db"`. |
| **Ruleset** | The rules selected for a project. | `siv/ruleset.siv` enables the query rule and `arch.module_imports`. |
| **`siv-ir`** | The shared types SIV components use to represent models, facts, rules and results. | The evaluator and reporter can refer to the same query and its source location without parsing Python again. |

## 1. The Laws (Rules, Metamodels & Templates)

| Term | Meaning | Python example |
|---|---|---|
| **Metamodel** | A vocabulary of entity types, attributes, relations and subsets. | `policy/metamodel.siv` defines the `Layers` model with two entity types, `Query` and `Dependency`. |
| **Entity** | An identifiable instance of a type. | The two calls to `execute` in `app/users/db/queries.py` produce two separate query entities. |
| **Attribute** | A named value on an entity. | The import of `site_name` has `target = "service"` and `same_module = false`. |
| **Relation** | A typed link between entities. | A richer model could link a service to its queries. This example stores the layer on each query and emits zero relations. |
| **Subset** | A classification that narrows an entity type. An entity can belong to several subsets. | A team could group service-layer queries in a subset. The sample checks the layer attribute directly. |
| **Rule Front-end** | The rule declaration, including its model, conditions and documentation. | The `for` clause selects each query. The `assert` clause requires the database layer. |
| **Rule Back-end** | The implementation that evaluates a check against the facts. It can be declarative, programmatic or formal. | SIV evaluates the declarative assertion over four query entities and finds one violation. |
| **Opaque Rule** | A check that can run even though its logic is outside the fragment analyzed for consistency. | A custom heuristic for spotting SQL in helper names could be opaque. Both rules in this example use declarative conditions. |
| **System Template** (planned, v2) | A proposed bundle of models, rules and reusable bindings checked together before adoption. | A template could give a new team the same module layout policy and Python bindings. |

## 2. The Plug (Binders)

| Term | Meaning | Python example |
|---|---|---|
| **Binder** | A project mapping from extracted types and relations to the rule model. | `siv/binder.siv` maps `py.Query` to `Layers.Query`. The original query keeps its service layer. |
| **Intensional Binding** | A mapping that selects a class of facts instead of listing each instance. | Binding every `py.Query` also covers a new query in the controller as soon as the extractor recognizes it. |
| **Binder Preset** | A reusable collection of bindings. | A second application could reuse the mappings for queries and imports. This example declares them locally. |
| **Mandatory Coverage (Unclassified Policy)** | A policy for reported entities that match neither a binding nor an explicit exclusion. | A blocking policy could flag an unmapped kind of dependency. It cannot catch an import the extractor never emitted. |

## 3. Consistency & Fidelity (L0, L1 & L2)

The default run reports L1 as `NOT RUN`. The examples below explain the scope of each check. The Architecture guide runs the solver separately and shows why the original extractor needs a fixture for certification.

| Term | Meaning | Python example |
|---|---|---|
| **L0 (Intrinsic Consistency)** | Whether rules in one package can hold together before project binding. | The package allows a service to import its own database helper while requiring queries to stay inside the database layer. These obligations can coexist. |
| **L1 (Composed Consistency)** | Whether active rules and bindings can hold together in the analyzed scope. | If another package required a service to issue SQL directly, the combined obligations could conflict. A misplaced query in one file alone does not establish a conflict. |
| **Model Merger** | The component that combines imported models and bindings and detects conflicts. | With an additional policy package, SIV would need to resolve how both policies refer to the users service. |
| **L1 Solver** | The reasoning engine used to check consistency and explore witnesses, redundancy or unreachable conditions within its scope. | A possible compliant model places the lookup in the users database package and lets the service import it. Inspecting the actual source is a separate step. |
| **Semantic Diff** (planned, v2) | A comparison of decisions made by two versions of a policy. | A stricter import rule could reject the previously allowed import of `site_name` across modules. |
| **L2 (Fidelity Evidence)** | Evidence that an implementation follows its specification or that an extractor matches expected facts. | The report labels the query rule `declarative_exact`. The Python extractor can still miss a wrapper. Testing expected query facts addresses that separate question. |

## 4. Observation & Evaluation

| Term | Meaning | Python example |
|---|---|---|
| **Extractor** | A program that reads configured inputs and emits structured observations with source locations. | `python-access` parses Python files under `app/`. It does not import the application or contact PostgreSQL. |
| **Fact** | A single observation about the inputs. | The extractor records a `py.Query` at line 5 of the users service with method `execute` and layer `service`. |
| **Fact IR / Event IR** | Line-delimited JSON formats for static entities and relations, and for proposed runtime events and coverage. | The extractor emits a query entity. The record describes the source code and says nothing about how many requests executed it. |
| **Dynamic Probe** (planned, v2) | An adapter for observing controlled test runs. | A probe could record a database call during a test request for a user profile. |
| **Live Probe** (planned, v2) | An observer of deployed behavior over a time window. | A probe could use existing traces to see which service issued profile queries in production. |
| **Coverage Obligation** (planned, v2) | A required path or operation that a runtime test must exercise. | A profile test might need to exercise both an existing user and a missing user. |
| **Fact Store** | The local SQLite store of extracted facts, with cache entries scoped to the extractor and its inputs. | `siv facts --stats` shows four queries and ten dependencies before the fix, then three and eleven. Both runs have 14 entities. |
| **Back-end Runner** | The component that executes rule implementations over the facts made available to them. | The query check reads query entities. The import check evaluates dependency attributes such as `same_module`. |
| **Finding** | A specific violation with a reason and a location when available. | The query in `user_profile()` belongs to the service layer. SIV points to `app/users/service.py:5`. |
| **Verdict** | The result of one rule for a run. | The query rule reports `FAIL`. The import rule reports `PASS` because access from one service to another is allowed and all other observed imports comply. |
| **Verdict Aggregator** | Combines back-end results for each invariant and accounts for errors and missing evidence. | Each sample rule has one declarative implementation. The passing import check cannot cancel the query violation. |
| **Coverage** | The scope of evidence available to a check. | The original run checks four queries. Restricting the input to the original users controller leaves one dependency and zero queries. |
| **`NO_EVIDENCE` vs. `SKIPPED`** | A requested check lacks required evidence, or a check was intentionally left out. | An active opaque rule with no configured back-end reports blocking `NO_EVIDENCE`. An empty domain can pass an ordinary rule. |
| **Baseline / `BASELINED`** | A record of accepted violations. A matching finding can remain visible without blocking the run. | Freezing the original service query lets the run exit with 0. Adding a query in the controller still blocks it. |
| **Fingerprint** | A match key derived from the rule name and ordered entity identifiers. | The service query has ID `app/users/service.py:Query:execute:1`. Its line number is a location hint. A query on line 5 of the controller has a different ID. |
| **Stale entry** | An accepted violation that no longer occurs. | After the service delegates to `find_user()`, the obsolete entry blocks the default run until the team prunes it. |
| **Tolerance Regime** | The policy for handling existing violations and exceptions. | A strict rollout blocks the original service query. A baseline lets the team defer it while rejecting new violations. |
| **Blind spot** | A limitation that can hide a violation or produce a false alarm. | The extractor recognizes method names. It can miss an unfamiliar database wrapper or mistake an unrelated `execute` method for SQL. |
| **TCB (Trusted Computing Base)** | The components and assumptions that must be reliable for a conclusion to hold. | The report depends on the Python extractor assigning the correct layer to the file and the binder exposing the intended facts. |

## 5. Outputs & Governance

| Term | Meaning | Python example |
|---|---|---|
| **`rules.siv.md` Projection** | A project guide generated from the active rules and resolved binder. | `siv emit-rules` lists both architecture rules and the mappings for queries and dependencies. |
| **Guarantee Report** | A summary of rule results, evidence, coverage and declared limitations. | The original run reports one passing rule, one failing rule and three declared blind spots for `python-access`. |
| **Exit code** | A single status for the process. | The original check exits with 1. The corrected project exits with 0. An opaque rule with no configured backend exits with 2, and a Python syntax error stops extraction with 3. |
| **Soundiness** | An approach that makes the assumptions and limits of approximate analysis explicit. | The report discloses that identifying methods by name can miss calls. A clean report covers the observations the extractor can make. |
| **Meta-Rules** (planned) | Policies governing changes to checks or their configuration. | A team could require review before anyone expands the baseline to accept controller queries. |
| **Reward Hacking** | Improving a measured result while violating the underlying goal. | Renaming a database wrapper just to hide a service query would leave SQL in the wrong layer. Calling `find_user()` moves the responsibility to the database package. |
