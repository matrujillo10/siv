from app.sites.db.queries import find_site


def site_name(conn, site_id):
    return find_site(conn, site_id)[0]
