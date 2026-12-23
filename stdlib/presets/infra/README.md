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

**Relation sources are the qualified raw names.** The extractor emits relations as
`<metamodel>.<Receiver>.<relation>`; a `bind relation Workload.has_container as ...` would not match
any fact and would silently leave the relation empty (the readiness rule would pass vacuously, every
selector would look dangling). `siv run --strict-coverage` turns a rule that evaluated nothing
into a failure.

The preset binds no `unclassified` policy: the extractor also emits Ingress, ConfigMap, Secret,
RBAC and other types that no rule of this ruleset reads. Add `unclassified k8s.<Type> => fail` in
your own binder to require a decision for them.

To exclude a workload kind or a namespace from every rule, add an `override` in your binder, for
example `override infra_k8s.workloads { exclude where kind == "Pod" because "..." }`. To waive one
rule for one container, use an exception (see the ruleset README).
