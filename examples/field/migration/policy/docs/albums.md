# Preserve references even for optional values

A photo can exist without an album. A non-null album ID should still point
to a row in `public.albums`. Dropping `REFERENCES albums(id)` from the
[table](../../app/schema/001_gallery.sql) leaves the column in place and
removes that guarantee.

The [rule](../rules/albums.siv) needs a foreign key that covers this exact
column and references the intended table and column. The
[standard SQL extractor](../../../../../stdlib/sql/README.md) replays the DDL
and emits the column-to-key evidence. An index, a similarly named column or
a foreign key covering a different column is insufficient.

Restore the constraint and test the migration against a database containing
representative rows. Check existing orphaned values before deployment.
This example assumes single-column references and a project naming convention.
It does not test data, require that any table has an album column, or verify
the deployed schema.
