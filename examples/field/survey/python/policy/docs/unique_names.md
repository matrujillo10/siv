# Restore both test names

A second `def test_read` in a class replaces the first under ordinary Python
name binding. Give each case its own name, for example `test_read_empty` and
`test_read_missing`. Alternatively, parameterize one test with both inputs.
Check the collector's list for both cases.

The finding points at the later declaration. Its `redefines` edge leads to
the preceding function of the same name directly inside the same module
or class body. A repeated name in a different body is fine. Confirm that
each declaration is meant to be a test. Decorators may separately register
a function and a custom collector can change which names are discovered.
