CREATE TABLE public.customers (
  id INT PRIMARY KEY,
  email TEXT NOT NULL
);

ALTER TABLE public.customers ADD COLUMN org_id TEXT NOT NULL;
