# Coordinate timeouts in one unit

Suppose a job can run for 20 seconds, its lease lasts 25, the pool stops it
after 30 and the request times out after 40. Reducing the pool limit to 20
breaks the contract without touching any job code. Another pool with a higher
limit cannot help a job assigned to this one.

The [three obligations](../rules/deadlines.siv) use strict inequalities.
Read the [job](../../app/jobs/export.py) and its [pool](../../app/pools.toml)
together. Only `app/pools.toml` supplies limits. A second document under a job
directory could make a stale value satisfy the existential check. The
[regression case](../../siv/integration/misrouted.toml) includes that decoy.

Each job needs a known pool and a positive timeout below that pool's
limit. Keep the lease longer than the job and the request longer than the
positive pool limit. Leave room for cleanup and retries based on measurements.
A one-second margin satisfies the rule but might be too small in production.

The [worker extractor](../../workers/extract.py) reads three literal constants
in each job file and one TOML document. It never imports the application.
The model says nothing about an environment override or the time a live worker
actually takes. The TOML parser locates pools at the document level, with the
pool name in the ID.
