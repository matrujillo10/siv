"""Order use cases."""

from __future__ import annotations

import requests

from orderdesk.adapters.sql_repo import make_repository
from orderdesk.domain.models import Order
from orderdesk.domain.ports import Notifier, OrderRepository


class OrderService:
    def __init__(self, repo: OrderRepository, notifier: Notifier) -> None:
        self._repo = repo
        self._notifier = notifier

    def place(self, order: Order) -> None:
        self._repo.save(order)
        self._notifier.order_placed(order)


def default_service(notifier: Notifier) -> OrderService:
    # The domain reaches into an adapter instead of receiving the repository.
    return OrderService(make_repository("sqlite:///orders.db"), notifier)


def exchange_rate(currency: str) -> float:
    # The domain talks HTTP itself instead of going through a port.
    return requests.get(f"https://rates.example.com/{currency}", timeout=5).json()["rate"]
