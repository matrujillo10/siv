# Keep timeout budgets in order

For every worker, gateway and ingress connected by `fronts` and `exposes`, the worker timeout must be shorter than the gateway timeout, and the gateway timeout shorter than the ingress timeout. All three values are in milliseconds. Equal adjacent timeouts fail.

Inspect both relationships and the three configured values. For example, 500 ms, 750 ms and 1,000 ms satisfy the ordering. The rule checks complete chains only. It cannot establish whether every worker has a gateway.
