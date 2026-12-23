from shop.ports import Notifier


def validate(total: int) -> bool:
    return total > 0


class OrderService:
    def __init__(self, notifier: Notifier) -> None:
        self.notifier = notifier

    def place(self, customer: str, total: int) -> bool:
        if not validate(total):
            return False
        self.notifier.send(customer, "order placed")
        return True
