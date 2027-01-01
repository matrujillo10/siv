# Give each tenant table an identifier column

Each member of `TenantScoped` must have a `Table.has` edge to a column whose name matches `column_name`. The default name is `tenant_id`.

Check the table's classification and column mappings before changing its schema. If the column is missing, add it through a migration and populate existing rows appropriately. A matching name alone says nothing about nullability, indexing or access policies.
