from shop.adapters import EmailNotifier
from shop.orders import OrderService


def main() -> None:
    service = OrderService(EmailNotifier())
    service.place("ana@example.com", 10)


if __name__ == "__main__":
    main()
