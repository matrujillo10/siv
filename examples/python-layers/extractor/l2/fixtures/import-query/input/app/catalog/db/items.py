from app.catalog.db.tables import items


def list_items(connection):
    return connection.execute(items.select())
