CREATE TABLE public.invoices (
  id INT PRIMARY KEY,
  org_id TEXT NOT NULL,
  amount_cents INT NOT NULL
);

-- Excluded by explicit override in siv/binder.siv ("Shared read-only reference catalogs")
CREATE TABLE public.global_currencies (
  code TEXT PRIMARY KEY,
  symbol TEXT NOT NULL
);
