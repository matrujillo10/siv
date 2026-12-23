# Example consumer project

A small shop whose `app/` package is checked with `no-io-in-tx`.

| module | what it shows | verdict |
|---|---|---|
| `app/clean.py` | the e-mail is sent after the transaction | passes |
| `app/orders.py` | `requests.post` directly inside `with session.begin()` | **violation** |
| `app/billing.py` | `@transaction.atomic` method → `self.announce` → `notifications.send_mail` → `smtplib` (transitive); `charge_deferred` defers the call with `transaction.on_commit` | **violation** (`charge`); `charge_deferred` is compliant |
| `app/exports.py` | `boto3` and `subprocess` inside `with transaction.atomic()` | **violation** |

```bash
siv --project example-project verify --strict
siv --project example-project run --static     # exit 1
```

Findings name the transaction scope, e.g. `app.orders.place_order#tx@8`. To see an options-driven case, add a module that uses your own unit of work and I/O client and list them under `[extractors.python-transactions.options]` in `siv/runtime.toml` (see the extractor README).

`siv/runtime.toml` marks the extractor `trusted = true` because it is a path dependency outside this project's root.
