# `siv-extract-k8s`: Kubernetes manifests for siv (`siv-stdlib`, `Infra` surface)

A Rust companion binary that reads Kubernetes YAML manifests and emits `Fact IR` JSONL.
The directory is both the Cargo crate (package and binary
`siv-extract-k8s`) and the siv extractor package (`siv.extractor.toml`, `schema.siv`, L2 fixtures).

- **YAML parser:** [`saphyr`](https://crates.io/crates/saphyr) (YAML 1.2, pure Rust, no `unsafe`
  libyaml binding, per-node line numbers, duplicate keys rejected). `serde_yml` was rejected: it is
  unmaintained and unsound (RUSTSEC-2025-0068). `serde_yaml_ng` and `serde_norway` wrap the
  unmaintained `unsafe-libyaml` and give no node positions, so facts could not carry real lines.
- **Globs:** `globset`, the same crate and semantics the host uses for `file_patterns`.

## Use it

Starter rules over these facts, the binder preset and a runnable example live in
[`stdlib/rulesets/infra`](../rulesets/infra/README.md), [`stdlib/presets/infra`](../presets/infra/README.md)
and [`stdlib/examples/infra`](../examples/infra/README.md).

From the SIV repository root, build the CLI and its companion together.
SIV requires a regular `siv-extract-k8s` executable beside the physical
`siv` binary. A symlink or another copy elsewhere on PATH will not work.

```bash
cargo build --locked --target-dir target -p siv-cli -p siv-extract-k8s
export PATH="$PWD/target/debug:$PATH"
```

```toml
# siv/deps.toml
[extractors]
k8s = { path = "../path/to/siv/stdlib/k8s" }     # or the siv-stdlib package once published

# siv/runtime.toml
[extractors.k8s]
targets = ["deploy/k8s"]          # the directories that hold the manifests of ONE environment
trusted = true                    # required for an extractor outside the project repository

[extractors.k8s.options]          # all optional
default_namespace = "default"
cluster_scoped_kinds = []
exclude = ["charts/**/templates/**"]
```

## Scope: `cache_scope = "per_target"`, one target per environment

Service selectors, Ingress backends, RoleBinding subjects, HPA and PDB targets and the like are
resolved **across the files** of a target. With `per_file` a cached Service file would keep stale
relations when only a Deployment file changed (and a `per_file` extractor may not read files the
host did not list for that scope). With `per_target` the host hashes
every matching file of the target, hands over the whole list, and re-extracts the target when any
file changes. The cost is re-parsing the target's manifests, which is milliseconds.

Consequences, all deliberate:

- Every target is extracted independently. A relation never crosses targets: the payload only
  lists the targets being re-extracted, so anything else would depend on the cache state.
- An object ID may exist in one target only; the same ID in two targets is an error naming both
  locations (siv stores one fact per ID). Keep one environment per target, or use distinct
  namespaces.
- `file_patterns` (`**/*.yaml`, `**/*.yml`) is fixed by the manifest: `siv/runtime.toml` cannot
  override it (`targets`, `trusted`, `timeout_ms`, `memory_limit_mb`, `pass_env` and `options` are
  its only keys). Narrow the input with `targets` (directories) and the `exclude` option (globs
  over project-relative paths, evaluated like `file_patterns`: `/` separator, `*` stays inside a
  directory, `**` crosses directories, a pattern without `/` matches a file name at any depth).
  Excluded files are listed by the host, so they still invalidate the cache; they are not read.
- A directory target hashes everything under it that matches `file_patterns`, `.gitignore` not
  honoured: do not point a target at a repository root with `node_modules` or `vendor` trees.

## Which documents become objects

| Document | Result |
|---|---|
| a Kubernetes object (`apiVersion` and `kind`, both strings) | one object |
| `kind: List` / `<X>List` with `items` | every item must itself be an object (an item without `apiVersion`+`kind` is an error), lists may nest |
| empty document (`---` alone, comments only) | skipped, counted in `skipped_empty` |
| not Kubernetes: not a mapping, or neither `apiVersion` nor `kind` (`values.yaml`, CI files, kustomize `resources:` lists) | skipped, counted in `skipped_non_k8s` |
| `kustomize.config.k8s.io` group, `kind: Kustomization` / `Component` | skipped, counted in `skipped_kustomize` |
| exactly one of `apiVersion` / `kind` (`Chart.yaml` has only `apiVersion`) | skipped, counted in `skipped_incomplete`, so a manifest that lost one of them is visible |

The counters are facts: one `k8s.Inventory` entity per target (`k8s:_inventory/<scope_key>`) with
`files`, `excluded_files`, `documents`, `objects`, `skipped_empty`, `skipped_non_k8s`,
`skipped_incomplete`, `skipped_kustomize`, so a rule or a CI check can assert, for example,
`skipped_incomplete == 0`.

### Fail closed

The run exits 1, writes nothing to stdout and prints one `error: <file>:<line>: <message>` line when:

- a file is not valid UTF-8, cannot be read, or is not valid YAML (including a **duplicate mapping
  key**, which `kubectl` rejects too, and a custom tag such as `!Ref`);
- a Kubernetes document is a half object: no `metadata`, no `metadata.name` (a `generateName`-only
  object has no stable identity), no `spec` / pod template / containers / image where its kind
  needs one, a container name used twice, a field of the wrong type (`replicas: "3"`,
  `privileged: "yes"`, a non-string label value), a `roleRef` missing, an unknown label-selector
  operator, a ServiceAccount subject of a ClusterRoleBinding without namespace;
- **templated manifests** (Helm, Go templates): see below;
- two objects have the same ID (message names both `file:line`, see Scope for cross-target);
- an option is unknown or of the wrong type (a typo never falls back to the default).

**Templates.** Helm charts are not Kubernetes YAML until rendered, and a half-rendered read would
be a wrong fact, so the extractor never guesses: an unquoted action (`name: {{ .Release.Name }}`)
reads as a YAML mapping used as a key, and a control line (`{{- if ... }}`) is a syntax error, both
fail with a hint to render the chart (`helm template`) or to `exclude` the file; a *quoted* action
in a value the extractor reads (`name`, `namespace`, `image`, a label, a selector, any reference
name) fails the same way. A `{{` inside a value the extractor never reads (ConfigMap `data`, a
Prometheus alert annotation) is left alone: that is valid content. Kustomize is not applied (see
blind spots); keep overlays and patches out of the target or `exclude` them.

## Entity IDs

`k8s:<namespace>/<kind>/<name>`, stable under file moves and reordering (never a file or line).
`<namespace>` is `metadata.namespace`, else `options.default_namespace` (default `default`).
Cluster-scoped kinds use the marker `_cluster` (`k8s:_cluster/ClusterRole/admin`; a namespace name is
a DNS label, so it can never be `_cluster`). A kind is cluster-scoped if, in this order:
`options.cluster_scoped_kinds` lists it, a CRD in the same target declares `spec.scope: Cluster`
(`Namespaced` makes it namespaced), or it is a built-in cluster-scoped kind (`Namespace`, `Node`,
`PersistentVolume`, `StorageClass`, `ClusterRole`, `ClusterRoleBinding`, `CustomResourceDefinition`,
`IngressClass`, `PriorityClass`, webhook configurations, ...; see `BUILTIN_CLUSTER_KINDS`).
The API group is not in the ID.

| Entity | ID |
|---|---|
| object | `k8s:<ns>/<kind>/<name>` |
| container | `<workload id>/container/<name>`, `<workload id>/init/<name>` |
| label | `<owner id>#label/<key>`; pod-template labels `<workload id>#pod-label/<key>` |
| capability | `<container id>#cap/<add\|drop>/<NAME>` |
| inventory | `k8s:_inventory/<scope_key>` |

## Raw types and attributes (`schema.siv`, metamodel `k8s`)

Every object type has `name`, `kind`, `api_version`, `cluster_scoped: Bool` and `namespace?`
(absent when cluster-scoped). Optional (`?`) attributes are **absent**, never defaulted, when the
manifest does not say; defaults that Kubernetes itself defines are applied and documented here.

| Type | Kinds | Attributes besides the common ones |
|---|---|---|
| `k8s.Workload` | Deployment, StatefulSet, DaemonSet, Job, CronJob, Pod | `replicas?` (Deployment, StatefulSet), `schedule?`, `service_account_name?`, `automount_service_account_token?`, `host_network`, `host_pid`, `host_ipc` (default false), `host_path_volume_count`, `container_count`, `init_container_count`, `unresolved_refs` |
| `k8s.Container` | containers and initContainers of a workload | `name`, `init`, `image`, `image_tag?`, `image_digest?`, `image_pinned` (digest present), `image_is_latest` (no digest and the tag is `latest` or missing), `image_pull_policy?`, `privileged` (default false), `allow_privilege_escalation` (default **true**, as Kubernetes; privileged forces true), `read_only_root_filesystem` (default false), `run_as_non_root` (container setting, else pod setting, else false), `run_as_user?` (container, else pod), `seccomp_profile?` (type, container else pod), `has_cpu_request`, `has_memory_request`, `has_cpu_limit`, `has_memory_limit`, `has_liveness_probe`, `has_readiness_probe`, `has_startup_probe`, `host_port_count`, `env_count` |
| `k8s.Capability` | `securityContext.capabilities.add` / `drop` entries | `name`, `action` (`add` or `drop`) |
| `k8s.Label` | `metadata.labels` and pod-template labels | `key`, `value`, `on_pod_template` |
| `k8s.Service` | Service | `type` (default `ClusterIP`), `has_selector`, `port_count`, `headless`, `external_name?` |
| `k8s.Ingress` | Ingress | `ingress_class_name?`, `tls_count`, `rule_count`, `has_default_backend`, `unresolved_refs` |
| `k8s.ConfigMap` | ConfigMap | `key_count` (`data` + `binaryData`), `immutable?` |
| `k8s.Secret` | Secret | `type` (default `Opaque`), `key_count` (`data` + `stringData`), `immutable?` |
| `k8s.NetworkPolicy` | NetworkPolicy | `selects_all_pods`, `affects_ingress`, `affects_egress` (from `policyTypes`; without it Ingress always and Egress when `egress` is present), `ingress_rule_count`, `egress_rule_count` |
| `k8s.ServiceAccount` | ServiceAccount | `automount_service_account_token?` |
| `k8s.Role` | Role, ClusterRole | `rule_count`, `wildcard_verbs`, `wildcard_resources`, `wildcard_api_groups` (a `*` in any rule), `aggregated` |
| `k8s.RoleBinding` | RoleBinding, ClusterRoleBinding | `role_ref_kind`, `role_ref_name`, `subject_count`, `user_subject_count`, `group_subject_count`, `service_account_subject_count`, `unresolved_refs` |
| `k8s.HorizontalPodAutoscaler` | HPA | `min_replicas?`, `max_replicas`, `target_kind`, `target_name`, `unresolved_refs` |
| `k8s.PodDisruptionBudget` | PDB | `min_available?`, `max_unavailable?` (integer or percentage, as text), `has_selector` |
| `k8s.Namespace` | Namespace | (common only) |
| `k8s.Object` | every other kind, and a built-in kind name in another API group (a Knative `Service`) | (common only) |
| `k8s.Inventory` | one per target | `scope`, the counters above |

A built-in kind is only the built-in when its API group matches (`Service` in `v1`, `Deployment`
in `apps` or `extensions`, ...); a CRD's own `Service` or `Ingress` is a `k8s.Object`.

`Workload` merges the six pod-controlling kinds so one relation vocabulary serves all of them;
bind a kind with `bind w: k8s.Workload where kind == "Deployment" as ...`. `Role` and `RoleBinding`
merge their namespaced and cluster-scoped forms the same way (`cluster_scoped`, `kind`).

### Relations (named `k8s.<Receiver>.<name>`)

The extractor emits canonical names such as `k8s.Workload.has_container`.
Use that name as the source of `bind relation`. A short source name such as
`Workload.has_container` works when it resolves unambiguously.

| Relation | Meaning |
|---|---|
| `Workload.has_container(Container)` | containers and init containers |
| `Container.has_capability(Capability)` | added and dropped capabilities |
| `<any object>.has_label(Label)` | labels (`Workload` also has its pod-template labels) |
| `Workload.uses_service_account(ServiceAccount)` | `serviceAccountName` |
| `Workload.uses_config_map(ConfigMap)` | `env[].valueFrom.configMapKeyRef`, `envFrom[].configMapRef`, `configMap` volumes, projected sources |
| `Workload.uses_secret(Secret)` | `secretKeyRef`, `secretRef`, `secret` volumes, projected sources, `imagePullSecrets` |
| `Service.selects(Workload)` | the selector is a subset of the workload's pod-template labels (Pods: their own labels), same namespace. No selector, or an empty one, selects nothing |
| `Ingress.routes_to(Service)` | `defaultBackend` / `backend` and every rule path backend (`service.name` and the old `serviceName`), same namespace |
| `NetworkPolicy.applies_to(Workload)` | `podSelector` (`matchLabels` and `matchExpressions`; `{}` selects all), same namespace |
| `RoleBinding.binds_role(Role)` | `roleRef` (`Role` in the binding's namespace, `ClusterRole` cluster-wide) |
| `RoleBinding.binds_service_account(ServiceAccount)` | `ServiceAccount` subjects (no namespace on a RoleBinding subject means the binding's) |
| `HorizontalPodAutoscaler.scales(Workload)` | `scaleTargetRef` (kind and name; the apiVersion is not compared) |
| `PodDisruptionBudget.protects(Workload)` | `selector`, same namespace |

**References to objects that are not in the target emit no relation.** The host aborts binding
if a relation endpoint has no entity, which would fire for the
`default` ServiceAccount, built-in roles such as `cluster-admin`, and Secrets managed outside Git.
The count of unresolved references is the `unresolved_refs` attribute instead, and the name that
was referenced stays available as an attribute (`service_account_name`, `role_ref_name`,
`target_name`), so a rule can still say "no workload uses ServiceAccount `default`".

### What is never emitted

- **Secrets:** no `data` or `stringData` value, and no annotation (a `last-applied-configuration`
  annotation holds the whole Secret). Only the key *count*. Tested.
- ConfigMap values, container `command` / `args`, `env[].value` and annotations are not emitted
  either.
- Labels and annotations are not attribute maps: the Fact IR attribute model is scalar-only
  (`String`, `Int`, `Bool`), so labels are `Label` entities reached through `has_label`. Annotations
  are not modelled.

## Blind spots

Declared in `siv.extractor.toml` (`blind_spots`): templates and
generators are not rendered, kustomize is not applied, only the kinds above have typed attributes,
the API group is not part of an ID, namespaces applied outside the manifests are unknown, references
resolve within one target only, and admission-time mutation and Pod Security Admission are not
modelled.

## Tests

```bash
cargo test -p siv-extract-k8s                 # unit + per-kind + fail-closed + binary tests
cargo test -p siv-cli --test stdlib_k8s       # L2 certification and a consumer project through `siv run`
# manually, on a copy outside the repository:
PATH=target/debug:$PATH siv certify <copy of stdlib/k8s>
```

Fixtures: `l2/fixtures/small` (Deployment + Service), `medium` (a full application with RBAC,
Ingress, NetworkPolicy, HPA, PDB, Secret), `large` (multi-namespace, `List`, CRDs and CRs with
cluster scope, anchors and merge keys, kustomize / Chart / CI YAML skipped, an excluded Helm
template, `options.json`) and `labels` (metadata label edges for the remaining resource kinds).
