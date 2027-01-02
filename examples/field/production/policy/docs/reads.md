# Move repeated reads out of the loop

Changing `records[key]` to `lookup(db, key)` in the [export job](../../app/jobs/export.py)
adds one read per item. The query is in a different function from the loop.
The [rule](../rules/reads.siv) looks for a path between their nodes. Its
finding names both the loop and the read. A call to the same helper outside
the loop is allowed.

Fetch the records in a batch, index them by key and consult the in-memory
index in the loop. Check ordering, duplicate keys and missing rows separately.
Use a query-count test to verify runtime behavior on different batch sizes.
For example, Django's [prefetch test](https://github.com/django/django/blob/9e7cc2b628fe8fd3895986af9b7fc9525034c1b0/tests/prefetch_related/tests.py#L83-L90)
checks both the query count and the result.

SIV reports two candidate pairs in the gallery. It compares the loop with
the batch read and the helper read. This count measures neither database
traffic nor jobs. The rule considers every loop paired with every read,
including pairs across files. With 100 copies of the same job, a separate
trial reported 20,000 pairs. Check the population when scaling this rule.

The [extractor](../../workers/siv.extractor.toml) sees local calls by name and
two explicit database methods. It does not resolve imports, dispatch, aliases
or shadowing. A syntactically reachable branch may never execute. A helper
that always serves a cached result could also trigger the check.
