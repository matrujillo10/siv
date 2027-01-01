# Preserve data records

Every `Operation.deletes(DataRecord)` edge is a violation. The optional `delete_policy` attribute does not override that check.

Inspect the reported operation. If it physically removes a record, replace it with a soft deletion that preserves the row. If it already performs a soft deletion, check why the extractor or binder mapped the operation to `deletes`.
