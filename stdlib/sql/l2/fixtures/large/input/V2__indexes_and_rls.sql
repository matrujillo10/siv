SET search_path = billing, public;

-- unqualified names now resolve along the search_path
CREATE INDEX invoices_customer_idx ON invoices (customer_id);
CREATE INDEX invoices_open_idx ON invoices (tenant_id, status) WHERE status <> 'paid';
CREATE INDEX invoices_total_expr_idx ON invoices (lower(status), total);
CREATE UNIQUE INDEX customers_tenant_email_key ON public.customers (tenant_id, "Email");
CREATE INDEX audit_events_at_idx ON audit.events USING brin (at);

ALTER TABLE invoices ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.customers ENABLE ROW LEVEL SECURITY;
CREATE POLICY invoices_tenant ON invoices
    USING (tenant_id = current_setting('app.tenant_id')::uuid)
    WITH CHECK (tenant_id = current_setting('app.tenant_id')::uuid);
CREATE POLICY customers_tenant ON public.customers
    FOR ALL TO app
    USING (tenant_id = current_setting('app.tenant_id')::uuid);

CREATE FUNCTION billing.touch() RETURNS trigger AS $body$
BEGIN
    -- opaque body: nothing in here is replayed
    DROP TABLE public.customers;
    CREATE TABLE ghost (id int);
    RETURN NEW;
END;
$body$ LANGUAGE plpgsql;
CREATE TRIGGER invoices_touch BEFORE UPDATE ON invoices FOR EACH ROW EXECUTE FUNCTION billing.touch();
DO $$ BEGIN ALTER TABLE public.customers DROP COLUMN name; END $$;
GRANT SELECT ON ALL TABLES IN SCHEMA billing TO app;
COMMENT ON TABLE billing.invoices IS 'one row; per invoice';
