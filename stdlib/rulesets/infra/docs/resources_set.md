# `infra.resources_set`

**Every container and init container must declare CPU and memory requests and a memory limit.**
With `require_cpu_limit: true` it must declare a CPU limit too.

## Why

Requests drive scheduling: without them the scheduler packs pods blindly and the pod lands in the
`BestEffort` QoS class, the first to be evicted. A memory limit bounds a leak to one container
instead of the node. CPU limits are optional by default because they throttle bursty workloads
even when the node has idle CPU; teams that want them set `require_cpu_limit: true`.

## Parameters

| Parameter | Default | Meaning |
|---|---|---|
| `require_cpu_limit` | `false` | Also require `resources.limits.cpu`. |

Example: `use infra.resources_set(require_cpu_limit: true)`.

## How the verdict is decided

From the extractor facts of each `k8s.Container`: `has_cpu_request`, `has_memory_request`,
`has_memory_limit` and `has_cpu_limit` are true when the corresponding key
(`resources.requests.cpu`, ...) is present and not null. The **value is not judged**: `cpu: 0` or a
tiny request counts as set.

## Fix

```yaml
resources:
  requests: {cpu: 250m, memory: 256Mi}
  limits: {memory: 512Mi}
```

## Not covered

- **Defaults applied by the cluster.** A namespace `LimitRange` can inject default requests and
  limits at admission, and a mutating webhook can too. The extractor does not model them, so a
  container that relies on a `LimitRange` fails this rule even though it runs with resources. Either
  put the values in the manifest (recommended: the review sees them) or waive the rule for those
  containers with an exception.
- Pod-level `spec.resources`, ephemeral containers and `resizePolicy` are not read.
- `ResourceQuota` requirements and the sizing of the values are not checked.
