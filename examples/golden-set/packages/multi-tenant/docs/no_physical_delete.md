# Preserve data records

Every record is protected by default. Only records explicitly bound to
`PurgeEligible` may be physically deleted. The billing project puts expired
invoice PDFs in that subset so the retention rule can require their purge.
The optional `delete_policy` attribute alone grants no permission.

Inspect the reported operation and retention status. Preserve active records
with a soft deletion. If the operation already performs a soft deletion, check
why the extractor or binder mapped it to `deletes`.
