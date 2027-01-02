# The backup job that matched an etcd disruption budget

[Bitnami #17001](https://github.com/bitnami/charts/pull/17001) reported
zero allowed disruptions and a `CalculateExpectedPodCountFailed` event.
The budget specified 51% availability. The controller could not compute
the expected pod count because a selected Job had no scale subresource.

The [budget](https://github.com/bitnami/charts/blob/8efe67ae24e45af40c474317a2d9718d5150978f/bitnami/etcd/templates/pdb.yaml#L21-L22)
matched the app and release labels. The
[backup’s pod template](https://github.com/bitnami/charts/blob/8efe67ae24e45af40c474317a2d9718d5150978f/bitnami/etcd/templates/cronjob.yaml#L18-L23)
and the database shared both. SIV checks that the selector covers the
database and excludes the backup job.

## Reproduce the policy result

With the [source CLI](../../README.md#select-the-source-cli), Z3 and
Python 3.12, try the three local JSON fixtures. They need no cluster,
chart downloads or Python packages.

```bash
siv --project examples/field/survey/etcd test --integration
```

For the upstream replay use Helm 3.19.0 and a fresh Python 3.12 virtual
environment. The [driver](case.py) reads the etcd and common charts
from the same commit. It verifies the 44 chart files before running
`helm template` locally. It uses three replicas in namespace `data`,
release `sample`, Kubernetes 1.27 and disaster recovery enabled. Existing
Secret references keep generated checksums stable. No cluster is contacted.

```bash
python3 -m pip install PyYAML==6.0.3
python3 examples/field/survey/history.py etcd --cli
```

| Input | Rendered files | Budgets | Violations | First | Repeat |
|---|---:|---:|---:|---:|---:|
| [Parent 8efe67a](https://github.com/bitnami/charts/tree/8efe67ae24e45af40c474317a2d9718d5150978f) | 3 | 1 | 1 | 160 ms | 73 ms |
| [Fix 6aa39d8](https://github.com/bitnami/charts/tree/6aa39d84cbe4cb887123d290298649dcca9e47a9) | 3 | 1 | 0 | 165 ms | 59 ms |

[Five-run medians](../history.md#measurement-method) exclude download,
rendering and certification. SIV checks three JSON documents produced
from the rendered YAML. The source location `source/pdb.json:1` points
to the complete budget document. Each archive had 3,813 regular files.

## Why checking a positive match is insufficient

| Configuration | Database selected | Backup selected | Verdict |
|---|---|---|---|
| Parent with backups disabled | Yes | No backup exists | PASS |
| Parent with backups enabled | Yes | Yes | FAIL |
| Fixed selector with the old database manifest | No | No | FAIL |
| Fixed chart with backups enabled | Yes | No | PASS |

We tried the two controls in disposable copies. A check for any match
would pass the broad selector. A check for no matching job would pass the
empty selector. The [rule](policy/rules/etcd_only.siv) requires both.

## Limits

The [extractor](extractor/extract.py) matches nonempty `policy/v1`
`matchLabels` against pod template labels in the same explicit namespace.
It reads StatefulSet and CronJob templates. The example assumes one
database per release. It excludes match expressions, live pod state and
eviction decisions. A live rollout needs its own checks. Read the
[upgrade notes](https://github.com/bitnami/charts/blob/6aa39d84cbe4cb887123d290298649dcca9e47a9/bitnami/etcd/README.md#upgrading)
before changing an immutable StatefulSet selector.
