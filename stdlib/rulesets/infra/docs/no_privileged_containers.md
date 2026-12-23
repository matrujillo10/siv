# `infra.no_privileged_containers`

**Every container and init container of every workload must be non-privileged, and (by default)
must not be allowed to gain privileges.**

## Why

`securityContext.privileged: true` gives a container nearly the access of a process on the node:
all devices, no seccomp or AppArmor confinement by default, the ability to load kernel modules
through a mounted host path. `allowPrivilegeEscalation` lets a process gain more privileges than
its parent (setuid binaries, file capabilities); Kubernetes sets it to **true when the manifest
does not say**, so a hardened container has to state `false` explicitly. Together they are the
core of the Pod Security Standards *baseline* (privileged) and *restricted* (escalation) profiles.

## Parameters

| Parameter | Default | Meaning |
|---|---|---|
| `forbid_privilege_escalation` | `true` | Also fail a container whose `allowPrivilegeEscalation` is true. Set `false` to enforce only the `privileged` half (use `infra.no_privileged_containers(forbid_privilege_escalation: false)`). |

## How the verdict is decided

From the extractor facts of each `k8s.Container` (containers and init containers):

- `privileged`: `securityContext.privileged` of the container, default `false`;
- `allow_privilege_escalation`: `securityContext.allowPrivilegeEscalation`, default **`true`**
  (as Kubernetes); a privileged container is always `true`.

The rule fails when `privileged` is true, or when `forbid_privilege_escalation` is true and
`allow_privilege_escalation` is true. The finding names the container
(`k8s:<ns>/<kind>/<workload>/container/<name>`) and the file and line of the container.

## Fix

```yaml
securityContext:
  privileged: false                  # or omit it
  allowPrivilegeEscalation: false    # state it: the default is true
```

## Exceptions

Some workloads legitimately need privileged mode (node agents, CNI and CSI drivers). Waive them
with a reviewed exception that names the container, never by switching the rule off:

```
except infra.no_privileged_containers
  for infra_k8s.containers
  when name == "node-agent"
  because "..."
```

An exception matches the container `name` in every workload of the target, so give privileged
containers a distinctive name.

## Not covered

- Only the manifest is read. Admission-time mutation and Pod Security Admission (which may
  reject or rewrite a pod) are not modelled: a `PASS` is a statement about the manifest.
- Linux capabilities (`capabilities.add: [SYS_ADMIN]`), `hostPath` volumes, `hostNetwork`, `hostPID`
  and `hostIPC` are extracted but not judged by this rule.
- Pod-level `securityContext` has no `privileged` or `allowPrivilegeEscalation` field, so there is
  nothing to inherit.
