"""Optional independent check with Django, in-memory SQLite and a fake HTTP transport."""
import io
from pathlib import Path
import runpy
from unittest.mock import patch

import django
from django.conf import settings
from django.db import connection, transaction

HERE = Path(__file__).resolve().parent


class Parcel:
    pk = 42

    def save(self):
        with connection.cursor() as cursor:
            cursor.execute("INSERT INTO parcel VALUES (%s)", [self.pk])


def observe(source, rollback, expected):
    events = []

    def post(url, data, *, timeout):
        if url == "https://carrier.invalid/labels" and data == b"42":
            op = "purchase"
        elif url == "https://mailer.invalid/send" and data == b"label":
            op = "email"
        else:
            raise AssertionError((url, data))
        events.append((op, connection.in_atomic_block))
        return io.BytesIO(b"label")

    ship = runpy.run_path(str(HERE / source))["ship"]
    with patch("app.carrier.urlopen", post):
        with transaction.atomic():
            ship(Parcel())
            transaction.set_rollback(rollback)

    with connection.cursor() as cursor:
        cursor.execute("SELECT COUNT(*) FROM parcel")
        count, = cursor.fetchone()
        cursor.execute("DELETE FROM parcel")
    if events != expected or count != int(not rollback):
        raise AssertionError((source, rollback, events, count))
    calls = [f"{op} {'inside' if inside else 'after'}" for op, inside in events]
    print(f"{source} · {'rollback' if rollback else 'commit'} · {count} rows · {', '.join(calls) or 'no calls'}")


if __name__ == "__main__":
    settings.configure(DATABASES={"default": {"ENGINE": "django.db.backends.sqlite3", "NAME": ":memory:"}})
    django.setup()
    with connection.cursor() as cursor:
        cursor.execute("CREATE TABLE parcel (id INTEGER PRIMARY KEY)")
    observe("app/checkout.py", True, [("purchase", True)])
    observe("fixed/checkout.py", True, [])
    observe("app/checkout.py", False, [("purchase", True), ("email", False)])
    observe("fixed/checkout.py", False, [("purchase", False), ("email", False)])
