BEGIN;

CREATE TABLE tenants (
    id    integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    slug  varchar(63) NOT NULL,
    CONSTRAINT tenants_slug_uq UNIQUE (slug)
);

CREATE TABLE accounts (
    id         bigint PRIMARY KEY,
    tenant_id  integer NOT NULL,
    owner_id   bigint,
    balance    numeric(12, 2) NOT NULL DEFAULT 0,
    FOREIGN KEY (tenant_id) REFERENCES tenants (id),
    CONSTRAINT accounts_owner_fk FOREIGN KEY (owner_id) REFERENCES accounts (id) ON DELETE SET NULL
);

CREATE TABLE payments (
    id          bigint PRIMARY KEY,
    account_id  bigint NOT NULL REFERENCES accounts (id),
    tenant_id   integer NOT NULL,
    amount      numeric(12, 2) NOT NULL,
    note        text
);

CREATE INDEX payments_account_idx ON payments (account_id);
CREATE INDEX payments_tenant_amount_idx ON payments (tenant_id, amount);

COMMIT;
