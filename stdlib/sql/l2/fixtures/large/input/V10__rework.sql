-- Sorts after V2 only with options.file_order = "natural".
ALTER TABLE public.customers RENAME COLUMN name TO display_name;
ALTER TABLE public.customers ADD COLUMN archived boolean NOT NULL DEFAULT false;
ALTER TABLE billing.invoices ADD CONSTRAINT invoices_status_chk CHECK (status IN ('draft', 'open', 'paid'));
ALTER TABLE billing.invoices DROP CONSTRAINT invoices_status_chk;
ALTER TABLE billing.invoice_lines DROP COLUMN sku;
ALTER TABLE billing.invoice_lines ADD COLUMN sku_id bigint;
CREATE TABLE billing.skus (id bigint PRIMARY KEY, code text NOT NULL UNIQUE);
ALTER TABLE billing.invoice_lines ADD FOREIGN KEY (sku_id) REFERENCES billing.skus (id);

-- retire the audit schema
DROP SCHEMA audit CASCADE;

-- renames keep dependents
ALTER TABLE billing.invoices RENAME TO bills;
ALTER INDEX billing.invoices_customer_idx RENAME TO bills_customer_idx;
DROP POLICY customers_tenant ON public.customers;
CREATE POLICY customers_tenant_read ON public.customers FOR SELECT USING (tenant_id = current_setting('app.tenant_id')::uuid);
