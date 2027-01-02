# A list endpoint that fetches two objects per row to read their IDs

[PostHog #111265](https://github.com/PostHog/posthog/pull/111265) reports
11 SQL queries with one edge and 21 with six. Each edge needs a source
ID and a target ID. Both are already columns on the edge row.

1. [The model](https://github.com/PostHog/posthog/blob/96dde23a89940960fbae14ce554409c4406e03db/products/data_modeling/backend/models/edge.py#L59-L68) declares both foreign keys.
2. [The serializer](https://github.com/PostHog/posthog/blob/96dde23a89940960fbae14ce554409c4406e03db/products/data_modeling/backend/presentation/views/edge.py#L21-L24) reads `source.id` and `target.id`. Dereferencing either can load a node.
3. [The view](https://github.com/PostHog/posthog/blob/96dde23a89940960fbae14ce554409c4406e03db/products/data_modeling/backend/presentation/views/edge.py#L79-L82) loads `dag` with the edge. It leaves both nodes lazy.
4. [The fix](https://github.com/PostHog/posthog/blob/6f32861014f661dcb6c4952795a32f96ed48418d/products/data_modeling/backend/presentation/views/edge.py#L21-L24) reads `source_id` and `target_id` directly. The response fields stay the same.

## Reproduce the policy result

From a SIV checkout with [the source CLI](../../README.md#select-the-source-cli),
Z3 and Python 3.12, run the local integration cases first. The second
command fetches two large GitHub archives. It selects only the Python
files under the data modeling app’s `models/` and `presentation/views/`.
It does not start PostHog. The driver verifies the inputs, the packages
and both recorded results. Its exit code is 0 when the failing parent
and the passing fix match the evidence.

```bash
siv --project examples/field/survey/django test --integration
python3 examples/field/survey/history.py posthog --cli
```

| Input | Files | Direct reads | Violations | First | Repeat |
|---|---:|---:|---:|---:|---:|
| [Parent 96dde23](https://github.com/PostHog/posthog/tree/96dde23a89940960fbae14ce554409c4406e03db) | 18 | 5 | 2 | 240 ms | 61 ms |
| [Fix 6f32861](https://github.com/PostHog/posthog/tree/6f32861014f661dcb6c4952795a32f96ed48418d) | 18 | 3 | 0 | 235 ms | 72 ms |

[Five-run medians](../history.md#measurement-method) exclude fetching the
source and preparing the project. Each archive had 56,169 regular files.
These times measure SIV, separately from the upstream SQL counts.

The [extractor](extractor/extract.py) reads Python syntax and links views,
serializer reads and foreign keys. The [rule](policy/rules/batch_relations.siv)
rejects a read if even one view serving it omits that relation. Loading
an unrelated key, or loading the right key on a different view, leaves
the violation in place. See the [two-view scenario](policy/l2/scenarios/loads.siv).

We also tried three edits to temporary copies. Adding only `source` to
the parent’s `select_related` cleared line 22 and left line 23. Joining
both keys cleared both. Removing `dag` from the fixed queryset raised a
new finding in `get_dag_name` at line 46. The cached and bypass runs agreed.

## Count queries independently

The [SQLite control](queries.py) uses journeys, two endpoints and a depot.
Run it in a fresh Python 3.12 virtual environment.

```bash
python3 -m pip install Django==5.2.20 djangorestframework==3.17.1
python3 examples/field/survey/django/queries.py
```

| Rows | IDs via objects | Local ID columns | Load both related objects |
|---:|---:|---:|---:|
| 1 | 3 queries | 1 query | 1 query |
| 6 | 13 queries | 1 query | 1 query |

The script checks that all three responses agree. Every variant loads
the depot in the original query. The extra ten queries come from the
two ID reads on each of the five extra rows. This small control isolates
the mechanism. PostHog’s own [query-count regression test](https://github.com/PostHog/posthog/blob/6f32861014f661dcb6c4952795a32f96ed48418d/products/data_modeling/backend/tests/api/test_node_api.py#L1079-L1094)
exercises the real request.

## Limits

The adapter expects unambiguous class names, explicit model foreign keys,
direct DRF subclasses, explicit output fields, named serializer sources
and direct object accesses in default serializer method getters. It
tracks the first forward relation and literal preloads on the class
queryset. It does not resolve aliases, dynamic dispatch, inherited fields,
per-request overrides, conditional execution or helper calls. A missing
join is a static finding. Test query growth on a real request too.
