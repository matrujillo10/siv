from app.users.service import user_profile


def get_user(conn, user_id):
    return user_profile(conn, user_id)
