CREATE UNIQUE INDEX users_tenant_email_key ON users (tenant_id, email);
CREATE INDEX users_country_idx ON users (country);
CREATE INDEX projects_tenant_idx ON projects (tenant_id);
CREATE INDEX invoices_tenant_idx ON invoices (tenant_id);
CREATE INDEX api_keys_tenant_idx ON api_keys (tenant_id);

-- Row-level security.
ALTER TABLE users ENABLE ROW LEVEL SECURITY;
ALTER TABLE users FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON users
    USING (tenant_id = current_setting('app.tenant_id')::uuid);

ALTER TABLE projects ENABLE ROW LEVEL SECURITY;
ALTER TABLE projects FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON projects
    USING (tenant_id = current_setting('app.tenant_id')::uuid);

ALTER TABLE tasks ENABLE ROW LEVEL SECURITY;
ALTER TABLE tasks FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON tasks
    USING (project_id IN (SELECT id FROM projects));

-- The policy exists, but ENABLE ROW LEVEL SECURITY was never run: it is not enforced.
CREATE POLICY tenant_isolation ON invoices
    USING (tenant_id = current_setting('app.tenant_id')::uuid);

ALTER TABLE api_keys ENABLE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON api_keys
    USING (tenant_id = current_setting('app.tenant_id')::uuid);

-- Enabled and forced, but no policy: nobody but a superuser can read it.
ALTER TABLE audit_log ENABLE ROW LEVEL SECURITY;
ALTER TABLE audit_log FORCE ROW LEVEL SECURITY;
