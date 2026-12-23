# `infra.run_as_non_root`

**Every container and init container must be declared to run as a non-root user.**

## Why

A process that runs as UID 0 inside the container is root for everything it can reach: a
container-escape bug, a writable `hostPath` or a too-broad capability turn into root on the node.
Declaring `runAsNonRoot: true` makes the kubelet refuse to start a container whose image would run
as UID 0, so the property holds even when the image changes.

## How the verdict is decided

The extractor resolves, for each container, the container's `securityContext` first and the pod's
`securityContext` second:

- `run_as_non_root`: the resolved `runAsNonRoot`, `false` when neither sets it;
- `run_as_user`: the resolved `runAsUser`, absent when neither sets it.

A container passes when

- `run_as_non_root` is true **and** `run_as_user` is not `0`, or
- `run_as_user` is greater than `0` (a numeric non-root user, even without `runAsNonRoot`).

`runAsNonRoot: true` together with `runAsUser: 0` is a contradiction the kubelet refuses to run;
the rule fails it.

## Fix

```yaml
spec:
  template:
    spec:
      securityContext:        # pod level: inherited by every container
        runAsNonRoot: true
        runAsUser: 10001
```

A container-level `securityContext` overrides the pod's, container by container.

## Not covered

- The user the **image** declares (`USER` in the Dockerfile) is unknown. A manifest with neither
  `runAsNonRoot` nor `runAsUser` fails even if the image happens to run as a non-root user, because
  nothing in the manifest guarantees it. `runAsNonRoot: true` without `runAsUser` passes; the
  kubelet enforces it at start-up (it rejects an image whose user is root or non-numeric).
- Group settings (`runAsGroup`, `fsGroup`, `supplementalGroups`) and `securityContext.windowsOptions`
  are not judged.
- Admission-time mutation (a webhook that injects a `securityContext`) and Pod Security Admission
  are not modelled; the rule judges the manifest as written.
