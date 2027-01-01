# ADR-015 — Temporal rules over explicit pairs

- **Status** Accepted for the paired-snapshot model
- **Scope** Declarative grammar, projection, L0/L1, L2 and governance replay

## Context

Checking an increase in complexity requires both the old and new value. Looking up the current ID in history loses renames and incorrectly joins reused IDs. A standing waiver for one increase could conceal a second increase after the comparison base moves.

## Decision

**Identity and typing.** A temporal extractor supplies one-to-one pairs and a Boolean modification flag under [ADR-012](012-formal-extractor-contract.md). The raw type must match within the producer and target. Project both sides independently using candidate bindings. Compare the complete set of projected root entity types on each pair. Reject mismatches before rule evaluation, including a missing root of a fused object. Subset labels may differ. An unpaired object belongs only to its declared side, even if its ID is reused. No implicit matching, change inference, revision selection or persistent history in the rule engine.

**Language.** Amend [ADR-002](002-frontend-binder-language.md) with the explicit `temporal` declaration and the `previous.` qualifier inside temporal rules. Quantification chooses a side and therefore a population. A pair can connect two different IDs. A read from the opposite side requires an existence guard. Optional values have independent presence on each side. Only the current model supports relation traversal. Reserve `modified`, `added` and `deleted` as predicate names in every declaration so a user call cannot silently change meaning inside a temporal rule. Fields remain unaffected. See [temporal rules](../spec/siv-language.md#temporal-rules) for syntax.

**Backends.** Apply ADR-005 to temporal declarations. Both temporal rules and temporal prohibitions are declarative. Package loading rejects executable manifests targeting them before verification or certification. The built-in evaluator receives both snapshots. Opaque rules in the same package keep the current-only `BackendInput` protocol and receive no historical facts or pairings.

**Solver.** Amend ADR-003 and ADR-008. Evaluate the candidate composition once over the two snapshots. Never replay its ordinary obligations over the base. Scope bounds the union of logical identities. One slot holds one addition, one deletion or one pair. A pair has matching roots, and only a pair can carry a true modification flag. Each side has its own subset hierarchy and values. A fused attribute has the same value and presence across its roots within that side. Total prohibitions authorize emptiness only on their own side. Count the string fields twice when allocating the finite equality domain. Disable per-root prefix symmetry breaking during temporal synthesis since it would force unrelated historical and current identities into shared slots.

**Historical bound classes.** In a temporal composition L1 checks each binding supplied by an active temporal extractor on both sides. A historical witness must belong to all the binding's targets in the same prior slot. It may represent a deletion. The check also intersects an ordinary historical guard with each related cross-root binding on that side. A diagnostic such as `previous:api.both` identifies the old population. An explicit total prohibition waives occupancy only on the side it targets. A current-only extractor or a manual source contributes no historical obligation. The logical cache includes the producer's snapshot capability. These checks concern possible models within scope. A valid run may still find zero historical subjects.

**Examples and replay.** Amend ADR-007 and ADR-014. Every evaluated suite with a temporal rule requires explicit `previous` and `current` blocks, including cases whose expectations mention only ordinary rules. Both blocks can be prepared in a first change while the package still uses ordinary rules. This lets protected replay carry real historical input into the later change. Reject missing context instead of interpreting it as an empty base. The same migration applies to every standalone `siv check --can-exist` input once any active composed rule is temporal. Explicit pairing fixes correspondence for named instances. The solver can still supply additional unnamed witnesses within scope. Allowing it to choose the predecessor of a named current instance would answer a different question from replaying the same example in certification.

**Extractor replay.** [ADR-014](014-verifier-governance.md) compares both original fixture snapshots and the pair metadata under each verifier. A change in correspondence is reviewable even if the affected entities and their attributes are unchanged. Project execution under governance still requires independent support for comparable temporal snapshots.

**Finding locations.** Amend ADR-010 and ADR-011 with an optional `tuple_snapshots` array. It labels every subject in declaration order if any subject is historical. A tuple without the field uses current locations. The first subject supplies the file and line. Historical coordinates remain useful in JSON and human output, but annotating the same path in a newer checkout could implicate unrelated code. SARIF therefore emits a logical entity location and `siv.previousLocation` evidence for a historical first subject. A current first subject keeps its physical location. Snapshot labels do not enter the fingerprint.

**Exemptions.** Temporal obligations are ineligible for both forms of project exception and for standing baselines, narrowing ADR-008, ADR-013 and ADR-014. An explicit freeze request is invalid. A bulk freeze skips temporal rules. Existing temporal baselines block evaluation. Govern changes to the policy separately. Ordinary rules retain their own eligibility requirements.

## Consequences

A project adopting a temporal rule must migrate existing scenarios and provide paired extraction before running the new policy. Typed reclassification across different roots needs explicit deletion and addition. Changes within a root can retain identity. Missing or invalid comparison input must stop execution. Snapshot acquisition and CLI availability are tracked separately under ADR-011 and ADR-012.
