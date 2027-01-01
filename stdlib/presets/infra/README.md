# `siv-stdlib-infra-k8s`: binder preset for `siv-stdlib-infra`

Maps the raw facts of [`siv-extract-k8s`](../../k8s/README.md) onto the `Infra` metamodel of
[`siv-stdlib-infra`](../../rulesets/infra/README.md). Import it from your binder:

```
binder myapp { import preset "siv-stdlib-infra-k8s" }
```

(`siv-stdlib-infra-k8s` is the key under `[presets]` in `siv/deps.toml`.)

| Binding label | Raw type | Target |
|---|---|---|
| `infra_k8s.workloads` | `k8s.Workload` (Deployment, StatefulSet, DaemonSet, Job, CronJob, Pod) | `Infra.Workload` |
| `infra_k8s.containers` | `k8s.Container` (containers and init containers) | `Infra.Container` |
| `infra_k8s.services` | `k8s.Service` | `Infra.Service` |

| Raw relation | Target relation |
|---|---|
| `k8s.Workload.has_container` | `Infra.Workload.has_container` |
| `k8s.Service.selects` | `Infra.Service.selects` |

The preset uses the canonical relation names emitted by the extractor.
SIV also resolves an unambiguous short spelling such as `Workload.has_container`
against producer schemas. Qualify the source with its producer alias if several
producers declare it.

The preset binds no `unclassified` policy: the extractor also emits Ingress, ConfigMap, Secret,
RBAC and other types that no rule of this ruleset reads. Add `unclassified k8s.<Type> => fail` in
your own binder to require a decision for them.

Keep endpoints of `has_container` and `selects` in the graph. Excluding a referenced
workload from its only binding aborts projection. Use a subset for a narrower rule
domain or a rule exception for a specific container (see the ruleset README).
