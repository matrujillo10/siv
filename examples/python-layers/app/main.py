from app.users.controller import get_user
from app.sites.controller import get_site

routes = {"/users/{id}": get_user, "/sites/{id}": get_site}
