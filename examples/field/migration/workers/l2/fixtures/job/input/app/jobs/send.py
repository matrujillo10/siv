POOL = "batch"
TIMEOUT_S = 20
LEASE_S = 30


def load(db, key):
    return db.fetch(key)


def run(db, keys):
    for key in keys:
        yield load(db, key)
