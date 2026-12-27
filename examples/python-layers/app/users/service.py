from app.sites.service import site_name


def user_profile(conn, user_id):
    row = conn.execute("SELECT site_id FROM users WHERE id = %s", (user_id,)).fetchone()
    return {"id": user_id, "site": site_name(conn, row[0])}
