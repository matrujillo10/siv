# `siv-stdlib-infra`: starter ruleset for Kubernetes manifests (`siv-stdlib`, `Infra` surface)

Six rules that real teams ask of their Kubernetes manifests, decided exactly from the facts of
[`siv-extract-k8s`](../../k8s/README.md). Three packages work together:

| Package | Path | Role |
|---|---|---|
| `siv-extract-k8s` | `stdlib/k8s` | reads the YAML, emits `k8s.*` raw facts |
| `siv-stdlib-infra-k8s` (preset) | `stdlib/presets/infra` | maps `k8s.Workload`, `k8s.Container`, `k8s.Service` and their relations onto `Infra` |
| `siv-stdlib-infra` (this ruleset) | `stdlib/rulesets/infra` | the `Infra` metamodel and the rules |

A runnable consumer is in [`stdlib/examples/infra`](../../examples/infra/README.md).

## Rules

| Rule | Parameters | Fails when |
|---|---|---|
| [`infra.no_privileged_containers`](docs/no_privileged_containers.md) | `forbid_privilege_escalation: Bool = true` | a container is `privileged`, or (default) `allowPrivilegeEscalation` is true, which is Kubernetes' default when unset |
| [`infra.run_as_non_root`](docs/run_as_non_root.md) | | a container is not declared non-root (`runAsNonRoot: true` and not UID 0, or `runAsUser > 0`), container else pod setting |
| [`infra.images_pinned`](docs/images_pinned.md) | `require_digest: Bool = false` | an image floats on `latest` (or has no tag); with `require_digest` every image without `@sha256:` fails |
| [`infra.resources_set`](docs/resources_set.md) | `require_cpu_limit: Bool = false` | a container lacks CPU request, memory request or memory limit (and CPU limit if required) |
| [`infra.serving_workloads_have_readiness_probe`](docs/serving_workloads_have_readiness_probe.md) | | a non-init container of a workload selected by a Service has no `readinessProbe` |
| [`infra.services_select_workloads`](docs/services_select_workloads.md) | | a Service with a selector selects no workload of its target |

Every rule has a docs page that states how the verdict is decided and what it does **not** cover.
The recurring limits, all inherited from the extractor's declared blind spots:

- Only the manifests of one extraction target are read. Admission-time defaulting and mutation
  (`LimitRange`, mutating webhooks, Pod Security Admission, policy engines) are not modelled, so a
  `PASS` is a statement about the manifest as written.
- Templates (Helm, Jsonnet) must be rendered first; Kustomize is not applied.
- References (Service selectors) resolve inside one target: keep the manifests of one
  environment together.

## The `Infra` metamodel

`Workload` (name, kind, namespace?), `Container` (name, init, privileged,
allow_privilege_escalation, run_as_non_root, run_as_user?, image_pinned, image_is_latest,
has_{cpu,memory}_{request,limit}, has_readiness_probe), `Service` (name, namespace?, has_selector),
and the relations `Workload.has_container(Container)` and `Service.selects(Workload)`. Entities keep
the extractor's canonical IDs (`k8s:<namespace>/<kind>/<name>`, containers
`<workload id>/container/<name>` or `/init/<name>`), so findings and baselines are stable under file
moves and refactors.

## Use it

```toml
# siv/deps.toml
[rulesets]
siv-stdlib-infra = { path = "path/to/siv/stdlib/rulesets/infra" }
[presets]
siv-stdlib-infra-k8s = { path = "path/to/siv/stdlib/presets/infra" }
[extractors]
k8s = { path = "path/to/siv/stdlib/k8s" }
```

```
# siv/binder.siv
binder myapp { import preset "siv-stdlib-infra-k8s" }

# siv/ruleset.siv
ruleset myapp {
  use infra.no_privileged_containers
  use infra.run_as_non_root
  use infra.images_pinned(require_digest: true)
  use infra.resources_set
  use infra.serving_workloads_have_readiness_probe
  use infra.services_select_workloads
}
```

and in `siv/runtime.toml` enable the extractor on the directories of **one** environment
(`trusted = true` when its package lives outside the project). The preset import is by the
`deps.toml` key; a `@version` suffix is accepted and not compared.

**Exceptions** name the container (the `name` field of `Infra.Container`) under the preset's
binding label, `infra_k8s.containers`:

```
exceptions myapp {
  except infra.no_privileged_containers
    for infra_k8s.containers
    when name == "node-agent"
    because "needs host access; reviewed in SEC-142"
}
```

A container name matches in every workload of the target, so name privileged or special containers
distinctively. Exceptions on a rule the project's `ruleset.siv` does not use are rejected by
`siv check --strict` as dead.

## Certification

`siv certify stdlib/rulesets/infra` certifies the package (run it on a copy, it writes scratch
data): 7 positive and 11 negative scenarios (`l2/scenarios/`), each negative violating exactly one rule
(`crates/siv-cli/tests/stdlib_infra_rules.rs` checks that attribution), plus Z3 worlds per rule
against the SQL oracle. L2 certifies the rules with their **default** parameters; the example and
the test suite exercise the other values (`require_digest: true`, `require_cpu_limit: true`,
`forbid_privilege_escalation: false`).

Rules this package does not have yet, with the facts the extractor already emits for them:
host namespaces (`host_network`, `host_pid`, `host_ipc`), dedicated ServiceAccounts
(`service_account_name`, `automount_service_account_token`), read-only root filesystems
(`read_only_root_filesystem`), NetworkPolicy coverage (`NetworkPolicy.applies_to`).
