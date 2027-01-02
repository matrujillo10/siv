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

Build the [source CLI and Kubernetes extractor](../../README.md#select-the-source-cli).
With Z3 on the path, run the three YAML fixtures. They need no cluster,
chart downloads or Python packages.

```bash
siv --project examples/field/survey/etcd test --integration
```

For the upstream replay use Helm 3.19.0 and Python 3.12.
The [driver](case.py) reads the etcd and common charts
from the same commit. It verifies the 44 chart files before running
`helm template` locally. It uses three replicas in namespace `data`,
release `sample`, Kubernetes 1.27 and disaster recovery enabled. Existing
Secret references keep generated checksums stable. No cluster is contacted.

```bash
python3 examples/field/survey/history.py etcd --cli
```

| Input | Rendered files | Budgets | Violations | First | Repeat |
|---|---:|---:|---:|---:|---:|
| [Parent 8efe67a](https://github.com/bitnami/charts/tree/8efe67ae24e45af40c474317a2d9718d5150978f) | 3 | 1 | 1 | 98 ms | 40 ms |
| [Fix 6aa39d8](https://github.com/bitnami/charts/tree/6aa39d84cbe4cb887123d290298649dcca9e47a9) | 3 | 1 | 0 | 116 ms | 40 ms |

[Five-run medians](../history.md#measurement-method) exclude download,
rendering and certification. Each archive had 3,813 regular files.
SIV checks the three YAML manifests that Helm rendered. The finding at
`source/pdb.yaml:3` points to the start of the budget in that output.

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

The [standard Kubernetes extractor](../../../../stdlib/k8s/README.md)
matches selectors against pod template labels in the same namespace.
The [binder](siv/binder.siv) maps `PodDisruptionBudget.protects` to
`Budget.selects`. The name `protects` means the selector matches.
It says nothing about how many evictions the controller will allow.

The rule assumes one database and checks the templates in this release.
It cannot see admission mutations or live pods. Read the
[upgrade notes](https://github.com/bitnami/charts/blob/6aa39d84cbe4cb887123d290298649dcca9e47a9/bitnami/etcd/README.md#upgrading)
before changing an immutable StatefulSet selector.
