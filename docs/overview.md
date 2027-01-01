# `siv` Overview

`siv` (**System Invariant Verifier**) is a check engine for defining, porting, composing, analyzing, and enforcing engineering rules across an entire software system—**code, data schemas, component boundaries, declared infrastructure, deployment configuration, and runtime behavior**.

---

## 1. The Problem

1. **Rules live in prose** (wikis, code reviews, `AGENTS.md`) and drift away from reality with no mechanical enforcement.
2. **Mechanical checks are one-off scripts** hard-wired to one repository's folder paths and conventions, making them non-portable.
3. **Reviewing custom checks is as expensive as reviewing code**, shifting the review bottleneck up one layer instead of removing it.
4. **No one checks rule-set consistency:** as rules grow or packages are combined, rules silently contradict each other or impose unstated architectural constraints. When AI agents operate against deterministic gates, contradictory rules either stall the agent or push it into unintended bypasses (*reward hacking*).
5. **Checks hide their blind spots:** tools conflate the desired *invariant* (the property that must hold) with the *check* (an imperfect procedure approximating it) without declaring what the check cannot see (*soundiness*).
6. **System layers are verified in silos:** code linters, IaC policy scanners, and runtime monitors do not share a model, leaving **cross-layer invariants** (e.g., `worker timeout < gateway timeout < ingress timeout`) unchecked.

---

## 2. Scope & Boundaries

### What `siv` is
- An open engine to author, import, compose, analyze, and run engineering rules across **all system layers**—individual rules today, and (`v2`) complete, pre-verified **System Templates** (executable reference architectures spanning code, data, infra, and deployment).
- Designed for **gradual adoption** on existing (legacy) codebases and stacks.

### What `siv` is NOT
- **Not a new programming language**—it works alongside existing languages and frameworks.
- **Not an infra provisioner or orchestrator**—it verifies and governs declared/deployed infra; it does not replace Terraform, Kubernetes, or CI runners.
- **Not an APM or production auto-remediator**—for post-deploy checks it *consumes* existing observability signals (OpenTelemetry, Sentry, cloud APIs) rather than building instrumentation or mutating live systems.
- **Not a business-logic engine**—it governs *system properties* (security, multi-tenancy, reliability, consistency, evolvability), not application-specific business rules.
- **Not perfectionist verification**—it explicitly declares partial guarantees and blind spots, and does not attempt to prove formal equivalence between explanatory prose and logic.

---

## 3. Mental Model (5 Building Blocks)

Every part of `siv` fits into five plain concepts:

1. **The Laws (`Metamodel`, `Rule`, `L2`; `System Template` in `v2`):**
   - A **Metamodel** defines an abstract vocabulary for a domain (e.g., `Table`, `Column`, `OutboundCall`, `Timeout`).
   - A declarative **Rule** runs on the built-in SQLite evaluator. An **opaque rule** delegates to one or more executable backends in its own package. Each backend declares its regime and blind spots.
   - **L2 (Fidelity Evidence)** checks each rule against authored examples. It also compares SQLite and Z3 on generated models for declarative rules. For opaque rules, an empirical certificate records agreement on the tested scenarios.
   - *(`v2`)* A **System Template** bundles multiple metamodels and already **L0-consistent** rules into a reusable cross-layer archetype.

2. **The Plug (`Binder`):**
   - Connects generic rules to a concrete project's entities and unifies component identities across layers (e.g., matching a code service, a DB schema, and a K8s ingress).
   - **Intensional (global by default):** maps classes of facts (e.g., *"every table in schema `public` except explicit exclusions"*) rather than hand-listing instances, so new files created by humans or agents never slip past rules silently.
   - **Modular & importable:** teams import reusable stack presets and split local overrides by layer or service.

3. **The Law Judge (`Composer & L1 Engine`):**
   - Merges imported metamodels via the project's Binder and checks **L0** (intrinsic consistency inside a package) and **L1** (composed consistency across packages after binding). Use `siv check` to analyze the model without running extractors. Ordinary verification also requires a successful L1 result.
   - Detects contradictions, redundancies, dead rules, and derived obligations—surfacing gaps in the engineer's model so they explicitly resolve them (adjust bindings or refine a conflicting rule).

4. **The Eyes & Judgment (`Extractors`, `Probes`, `Fact Store`, `Runner`):**
   - **Extractors** (static) read declared artifacts (code, SQL, IaC, manifests); **Probes** (`v2`) observe test executions (*dynamic*) or existing production telemetry (*live*). Both are shareable per technology stack and form the system's **Trusted Computing Base (TCB)**.
   - Extracted facts land in a cached, diff-based **Fact Store** so artifacts are not re-parsed for every rule.
   - The **Back-end Runner** executes rule Back-ends deterministically over the Fact Store, applies **tolerance regimes** (strict, monotonic baselines, typed exceptions), and feeds the **Verdict Aggregator** to produce consolidated verdicts (`PASS`, `FAIL`, `ERROR`, `NO_EVIDENCE`, `SKIPPED`).

5. **The Outputs (`rules.siv.md`, `Guarantee Report`, `Governance`):**
   - **`rules.siv.md` projection:** generates concrete, project-instantiated instructions for AI agents at the repo root from active rules + Binder (preventing drift between docs and gates), linking to each rule's self-contained detail.
   - **Guarantee Report:** transparently shows what passed, under which regime, at what L2 strength, which rules are opaque (excluded from L1), and what blind spots remain.
   - **Meta-rules & Governance:** rules about the rules themselves—blocking unapproved gate weakening and flagging stale exceptions.

