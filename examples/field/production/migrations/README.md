# Two branches pass separately and leave two migration heads together

A photo gallery has one initial migration. Two developers each add a
revision that names it as a parent. The proposed merge contains both
revisions. Which one is now the latest?

The [production setup](../README.md) used eight rules for migration
history and configuration. This independent example demonstrates two
checks using four small Python metadata files. It does not include the
project's code or require a database.

## Reproduce the review

From the SIV checkout root, use the [source CLI](../../README.md#select-the-source-cli)
with Python 3.12 and Z3. Review the [extractor](extractor/extract.py)
and [driver](run.py) before running them.

```bash
python3 examples/field/production/migrations/run.py
```

The driver certifies both packages, checks the
[split](siv/integration/split.toml), [merged](siv/integration/merged.toml)
and [hidden cycle](siv/integration/hidden-cycle.toml) fixtures and changes only a temporary copy. It models each tree by
changing the files present. A successful replay exits 0.

| Files after the initial revision | Expected decision |
|---|---|
| Albums only | PASS with one head |
| Tags only | PASS with one head |
| Both revisions | FAIL on both `albums` and `tags`, with and without cache |
| Both plus [the merge revision](versions/04_join.py) | PASS with `join` as the only head |

To inspect the working configuration, run these separately from the checkout root.

```bash
siv --project examples/field/production/migrations test --integration
siv --project examples/field/production/migrations run --no-cache
```

The first command checks the three integration fixtures. The second evaluates the
checked-in tree including the merge revision. It reports four revisions,
four parent edges and two passing rules.

## Can a broken history have a single head?

Keep the four merged revisions and add `left → right → left` as a separate
component. Each arrow points to a parent. Both new revisions have a child,
so neither counts as a head. The tip is still `join`.

The [six-file fixture](siv/integration/hidden-cycle.toml) asks for two
different verdicts on the **same graph**. `history.one_head` passes.
`history.valid_chain` fails because `acyclic(parent)` is false. Each of
the six parent references resolves. A missing parent would stop binding
before either rule could run.

## How the setup works

1. [Dependencies](siv/deps.toml) select the local packages.
   [Runtime targets](siv/runtime.toml) select the versions directory.
   The [extractor manifest](extractor/siv.extractor.toml) groups the
   Python metadata files into a single target so the extractor can
   check revision IDs for duplicates.
2. The extractor reads literal `revision` and `down_revision` assignments
   without importing the files. A parent can be absent (`None`), a single
   ID or a nonempty tuple of distinct IDs. Each edge goes **from child to
   parent**. Computed parents, repeated edges and duplicate IDs stop extraction.
3. The [binder](siv/binder.siv) maps entities and edges independently into
   the [model](policy/metamodel.siv). Removing the albums file while
   keeping the merge revision leaves a dangling edge. SIV stops before
   evaluation. The driver checks exit 3 in all four invalid-input cases.
4. The [project](siv/ruleset.siv) selects [two rules](policy/rules/history.siv).
   A head has no child pointing to it. Checking the count for each
   head gives reviewers both source locations.
   A cycle could leave a whole component without a head. The second rule
   independently requires a nonempty, acyclic graph. The
   [package tests](policy/l2/scenarios/branches.siv) include a disconnected
   cycle alongside one valid head.

## What this proves

The policy requires one tip across the selected history. Teams that
intentionally deploy multiple branches would choose another policy.
These files use a narrow subset of Python metadata. Full Alembic scripts,
branch labels, cross-branch dependencies and database state are outside
this example. Review the changes for conflicts and run real upgrade tests
before deploying a merge revision.
