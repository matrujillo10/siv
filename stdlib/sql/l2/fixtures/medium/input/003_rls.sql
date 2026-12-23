ALTER TABLE payments ENABLE ROW LEVEL SECURITY;
ALTER TABLE accounts ENABLE ROW LEVEL SECURITY;
ALTER TABLE accounts FORCE ROW LEVEL SECURITY;

CREATE POLICY tenant_isolation ON payments
    USING (tenant_id = current_setting('app.tenant_id')::integer);
CREATE POLICY accounts_read ON accounts FOR SELECT TO app_reader, app_writer
    USING (tenant_id = current_setting('app.tenant_id')::integer);
CREATE POLICY accounts_write ON accounts AS RESTRICTIVE FOR UPDATE
    USING (balance >= 0) WITH CHECK (balance >= 0);

ALTER POLICY accounts_read ON accounts TO app_reader;
ALTER TABLE tenants RENAME TO orgs;
