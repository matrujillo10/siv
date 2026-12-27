from app.sites.db.tables import SITES


def find_site(conn, site_id):
    return conn.execute(f"SELECT name FROM {SITES} WHERE id = %s", (site_id,)).fetchone()
