from app.sites.service import site_name
from app.users.db.queries import find_user


def user_profile(conn, user_id):
    row = find_user(conn, user_id)
    return {"id": user_id, "site": site_name(conn, row[0])}
