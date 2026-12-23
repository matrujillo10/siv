# `infra.serving_workloads_have_readiness_probe`

**Every (non-init) container of a workload that a Service selects must declare a readiness
probe.**

## Why

Without a readiness probe a pod joins the Service endpoints as soon as its container starts, so a
rolling update sends traffic to pods that are still loading, and a pod that is up but wedged is
never taken out of rotation. The probe is what makes a rollout safe and an unhealthy replica
invisible to clients.

## How the verdict is decided

A workload is *serving* when a `k8s.Service` selects it: `Service.selects(Workload)` in the
extractor facts, i.e. the Service's literal selector is a subset of the workload's pod-template
labels (a Pod's own labels) in the same namespace, within the same extraction target. For every
serving workload, each container with `init == false` must have `has_readiness_probe` (the
`readinessProbe` key present). Init containers run to completion and are never required to have one.
The finding is attributed to the workload; its tuple names the container.

Workloads no Service selects (Jobs, CronJobs, queue consumers, DaemonSets that only watch the
node) are not checked.

## Fix

```yaml
readinessProbe:
  httpGet: {path: /ready, port: 8080}
```

For a sidecar that does not serve traffic (a log shipper), add a probe if it has a meaningful
one, or waive it with an exception on the container name.

## Not covered

- **All containers, not only the one behind the Service port.** Kubernetes uses the readiness of
  *every* container of the pod, so every non-init container is required to declare a probe; there
  is no way to say which container serves the port.
- The probe's content is not judged (a probe that always succeeds satisfies the rule), and a
  `startupProbe` or `livenessProbe` is not a substitute.
- Services that live in another extraction target, or are created by an operator or at runtime, are
  unknown: a workload only selected by such a Service is not checked. Keep the Services and
  workloads of one environment in one target.
- Services with `selector: {}` or no selector select nothing in the facts (see
  `infra.services_select_workloads`).
