CREATE TABLE invoices (
    id          uuid PRIMARY KEY,
    tenant_id   uuid NOT NULL REFERENCES organizations (id),
    amount_eur  numeric(12, 2) NOT NULL,
    issued_at   timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE api_keys (
    id          uuid PRIMARY KEY,
    tenant_id   uuid NOT NULL REFERENCES organizations (id),
    key_hash    text NOT NULL UNIQUE,
    created_at  timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE audit_log (
    id         bigint NOT NULL,
    tenant_id  uuid NOT NULL,
    action     text NOT NULL,
    at         timestamptz NOT NULL DEFAULT now()
);

-- Staging table that the nightly import truncates and refills.
CREATE TABLE legacy_import (
    payload  jsonb NOT NULL
);
