# `infra.services_select_workloads`

**Every Service that declares a selector must select at least one workload.**

## Why

A Service whose selector matches no pod has no endpoints: clients get connection errors with
nothing in the Service object to say why. The usual causes are a typo in a label, a label renamed
in the Deployment but not in the Service, and a Deployment deleted while its Service stayed.
Catching it in review is cheaper than in an incident.

## How the verdict is decided

For every `k8s.Service` with `has_selector` true (a non-empty literal `spec.selector`), the facts
must contain at least one `Service.selects(Workload)` edge: a workload of the same namespace, in
the same extraction target, whose pod-template labels (a Pod's own labels) contain every
selector pair. Services without a selector (`ExternalName`, hand-managed `Endpoints`, `selector:
{}`) are skipped.

## Fix

Correct the selector or the pod-template labels so that they match, or delete the Service.

```yaml
# Service
selector: {app: payments-api}
# Deployment .spec.template.metadata.labels
labels:   {app: payments-api}
```

## Not covered

- References resolve **within one extraction target**. A Service selecting pods defined elsewhere
  (another target, a Helm release rendered separately, an operator, another namespace's tooling)
  fails the rule because those pods are invisible. Put every manifest of one environment in one
  target (`siv/runtime.toml`), or waive the Service.
- Only pod controllers the extractor types as `k8s.Workload` (Deployment, StatefulSet, DaemonSet,
  Job, CronJob, Pod) count. Pods created by other controllers (a ReplicaSet applied alone, a CRD
  such as a Knative `Service` or an operator-managed database) are `k8s.Object`s, so a Service in
  front of them fails.
- Whether the selected pods are ready, or the Service ports match the container ports, is not
  checked.
