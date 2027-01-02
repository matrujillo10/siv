# Match the database pods and exclude the snapshot job

A disruption budget counts pods by label. A snapshot job shares the
release and app labels with the database. A percentage budget can fail
to compute its expected pod count when the selector also matches jobs.

Add a component label to both the database pod template and the budget
selector. Check the upgrade notes before changing an immutable selector.
Test with backups enabled and verify the live budget before a drain.
This rule assumes one database per release and checks rendered templates.
It cannot predict a cluster's admission decisions.
