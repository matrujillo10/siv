-- Taskboard: a small multi-tenant SaaS. Every customer is an organization; its rows live in
-- shared tables and carry the organization's id in `tenant_id`.

CREATE TABLE organizations (
    id          uuid PRIMARY KEY,
    name        text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now()
);

-- Shared reference data, identical for every tenant.
CREATE TABLE countries (
    code  char(2) PRIMARY KEY,
    name  text NOT NULL
);

CREATE TABLE users (
    id         uuid PRIMARY KEY,
    tenant_id  uuid NOT NULL REFERENCES organizations (id),
    email      text NOT NULL,
    country    char(2) REFERENCES countries (code)
);

CREATE TABLE projects (
    id         uuid PRIMARY KEY,
    tenant_id  uuid REFERENCES organizations (id),
    name       text NOT NULL
);

CREATE TABLE tasks (
    id          uuid PRIMARY KEY,
    project_id  uuid NOT NULL REFERENCES projects (id),
    title       text NOT NULL,
    done        boolean NOT NULL DEFAULT false
);
