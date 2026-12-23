-- pg_dump style preamble: statements that never change the schema.
SET statement_timeout = 0;
SET client_encoding = 'UTF8';
SELECT pg_catalog.set_config('search_path', '', false);
CREATE EXTENSION IF NOT EXISTS pgcrypto;

CREATE SCHEMA billing;
CREATE SCHEMA audit;

CREATE TABLE public.customers (
    id          uuid DEFAULT gen_random_uuid() PRIMARY KEY,
    tenant_id   uuid NOT NULL,
    "Email"     text NOT NULL,
    name        text
);

CREATE TABLE billing.invoices (
    id           bigserial,
    customer_id  uuid NOT NULL,
    tenant_id    uuid NOT NULL,
    total        numeric(12,2) NOT NULL,
    status       text NOT NULL DEFAULT 'draft',
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (customer_id) REFERENCES public.customers (id) ON DELETE RESTRICT ON UPDATE CASCADE
);

CREATE TABLE billing.invoice_lines (
    invoice_id  bigint NOT NULL,
    tenant_id   uuid NOT NULL,
    line_no     integer NOT NULL,
    sku         text,
    PRIMARY KEY (tenant_id, invoice_id, line_no),
    FOREIGN KEY (tenant_id, invoice_id) REFERENCES billing.invoices (tenant_id, id)
);

CREATE TABLE audit.events (
    id        bigserial PRIMARY KEY,
    at        timestamptz NOT NULL DEFAULT now(),
    actor     text,
    payload   jsonb
);

CREATE TEMP TABLE import_scratch (id int, raw text);
INSERT INTO public.customers (tenant_id, "Email") VALUES (gen_random_uuid(), 'a@b.c; DROP TABLE public.customers');
DROP TABLE import_scratch;
