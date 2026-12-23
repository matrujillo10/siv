from app import infra
from app.infra import storage


class BaseService:
    def audit(self, order):
        storage.upload(f"audit/{order.id}", b"")

    def announce(self, order):
        infra.send_mail(order.email, "hello")
