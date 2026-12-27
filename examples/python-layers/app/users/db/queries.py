from app.sites.db.tables import SITES


def find_user(conn, user_id):
    return conn.execute("SELECT site_id FROM users WHERE id = %s", (user_id,)).fetchone()


def users_with_sites(conn):
    sql = f"SELECT u.id, s.name FROM users u JOIN {SITES} s ON s.id = u.site_id"
    return conn.execute(sql).fetchall()
