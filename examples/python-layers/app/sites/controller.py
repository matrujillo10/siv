from app.sites.service import site_name


def get_site(conn, site_id):
    return {"name": site_name(conn, site_id)}
