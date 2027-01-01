POOL = "images"
TIMEOUT_S = 20
LEASE_S = 25


def lookup(db, key):
    return db.fetch(key)


def export(db, keys):
    records = db.fetch_many(keys)
    for key in keys:
        yield records[key].filename
