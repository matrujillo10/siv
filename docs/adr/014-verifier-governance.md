# ADR-014: Governance of Verifier Changes, Exceptions and Baselines

- **Status:** Proposed for v1 review
- **Date:** 2026-12-29
- **Target:** `v1`
- **Scope:** Consumer projects, static verification, GitHub as the first approval provider

## Context

A developer or coding agent can change both the application and the verifier that judges it. A pull request can turn a failing check green by fixing the code, narrowing a binding, changing an extractor dependency, relaxing a rule or waiving existing debt. The final verdict alone cannot distinguish these actions. This creates an incentive for reward hacking.

Governance answers three questions. What changed in the verifier or in the debt the project accepts? Which guarantees could the change affect? Who, if anyone, authorized that change? Ordinary rules still describe the system. `siv check` still checks logical consistency, `siv certify` certifies packages and `siv run` checks the application. Approval cannot convert a failing application invariant into a pass.

## Decision

The consumer owns a protected `siv/governance.siv`. Evaluate the protected and proposed verifiers on **the same candidate system**, then authorize the resulting requests in a separate environment. Use the protected revision's policy to judge the PR, including any edit to the policy itself.

| Phase | Input | Output | Trust boundary |
|---|---|---|---|
| Evaluation | Protected base, candidate, dependency environments, original L2 cases | `governance-report.json` with the candidate validation exit code, evidence and resolved requirements | May execute candidate code. Has no governance credentials. |
| Authorization | Evaluation report, independent PR context, provider data, mode | `governance-result.json` and a CI decision | Runs trusted SIV without checking out or executing candidate code. |

**Manual ingestion is outside v1 governance.** The existing `siv ingest` command remains available. Governance does not require named manual sources, check that an ingestion step ran or request approval for changes to manual inputs. Rules and bindings that consume those facts remain subject to their usual policies. A source missing from both runs can therefore go undetected by the comparison.

**Reading guide**

- Policy authors can start with [inheritance](#1-consumer-policy-and-language), [protection levels](#protection-levels), [exceptions and baselines](#6-exceptions-and-accepted-debt) and [approvals](#7-approval-requests-and-provider-behavior).
- Implementers can follow the [comparison boundary](#2-the-comparison-boundary), [impact graph](#3-structural-change-and-impact), [evidence](#4-evidence-and-protection), [L2 replay](#5-l2-replay) and [crate boundaries](#8-crate-boundaries).
- CI maintainers can review [commands and reports](#9-cli-and-artifacts) and [GitHub integration](#10-github-integration-and-freshness). Reviewers can check the [acceptance cases](#acceptance-cases-for-implementation) and [deferred work](#deferred-work).

### Worked example

In the [PostgreSQL preset](../../examples/golden-set/packages/postgres-multi-tenant-preset/preset.siv), a public table supplies two classifications. Suppose a PR changes only the binding.

```diff
 bind default_tables: sql.Table where schema == "public"
-  as DataModel.TenantScoped, DataModel.DataRecord
+  as DataModel.DataRecord
```

1. The base graph links the removed projection to `multi_tenant.require_column`. The candidate graph alone has lost that path. The `DataRecord` projection still exists.
2. Both verifiers see the PR's migrations. Suppose the base covers 12 tables and reports violations on `orders` and `payments`. The candidate covers none of those 12 through this binding and both violations disappear.
3. If the rule requires Architecture review, evaluation issues a request for that rule, its declarative backend and the weakening operation. The report explains both losses. A separate rule that still uses `DataRecord` retains its own policy.
4. An eligible reviewer approves the request. Authorization checks the current PR, fingerprint, reviewer and any independent PR approval requirement. A new review can rerun authorization alone.
5. If the PR instead added the missing tenant columns and left the verifier intact, **both** verifiers would see the fix. No verifier weakening would follow from the drop in application failures.

### 1. Consumer policy and language

Add `Declaration::Governance(GovernanceDecl)` to `siv-ir` and parse it through the existing `siv-lang` entry point. Preserve spans for diagnostics. `siv-pkg` accepts one governance block only in the consuming project's `siv/governance.siv`. Reject governance declarations in dependencies, presets, rulesets and other project files. Package authors cannot grant approval rights to their own changes.

The commands and syntax below describe the proposed v1 interface. See [ADR-009](009-package-and-project-layout.md) for the existing project layout.

#### Initial policy

`siv init` scaffolds a small policy from day one. A missing file still selects built-in defaults.

```siv
governance payments {
  approvals {
    mode explicit
    allow_self_approval true
    require 1 from repository.writers
  }

  governance_changes require approval

  default {
    protection behavioral
    exceptions require approval
    baselines require approval
  }
}
```

Creation, modification and removal of the policy are protected operations. Bootstrap requires at least one explicit approval from a repository writer, including the author if eligible. The protected policy may change mode, self-approval, voters and quorum or deny changes entirely. It cannot allow a policy change without at least one vote. A candidate cannot apply its proposed relaxation to its own approval. Validate the proposed policy before accepting it. Invalid policy is a blocking configuration error, never a reason to fall back to defaults.

#### Multiple teams and property inheritance

```siv
governance payments {
  approvers architecture_team {
    github.team "acme/architects"
  }
  approvers security_team {
    github.team "acme/security"
  }

  approvals {
    mode explicit
    allow_self_approval false
    require_pr_approval true
    distinct_approvers true
    require 1 from repository.writers
  }
  governance_changes require approval

  default {
    protection behavioral
    exceptions require approval
    baselines require approval
  }

  ruleset "multi-tenant" {
    protection strict
    approvals {
      require 1 from architecture_team
      require 1 from security_team
    }
  }

  rule multi_tenant.require_column {
    exceptions deny
  }
}
```

A ruleset selector names the exact dependency key in [rulesets] in the consumer’s deps.toml. A rule selector uses the canonical rule name. Resolve each property from built-ins through project defaults, ruleset and rule. Missing properties and empty blocks inherit. A more specific declaration can tighten or relax a setting, subject to engine minimums. A declared `require` list replaces the inherited list as a whole. All requirements in the resulting list apply together. Changes to governance can have their own approval requirements.

For `multi_tenant.require_column` the example inherits explicit approval and author exclusion from the project, strict protection and both teams from the ruleset, and baseline review from the default. The rule itself prohibits exceptions. The two team requirements replace the writer requirement. This example uses a different approval policy from the single-team worked example.

- `siv-ir` stores partial declarations including optional nested approval fields. Preserve the distinction between an omitted property and an explicit `false`.
- `siv-governance` resolves a complete `EffectivePolicy` before evaluation. Keep each property's value and origin (built-in, project, default, ruleset, rule or engine minimum). This lets the report explain why an approver is needed.
- Reject unknown names, groups, rules or packages, duplicate or conflicting declarations, impossible static quorums and explicit violations of backend minimums. An unavailable provider lookup is an evidence problem, separate from malformed configuration.
- Decisions are `ALLOW`, `REQUIRE_APPROVAL` and `DENY`. For a shared change resolve each affected rule independently. All applicable requirements must hold. A denial blocks the change even if another rule allows it.

### 2. The comparison boundary

`siv-governance-eval` materializes the entire protected Git revision for v1. Copying only `siv/` can omit a script, imported binder or helper outside the package. Local evaluation includes working-tree changes in the candidate. CI compares the protected tip B with the provider’s clean merge M of B and the PR head H. Record and check all three revisions. Both verifiers inspect M. An unavailable merge is inconclusive. A valid base without a SIV project uses an empty verifier and built-in bootstrap policy. An incomplete project or malformed policy fails validation. Validate each policy against its own revision. Locally, `--against <git-ref>` overrides the merge base with the default branch. An unavailable base leaves the comparison unevaluated and blocks enforcement.

| Run | `verification_root` | `system_root` |
|---|---|---|
| Reference | Protected snapshot | Candidate system |
| Proposed | Candidate snapshot | Same candidate system |

Load two independent `LoadedProject` values through `siv-pkg`, each with its own types, resolved bindings, packages, runtime configuration and dependencies. Pass both to the runner without reloading. Resolve verifier dependencies relative to each verifier and application targets relative to the shared system. The trusted engine version stays fixed. The candidate's toolchain cannot select the engine that judges the PR.

Preserve the relative project path under each repository root. Resolve the verifier working directory, relative programs, package scripts and helpers on that side. Resolve application targets, JSON project_root and source paths on the shared system. Per-file discovery includes tracked files even if ignored, skips ignored untracked inputs, reserves .git and .siv and gives target no implicit exemption. Keep local dependency paths inside the Git snapshot. Require full Git commit IDs, isolate checkouts and verify the exact commit. A missing pin, unavailable content or escaped dependency makes comparison inconclusive. A verified local copy of the commit suffices.

Run all active rules on each side in v1. The dependency graph explains impact and selects policies. It does not prune evaluation. Compare the union of identities across revisions so removal or deactivation stays visible. Governance cannot change the candidate verdict. Authorization requires both a passing verdict and satisfaction of the governance policy.

**Application scope.** Both verifiers see the same candidate inputs. Moving a file outside configured targets can hide it from both. Review target coverage, tool suppression directives and any scripts that generate evidence. Regenerate SCIP indexes and SARIF reports with trusted tooling. An empty domain can be valid. Compare reported counts with expected inputs. Invalid relation endpoints abort projection independently on each side of a comparison. Even this check cannot prove all intended files were analyzed.

### 3. Structural change and impact

`siv-governance-eval` builds the impact graph for each revision from loaded package, language, runner and L2 data, then compares the two graphs. An edge points from an input to a consumer that could change if the input changes.

| Inputs | Consumers and relationships |
|---|---|
| Package, executable, declared file or directory, manifest, lockfile, resolved dependency | Extractor or backend implemented or configured by those inputs |
| Extractor, options, targets, file patterns, output schema | Emitted fact types, attributes and relations |
| Source fact, preset, import, binding, filter, exclusion, classification policy | Resolved entity or relation projection, including all targets and overrides |
| Metamodel entity, subset, field, enum, relation and its endpoints | Referencing predicate, rule, binding or backend input |
| Predicate, parameter, activation, solver or gate setting | Affected rule evaluation and attached backends |
| Authored scenario or extractor fixture | Rule or extractor it certifies |
| Exception or baseline | Rule whose violations it tolerates |

Tag execution, certification and tolerance edges separately. Policy resolution stays outside this graph. Build symbol-level dependencies using canonical references. Preserve predicate dependencies before inlining loses their names. Share the analysis behind the runner's `InputScope` without making `siv-pkg` depend on `siv-runner`. A declarative rule that reads `Column.name` need not be affected by an edit confined to `Column.indexed`. An opaque rule depends on its entire declared input scope.

Compare declarative constructs by resolved structure, ignoring formatting, comments and source spans. Compare executable files by contents and include dependency changes. Detect added, modified and removed nodes **and edges**. Walk old dependencies in the base and new dependencies in the candidate, then union the affected rule/backend pairs. Walk both sides of a modification. Keep the contributing paths for explanations. Merging the graphs before traversal could invent a path that existed in neither revision.

Follow relation bindings in the resolved binder, including raw extractor sources and transitive implications. Trace each relation back from its consumers. Entity bindings establish membership. The relation checks its endpoints against that membership. A rule that reads only the entity type does not acquire a dependency on every incident relation. L1 omits raw sources because they are outside the rule metamodel. Record the receiver and ordered parameter types of each reachable relation so a change to an endpoint remains visible even when both types were already in scope.

Use exact impact when guaranteed, a conservative superset when bounded, and all potentially affected active rules when unknown. A missing extractor schema invalidates the producer contract. If the protected contract cannot be loaded, report the comparison as incomplete. Disclose any expansion of the review scope and its cause. Observing the facts emitted today cannot establish the full possible output scope. An uncertain dependency widens review. A failed execution that prevents comparison makes evidence inconclusive.

#### Extractor contracts

Extend [ADR-012](012-formal-extractor-contract.md) without changing Fact IR.

- Require a schema for every extractor. Check entity types, attributes and relation names against that producer’s schema before binder filters can discard evidence. Validate endpoints after assembling the model. Derive graph edges from the same set of names.
- Resolve each executable using the same working directory and search path as its verifier. Compare executable and local file contents even if their paths are unchanged or their directories are excluded from package hashing. Custom tools may come from the provisioned `PATH`. The standard `siv-extract-sql`, `siv-extract-k8s` and `siv-extract-scip` commands always use the companions installed next to the SIV executable, even with separate search paths. Local binder imports and explicitly referenced command files must resolve within the corresponding Git checkout. A command such as `["sh", "check.sh"]` uses the provisioned shell and a versioned script.

- Require `dependencies` in `[extractor]`, including an explicit `[]` when empty. Declare helper files and directories outside the package separately from application targets. Track declaration and content changes, including removed dependencies, in impact analysis and cache invalidation.
- List third-party manifests and lockfiles as dependencies and hash the declared files and directories. The developer or CI installs packages. When runtimes differ, replace each executable search path independently, for example with `--reference-path "/opt/base/bin:$PATH" --proposed-path "/opt/candidate/bin:$PATH"`. A shared toolchain is appropriate only for compatible environments. v1 does not validate each installed transitive package. An unavailable required runtime makes the comparison inconclusive.
- Replay the protected L2 inputs with each verifier package and the dependencies of its own checkout. Native v1 executables still rely on complete declarations. Host-enforced WASM/WASI access restrictions belong to v2.

### 4. Evidence and protection

All execution paths capture raw evidence **per canonical rule and backend**, before exceptions, baseline matching or verdict aggregation. This changes the ordering of internal evidence collection described in [ADR-005](005-backend-runner.md), [ADR-010](010-verdict-aggregator.md) and [ADR-013](013-monotonic-baselines.md). Keep the ordinary verdict and its tolerance semantics. A loss in one backend must remain visible even when another still reports the same violation.

For each comparable scope, model a covered identity with its violation state. Compare the sets of covered identities and violating identities separately. Losses are base minus candidate, gains are candidate minus base. Counts summarize these differences. A gain on `invoices` cannot cancel a loss on `payments`. A change from two violations to two different violations still contains two losses.

#### Identity

- Extractors continue to assign IDs. Reject missing, blank, control-containing and reserved IDs such as `__system__` on entities and relation endpoints. Retain conflict and cross-extractor collision checks. Unresolved endpoints that compromise comparison are inconclusive.
- Use the [ADR-013 v2 fingerprint](013-monotonic-baselines.md) of canonical rule name and ordered IDs of the top-level `for` tuple. Global rules have an empty tuple. Retain the existing single-ID representation for external findings that only identify an entity. Never fabricate a tuple.
- Parameters and direct source hints stay outside violation identity. A line number embedded by an extractor in an ID remains significant in v1. A type change preserving the ID retains identity. It can still change projected coverage, violations, fixture output or a strict structural decision. Attribute changes alone keep identity but may change classification or verdict. There is no automatic identity migration.
- Store fingerprints in binary form internally where materialized. Use the same identity contract for ordinary runs, comparisons, L2 and baselines. Backend and scenario partition comparisons without changing the fingerprint format.

| Evidence state | Meaning | Consequence |
|---|---|---|
| `KNOWN` | The evaluator can identify the relevant domain and findings | Compare identities and report losses and gains |
| `OPAQUE` | The backend contract cannot expose its internal coverage | Require at least strict protection. Input counts cannot stand in for coverage. |
| `INCONCLUSIVE` | Required execution, resolution or comparison failed | Block in `enforce`. An approval cannot supply missing evidence. |

#### Protection levels

| Level | When an affected verifier change needs approval |
|---|---|
| `observational` | An observed coverage or violation identity disappears on the candidate system. Gains alone do not require approval. |
| `behavioral` (default) | All observational triggers, plus loss of protected L2 behavior, changes to protected tests or missing original scenarios for a changed rule. |
| `strict` | Any relevant structural change, even when every observed result is unchanged. |

Apply at least `strict` to opaque rules with programmatic or formal backends, global rules with no outer `for` and other checks without enumerable domains. Distinguish opacity from a failed execution. Detect removal of checks, weaker gates, parameter edits and changes to solver configuration structurally, even if no candidate finding remains to point back to the rule.

Require review at every level for removing or disabling a rule, relaxing or removing an unclassified gate, enabling trust or changing the solver. Apply project defaults to global settings. For a project-relative solver such as `./tools/solver`, resolve the executable inside each verifier’s own repository. A missing file or a link outside that snapshot makes the comparison inconclusive. Compare file digests even when the configured path is unchanged. Include the two digests in the `project_settings` change as `solver_executable`. Bare names and absolute paths use the operator’s toolchain. Review changes to those binaries and any wrapper dependencies separately.

At behavioral and strict, also review effective binder changes and changes to parameters, targets, options and pass_env affecting a rule. An observational policy checks evidence losses for those changes. Formatting and annotations do not change effective bindings.

Strict review tracks changes to a rule’s `allow baseline` declaration and its measured field even before any debt is frozen. Creating or expanding an actual grant is governed independently by the `baselines` policy.

Finite evidence has limits. A nonempty suite can miss a weakening. Teams that need review of every verifier change can select `strict`. Added failures can still block ordinary validation. General proofs of semantic equivalence or weakening via Z3 are outside v1.

### 5. L2 replay

Separate loading a suite, replaying it and certifying a package in `siv-l2`. Share execution logic with [ADR-007](007-l2-certifier.md). Governance chooses the two revisions and interprets the differences.

| Cases | Verifier | Purpose |
|---|---|---|
| Original | Base | Establish the protected behavior |
| Same original cases | Candidate | Detect changes even when the PR also edits the tests |
| Candidate | Candidate | Ordinary package certification, independent of governance |

**Rule scenarios.** Return scenario identity, category, expected and actual verdicts, pass status and backend evidence. Compare within scenario, rule and backend using the universal violation fingerprint. A negative case that goes from three violating tables to one still reports `FAIL`, yet two protected identities disappeared. Require approval for these losses. New violations alone do not trigger weakening review. A separate certification failure remains a failure.

Count negative evidence only for a rule and backend that actually failed on the protected base. In `l2/scenarios/`, the case must also specify FAIL for that rule. During migration, a case in the retired `negative/` or `mutants/` bucket needs only that observed failure. A package-wide failure alone gives no credit to any individual rule.

A protected `l2/scenarios/` file may predate the scenario-only package
check. Replay still parses the file and requires named failing rules. It
keeps only the original scenario declarations. Each verifier supplies
its own production definitions, so an old helper cannot enter scope via
a fixture. A change that moves an unused helper out of that directory
can be evaluated in one review. Testing and certifying the active package
still reject any helper left in the suite.

Replay affected packages and extractors, widening when impact is uncertain. Protect edits and deletions of existing `l2/scenarios/` files, including author-supplied regression mutants. During migration, read the protected base’s retired `positive/`, `negative/` and `mutants/` buckets for replay only. Preserve their paths and replay the same original facts on both verifiers. Compare the original finding fingerprints for each failing rule/backend pair. Moving or removing a witness remains reviewable. New test and certification runs still reject retired buckets and bare failures. Protection includes pass-only shared scenarios because editing one file can change expectations across the package. A pass-only scenario supplies no negative evidence. Validate named expectations against the original declarations. When replaying the original facts on the candidate, retain the expectations for surviving rules even if another rule was removed. Use the original failing rule/backend pairs to attribute the edit. When attribution is ambiguous, include all possible consumers. A deliberately removed rule or backend loses its original evidence and can be reviewed. A missing result for a still-active check remains inconclusive. Allow additional scenarios. A recognized incompatible metamodel change that prevents replay needs explicit review. Unexpected replay errors are inconclusive. Keep synthetic Z3 worlds in ordinary certification only.

**Extractor fixtures.** Partition comparisons by extractor and fixture identity. Replay the original inputs and options against both extractors. Retain complete fact records temporarily so the comparison can explain changes to IDs, types, attributes and relations, including their endpoints. Compare by content independently of emission order. Added facts can also weaken a check. Under behavioral protection, any such addition, removal or modification requires review. For example, changing `requests.post` from `external_io` to `function` can hide an I/O violation while preserving every entity ID and both counts.

For a paired extractor, both verifiers read the original fixture’s `input/previous/`, `input/current/`, options and oracle. Each runs with its own project root and PATH. Partition fact identity by snapshot as well as owner. A predecessor ID or `modified` flag change modifies the current entity even when all facts are otherwise identical. Large samples may omit the raw payload but retain snapshot and correspondence evidence, hashing lengthy predecessor IDs. A change between ordinary and paired input modes cannot replay the same contract and makes the comparison inconclusive. Fixture replay supplies package evidence only. A project that needs temporal extraction still lacks comparable project execution and remains inconclusive.

Under behavioral or strict protection, changes to or deletion of existing fixtures, including expected facts, require review. A changed extractor with no original fixtures also needs review. Newly supplied fixtures cannot substitute for missing protected evidence. New fixtures are allowed. Keep the fixture verdict against `expected.facts.jsonl` separate from the cross-revision comparison. Derive fingerprints for review and retain only the relevant differences in the report. Ignore standalone line and source_file hints when ownership is unchanged. An ID or owning scope change remains significant.

**Consumer integration cases.** `siv test --integration` deliberately omits project waivers, baselines and manual facts so an exemption cannot hide a broken binding. These are project assertions, separate from protected package L2 evidence. Neither behavioral nor strict governance replays the consumer suite. Run the command in CI and review changes to `siv/integration/` as project tests. Deleting a consumer case alone does not require a governance authorization.

In `siv test` and `siv certify`, for ordinary `per_target` and `per_file` extractors, select the fixture with the most input files and check identity across clean roots, reversed file creation order and cached/uncached executions with fixed dependencies and options. IDs, types and relation endpoints must agree. Paired fixture replay always runs uncached and compares correspondence on both snapshots.

### 6. Exceptions and accepted debt

Apply exceptions to raw findings first, then match remaining failures against baselines. Evaluate the original facts before filtering so an exempt entity can still serve as a witness for another violation. Keep `EXEMPTED` and `BASELINED` visible as distinct dispositions. Never count either as evidence that the verifier stopped detecting a violation.

Illustrative named exception in `siv/exceptions.siv`, extending [ADR-002](002-frontend-binder-language.md) with a stable name, metadata and repeatable comments.

```siv
exceptions payments {
  except legacy_state on architecture.no_process_state
    for payment_workers
    when name == "legacy_cache"
    because "The worker is being replaced."
    metadata {
      owner = "payments"
      expires = "2027-04-01"
    }
    comment "2026-12-20" by "maintainer" "Migration started."
    comment "2026-12-27" by "reviewer" "One worker remains."
}
```

Support a specific violation fingerprint or a predicate scope. Evaluate every predicate independently in SQL against raw violations. Overlapping matches count once for disposition and separately for staleness. The report counts distinct violation fingerprints per declaration in `exception_usage` and across declarations in `exempted_violations`. It retains each backend observation in `exempted_findings`. A fingerprint exception matches a concrete finding after evaluation. All exceptions are excluded from Z3. Opaque rules support only fingerprints. All findings with the same rule and backend-reported entity ID share a fingerprint. Govern newly exempted identities per rule and backend even when the exceptions file is unchanged. Report concrete scope impact. Permanent exceptions are valid. Metadata is arbitrary key/value data. `expires` is informational for possible reminders. There is no expiration state, ticket field or date-based enforcement. Comments are editable history and cannot authorize a change.

| Operation | Governance treatment |
|---|---|
| Add an exception | Apply the effective exception policy, including automatic allowance or prohibition |
| Rename an exception | Remove and add under the new name. Apply the addition policy. |
| Change `on`, `for`, `when` or the targeted fingerprint | Reapply policy even for a narrower scope. Prior approval does not transfer. |
| Edit `because`, add/edit/delete comments or metadata, including dates | No reapproval |
| Remove an exception | No reapproval |
| Create or grow a baseline | One debt-acceptance operation for newly admitted fingerprints, even if total size falls |
| Only remove baseline entries | No reapproval |

A stale exception matches no raw violation on a conclusive run and blocks both validation and governance until cleaned up. A predicate requires a nonempty raw domain to establish staleness. For example, the absence of any delete operation in a billing sample tells us nothing about a retention predicate for deletes. An exact fingerprint can be checked directly against the complete raw findings. Exception guards are type-checked. Only runtime evidence establishes whether they matched. Report exceptions for inactive rules separately. They have no effect and cannot become stale until their rules are evaluated. Never infer staleness from incomplete evidence. While the raw violation exists, its exemption preserves any prior baseline entry and prevents recording a new one (ADR-013). Governance approval does not bypass the independent `siv baseline check` command or ordinary stale-entry checks.

### 7. Approval requests and provider behavior

Group requests by rule, backend and operation. An exception edit with no newly exempted identities generates one rule-level decision. Otherwise attach the edit to each backend that gained exemptions. A baseline admits debt once per rule. SARIF shows the full exemption count and at most ten examples. The ordinary JSON report retains all exempted findings. Represent project-wide operations such as policy changes explicitly. Keep project-wide approvals separate from unrelated rule approvals. A request includes the relevant change, effective policy, required groups and evidence explaining the decision.

**Two distinct identities.** A violation fingerprint identifies a finding. A request fingerprint identifies what someone authorized. Compute the latter from a deterministic representation of repository and PR context, operation and scope, relevant base-to-candidate change and impact, and effective policy including applicable approver definitions. Omit unrelated commit churn, source spans, explanatory provenance, formatting, comments and exception justification or metadata. A policy edit still receives its own review even when the effective rule policy stays identical.

Evaluation reports are bound to exact revisions. The base and head SHAs identify the evaluation and are excluded from the request fingerprint. An approval can survive a new evaluation of the same PR if its request fingerprint is unchanged and provider eligibility still holds. Keep full digests for comparison. Require the full GOV- identifier in commands. The abbreviated examples below are for display only. Include complete sorted identity digests for losses, new exemptions and debt, even when the visible sample is truncated.

| Mechanism | Authorization rule |
|---|---|
| Explicit | Resolve a provider comment such as `/siv approve GOV-8f3a21bc` to the exact request. An ordinary review alone cannot satisfy explicit mode. |
| Implicit | A qualifying review can approve requests present in the trusted evaluation report for the reviewed revision. Intersect its fingerprints with current requests. Without that historical evidence require a fresh approval. |
| Revocation | `/siv revoke GOV-8f3a21bc` and `/siv revoke all` withdraw the caller's approvals. Honor subsequent withdrawals, dismissed reviews and loss of eligibility. An older implicit approval cannot undo a later revocation. |

Resolve current repository writers (`repository.writers`), named users (`github.user`) and team membership (`github.team`). Count eligible identities toward each quorum. `distinct_approvers` controls reuse of one eligible person across required groups. An identity cannot fill two seats in a single quorum. `allow_self_approval` controls PR author eligibility. SIV sees provider identities and cannot distinguish a human from an agent sharing an account.

`require_pr_approval` independently requires a current approved PR decision when enabled. If the provider supplies no aggregate decision, require an eligible non-author approval of the current head with no outstanding request for changes from another eligible reviewer on that head. A SIV command does not create a provider review or bypass branch protection. Even a valid explicit self-approval can leave the PR pending. Report insufficient votes as pending and unavailable evidence needed to determine authorization as inconclusive.

Only an exact command on the first line counts. Subsequent lines are explanations. Ignore edited approvals. Honor a still-valid edited revocation. A deleted or overwritten command is unavailable. Order votes by provider time per actor and request. Withdrawal wins ambiguous ties. While the revocation is visible, only a later explicit approval restores the vote. Deleting the revocation or editing away the command can make a previous approval count again. For implicit reviews require the latest unambiguous trusted report for that head completed before the review. Missing or expired history leaves a pending request. Defaults are distinct approvers across groups and no independent PR approval. When enabled, require approval on the current head. Identity is scoped to the provider instance, with stable provider IDs.

Use provider history and trusted CI reports without a separate approval ledger. Recheck live eligibility on authorization events. v1 trusts the CI that produced the artifact. Matching repository, PR and revision fields catches a stale or misplaced report but cannot prove its integrity against a malicious producer.

**Who can change the report?** A PR that changes native extractors, helpers, backends, their dependencies or code run during evaluation setup can forge the unsigned report, even under strict protection. This includes installation scripts and index generators. Require independent code owner review of those paths before trusting a green status. Job separation keeps approval credentials away from that code but cannot authenticate the report. Use v1 with trusted native code and runners. Isolation of native code from the producer, signing and independent provenance verification are deferred.

### 8. Crate boundaries

| Component | Responsibility |
|---|---|
| `siv-cli` | Select commands and modes, wire the provider, render reports, map exit codes and scaffold projects |
| `siv-ir` / `siv-lang` | Represent, parse and diagnose declarations, preserve canonical references and source locations |
| `siv-pkg` | Load one project, resolve its packages and binder, restrict governance placement and expose resolved inputs |
| `siv-runner` | Execute one verifier per call, manage evaluation sessions, produce raw evidence, compile domain and comparison queries, return differences |
| `siv-store` | Own SQLite infrastructure, attach databases, maintain indexes, isolate stores and execute queries |
| `siv-l2` | Load and replay original cases, expose individual results and independently certify packages |
| `siv-governance-eval` | Materialize revisions, build impact graphs, orchestrate runner and L2, interpret evidence and group requests |
| `siv-governance` | Resolve policies, own request and provider contracts, validate reports and authorize votes |
| `siv-github` (new) | Implement the `ApprovalProvider` interface defined by `siv-governance`. Keep GitHub API details in the adapter. |

Keep the provider adapter and authorization core independent of the runner, SQLite, L2 and Wasmtime in Cargo. Authorization consumes the resolved report as data. It has no execution path through the runner, extractor host or L2 certifier.

#### Session ownership and storage

The evaluation caller owns two `siv-runner` values of type `EvaluationRun`. Each owns its evidence and scratch directory. Comparison borrows both runs. Dropping the runs releases the temporary stores. Retention may affect cost and lifetime, never the semantics of a rule.

| Command | Retention | Storage |
|---|---|---|
| `siv run`, ordinary baseline operations | `Summary` | Existing persistent FactStore and connection-local projections. Keep findings and fingerprints needed for normal reporting. |
| `siv govern`, `siv govern evaluate` | `Comparable` | Two fresh independent databases for the session |
| `siv run --govern` | `Comparable` | Same two databases. Reuse the candidate result for normal validation. |
| `siv govern authorize` | None | No FactStore |

For `Comparable`, create the projected `mm_entities`, `mm_members`, `mm_bound_classes`, `mm_attrs` and `mm_rels` as regular tables inside each disposable database. SQLite `TEMP` tables are private to the creating connection. Share projection logic between modes.

After both runs finish, `siv-store` attaches both session databases to a comparison connection. `siv-runner` compiles comparable domains from the same semantics as ordinary coverage, using each side's resolved verifier before tolerances. Expose summary, comparison and on-demand difference queries through opaque handles. Keep SQL and SQLite handles out of governance.

Use indexed membership checks and directional `NOT EXISTS` queries for lost and gained identities. For multi-variable rules compare ordered tuples. Avoid transferring the complete covered product to Rust or writing every covered tuple to a fingerprint table. Compute exact totals and retrieve differences on demand. A complex domain can still require significant work inside SQLite. Measure query plans and cardinalities before adding specialized optimizations.

Finish the portable report before dropping the session. Clean up temporary databases and workspaces on success and normal error returns. Abrupt process termination may leave temporary files behind. Keep normal persistent caches untouched. Cross-session governance caches are deferred. Do not import the ordinary manual fact store into either temporary database. For arity changes treat all old identities as losses and new ones as gains. Qualify attached schemas, stream sorted differences into a digest and retain only bounded samples and full counts.

### 9. CLI and artifacts

Governance is opt-in locally and intended for CI. The protected CI configuration supplies the mode. `siv run` alone remains suitable for pre-commit. The following commands are the v1 design.

```bash
siv init
siv init --ci github

siv run
siv run --govern --against origin/main
siv govern
siv govern evaluate --against "$BASE_SHA" --report governance-report.json

siv govern authorize governance-report.json \
  --provider github --repository acme/payments --pr 42 \
  --mode enforce --format markdown --report governance-result.json
```

- `siv govern` aliases `siv govern evaluate`. Evaluation supports `--project`, `--against`, `--no-cache` and `--report`. Candidate consistency is mandatory in the protected workflow and in `siv run --govern`. The historical `--l1` argument on `govern evaluate` is accepted for deployed workflows. A passing evaluation produced without consistency checks cannot authorize a change or supply approval evidence. Regenerate it with the current verifier. The reference verifier only supplies comparison evidence. Comparisons use isolated stores and cannot reuse a local L1 result. L1 requires Z3. It can show local requirements without credentials. `siv run --govern` still reports and enforces ordinary validation failures.
- `authorize` requires the evaluation report. Resolve provider, repository and PR independently from trusted CI context or explicit arguments. Never infer them solely from the report. Verify live base and head SHAs. Missing context or a mismatch prevents authorization and requires corrected context or fresh evaluation.
- Both governance commands support `--format human|json|markdown` with `human` by default. `--report <path>` writes JSON independently of console format. Keep machine-readable output free of progress logs. SARIF stays with `siv run`.
- Only `authorize` takes `--mode audit|enforce`. Default to `enforce`. Audit preserves the actual decision in the report.

#### Report contracts

Both artifacts carry a schema version and revision context. Keep the request and evidence fingerprints distinct in the wire format. Local previews without a PR cannot serve as proof for a different CI context.

| Artifact | Required information |
|---|---|
| `governance-report.json` | Repository, PR when available, base/head SHAs, `validation_options`, `validation_exit_code`, evaluation completeness, affected components and paths, policy decisions, grouped request IDs and full fingerprints, resolved conditions, evidence states, coverage and violation deltas, relevant identities and blocking diagnostics |
| `governance-result.json` | Same context, evaluation time, `validation_options`, `validation_exit_code`, mode, overall status and counts, request identity and decision, evidence summary, required and received votes, provider references, approval validity, PR approval state and pending or blocking reasons |

Both `govern evaluate` and `run --govern` record the exit code and validation options from the candidate execution used for comparison. Both reports expose `l1` and `allow_stale` under `validation_options`. Only `run` accepts `--allow-stale`. The evaluation status describes governance alone. Authorization combines it with validation, even with no requests or a full quorum. Code 0 permits normal authorization, 1 adds a denial, 2 makes the result inconclusive and 3 adds a technical error. Apply the usual status precedence. A missing verdict is inconclusive. A report missing the required options is malformed. Regenerate earlier development reports before use. The application verdict is independent of request fingerprints.

A request requiring approval needs a complete comparison and conclusive candidate validation (exit `0` or `1`). For incomplete comparisons, absent validation, `NO_EVIDENCE` or technical errors, report the request as `INCONCLUSIVE` with reason `INCOMPLETE_EVALUATION` and count no votes. The same test applies to the historical evaluation used for an implicit vote. A conclusive application violation still denies the merge regardless of votes.

The first report carries enough resolved policy to authorize independently. The second summarizes evidence and links back by fingerprint. Raw databases stay ephemeral. Retain reviewed evaluation reports as CI artifacts for implicit approvals. Persist no provider credentials in either report.

For example, these excerpts describe one request before and after a valid explicit vote while the general PR approval is still missing. Identifiers are shortened for display.

```json
{
  "id": "GOV-8f3a21bc",
  "rule": "multi_tenant.require_column",
  "backend": "declarative",
  "operation": "verifier_weakening",
  "evidence": {
    "coverage_lost": { "count": 12, "digest": "a41e…", "sample": ["2c88…"] },
    "violations_lost": { "count": 2, "digest": "f9c3…", "sample": ["2c88…", "f5b4…"] },
    "reasons": ["coverage_loss", "violation_loss"]
  },
  "policy": {
    "decision": "REQUIRE_APPROVAL",
    "mode": "explicit",
    "require_pr_approval": true,
    "requirements": [{ "count": 1, "from": { "github_team": "acme/architects" } }]
  }
}
```

```json
{
  "id": "GOV-8f3a21bc",
  "status": "PENDING_APPROVAL",
  "requirements": [{ "from": { "github_team": "acme/architects" }, "required": 1, "received": 1, "satisfied": true }],
  "pr_approval": { "required": true, "satisfied": false },
  "pending_reasons": ["PR_APPROVAL_REQUIRED"]
}
```

#### Exit codes

Reuse [ADR-011](011-cli-surface.md) numeric codes. Standalone evaluation exits `0` if it produces a valid evaluation report, including a denial or a documented inconclusive comparison. A technical error preventing a valid report exits `3`. Combined `siv run --govern` enforces ordinary validation plus the local governance result, leaving required votes pending. For mixed governance outcomes use DENIED, INCONCLUSIVE, PENDING_APPROVAL, PASSED in descending precedence and track completeness independently. Missing permissions are inconclusive. Network failures, server errors and corrupt provider data are technical errors. CI must require the authorization result to enforce governance. Evaluation success alone never authorizes a merge.

| Authorization status | `enforce` | `audit` |
|---|---:|---:|
| `PASSED` | 0 | 0 |
| `PENDING_APPROVAL` | 1 | 0 |
| `DENIED` | 1 | 0 |
| `INCONCLUSIVE` | 2 | 0 |
| `ERROR` | 3 | 3 |

Only pass when every applicable requirement is satisfied and no blocking condition remains. Use structured results to distinguish statuses sharing an exit code. A technical failure must remain visible in either mode. For example, a readable report for a different PR is inconclusive, while a report that cannot be parsed is a technical error.

### 10. GitHub integration and freshness

Install the [evaluation](../../crates/siv-cli/templates/siv-governance-evaluate.yml) and [authorization](../../crates/siv-cli/templates/siv-governance-authorize.yml) examples with `siv init --ci github` at the repository root. Generate separate evaluation and authorization workflows, preserve existing files and leave subsequent updates to maintainers. Plain `siv init` includes governance policy only alongside the usual project files. Maintain the templates manually after installation. Protect both workflow definitions and use a trusted SIV binary supplied outside the PR. Workflow integrity is an operator responsibility.

1. Set the repository variables `SIV_BINARY_URL` (an HTTPS URL for the standalone Linux executable) and `SIV_BINARY_SHA256` (its expected digest). Provision both extractor environments in evaluation. If using standard extractors, install the corresponding trusted companions alongside `$RUNNER_TEMP/siv`. Preserve the workflow filenames and the evaluation workflow name for event and artifact lookup.
2. Install the authorization workflow on the default branch. It uses `gh` on the runner and can use an optional `SIV_APPROVAL_TOKEN` secret when the repository token lacks access. Never pass this token to evaluation. Require the authorization result in enforcement mode. Put required checks directly on `govern evaluate`. A separate run can give a different verdict and cannot replace the validation recorded during comparison.
3. Assign trusted owners to `/.github/workflows/**`, CODEOWNERS itself, native verifier code, dependencies and evaluation setup scripts. [Require code owner reviews](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/customizing-your-repository/about-code-owners) and restrict who can modify or bypass these controls. Install or update both templates together through the repository’s trusted maintainer process before requiring the status. Authorization compares the two workflow files at the protected base and the actual merge. A PR cannot replace its evaluator and use the result to approve that replacement. Updating the templates themselves requires separate maintainer review.
4. Validate the templates on a test PR with your branch rules. Require `siv/governance` on the test merge and [select the expected GitHub App](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-protected-branches/about-protected-branches#require-status-checks-before-merging) as the source. With any source allowed, other writers can publish the same status. The templates use GitHub Actions for both pending and final updates. Code owner review gates merging but does not prevent branch workflows from running. Pinning GitHub Actions still trusts other workflows with status write access. If untrusted writers can run such workflows, prevent them from writing statuses or isolate both updates behind a dedicated app whose credentials are available only to trusted authorization jobs. In the latter case require that dedicated app as the source.
5. Confirm that a failed application blocks merging even with no requests, a passing application with the required votes succeeds, the authorization token can resolve writers, reruns select the latest report and changes to the evaluation workflow block authorization. Evaluation writes the Markdown summary and uploads JSON. The trusted workflow retrieves the matching artifact and publishes the status. Use the manual dispatch with a PR number to recheck votes. After a revision mismatch, refresh evaluation first.

- Verify both parents of the current test merge. Retry briefly while GitHub computes it. If it remains unavailable, stop without posting success on the shared head. GitHub documents [which commit supplies the required status](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/troubleshooting-required-status-checks#conflicts-between-head-commit-and-test-merge-commit).
- Keep an active evaluation pending. Name reports by workflow attempt. For implicit votes, match the historical producer file against the trusted version and use the latest evaluation job completed before the review. Failed or missing evidence for that attempt invalidates reuse. A rerun after the review cannot retroactively authorize it.
- Run evaluation and authorization in isolated environments. Give checkout the minimum access needed and disable credential persistence. Never supply organization credentials to code under review. Use a protected authorization workflow and trusted binary. Treat the evaluation artifact only as data.
- Use the job's repository-scoped `GITHUB_TOKEN` with appropriate read permissions for PRs, reviews, comments, repository roles and artifacts. The [repository permission lookup](https://docs.github.com/en/rest/collaborators/collaborators#get-repository-permissions-for-a-user) requires `Metadata: read`. Team checks need organization `Members: read`. Let CI inject an appropriately scoped GitHub App token or fine-grained personal token when required. Credentials belong in the environment, outside `governance.siv`. Missing required access produces `INCONCLUSIVE`.
- On PR open, reopen or head update, evaluate and authorize. On a relevant review, dismissal, explicit approval or revocation, rerun authorization alone if the evaluation still matches. Ignore ordinary comments. Never reuse an obsolete report as the current evaluation.
- An advance of the base branch alone does not trigger a sweep of open PRs. At the next authorization, reject stale revision pairs and request fresh evaluation. Reuse only unchanged requests with still-valid approvals. The consumer chooses whether to require up-to-date branches.
- The result reflects the last check. A later team membership change or new base commit can leave an earlier green check visible until the next relevant event. There is no periodic refresh or final merge-time recheck in v1.

## Consequences and alternatives

- Comparing two verifiers on one application snapshot separates genuine application fixes from changes in the checks. Comparing the historical application with the candidate would conflate both.
- Two complete executions and L2 replay cost CPU, disk and time. The common runner preserves pre-commit behavior. Separate authorization avoids repeating extraction on every vote.
- Exact identity differences expose substitutions that counters miss. Comparing resolved declarations reduces noise from formatting. Conservative propagation can ask for unnecessary reviews when dependencies are unknown.
- A protected policy and isolated authorization limit what project code can authorize. Native code and CI-produced evidence remain trust assumptions. A compromised CI producer, undeclared native dependency or shared account can defeat stronger claims about provenance or human intent.
- A single combined job would expose authorization credentials to executable changes. A shared writable cache could contaminate the reference run. A central approval service would add an operational dependency to local, self-managed SIV.

## Acceptance cases for implementation

| Case | Expected behavior |
|---|---|
| Fix only application code, keeping both verifiers identical | No governance request caused solely by the fix |
| Remove one binder target, preserve another | Report the removed edge and affected base consumers |
| Swap two covered or failing identities at unchanged counts | Detect both losses and gains |
| Change a shared helper or lockfile only | Trace direct and transitive consumers, then apply all relevant policies |
| Missing producer schema versus unverified pinned package | Reject the former, mark the latter inconclusive |
| Drop findings from one backend while another still fails | Preserve the individual loss before aggregation |
| Edit a rule and delete its negative case in one PR | Replay the original case and report the test change |
| Change an extractor attribute without changing IDs or counts | Explain the old and new values on the original fixture |
| Change only an exception comment, reason or date | No reapproval or date-driven expiration |
| Add one baseline fingerprint and remove another | Govern the addition even at unchanged size |
| Relax governance and request an exception in the same PR | Judge both operations under the protected policy |
| Candidate validation fails, a separate run passes and all votes are present | Deny authorization using the candidate verdict recorded during comparison |
| Authorized reviewer revokes a vote or loses membership | Recompute eligibility at the next authorization |
| Change the base while authorization is pending | Reject the old evaluation, preserve eligible votes only for unchanged requests after reevaluation |
| Run identical checks under `Summary` and `Comparable` | Same findings, coverage and application verdicts |
| Run authorization with only report, trusted context and provider access | No execution of project code and no dependency on temporary stores |

## Implementation plan and review order

1. **Language and storage contracts.** Exercise parser errors, alias resolution, named and legacy exceptions, ID validation, monorepo roots, Git ignore selection and dependency-only cache invalidation.
2. **Independent engine work.** In parallel, test authorization using normalized provider events, compare two temporary runner sessions on identical inputs, and replay protected L2 scenarios and fixtures. Check the authorization dependency tree independently.
3. **Integration.** Join both revision graphs, evaluate against the base policy and bind each request to its structural and observed changes. Validate bootstrap, relaxed gates, changed dependencies and debt growth using temporary Git repositories.
4. **Delivery.** Exercise the CLI, report round trips, sample workflows, workspace tests and linting. Review all changes in one PR. Independently review reward hacking, evidence and provider behavior before merge.

## Deferred work

When an executable manifest targets a declarative rule, migrate the verifier with the previous SIV version first. Review removal of the extra backend or its replacement with a distinct opaque rule under the existing governance policy. After the migration reaches the protected base, upgrade SIV. The new loader rejects retired executable targets in either snapshot. Reading legacy scenario data for replay grants no permission to run a retired verifier.

Before enabling governance on an existing project, migrate both revisions to manifests with explicit extractor dependencies. Retain legacy unnamed predicates for compatibility. New fingerprint exceptions require names. Cross-session caches, automatic runtime provisioning, installed-package inventories, historical comment recovery, hostile native code isolation, exceptional termination cleanup and signed provenance remain outside v1. Measure multi-variable domains before adding specialized fast paths. Revisit changes to the violation fingerprint only as a versioned migration.

Future extensions include semantic diff via Z3, sandboxed extractor access, cross-session cache reuse, an official reusable GitHub Action and stronger artifact provenance. See the [roadmap](../roadmap.md).

## Migration across the baseline permission change

A repair may delete a legacy baseline that lacks author permission. The protected reference warns and evaluates raw findings. The proposed verifier must pass the ordinary permission check. If it restores permission while retaining entries, they are subject to the protected growth policy in ADR-013.
