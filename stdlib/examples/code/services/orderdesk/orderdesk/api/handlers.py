"""HTTP-facing handlers: the composition root."""

from __future__ import annotations

from orderdesk.adapters.http_notifier import HttpNotifier
from orderdesk.adapters.sql_repo import make_repository
from orderdesk.domain.models import Line, Order
from orderdesk.domain.services import OrderService


def place_order(order_id: str, email: str, sku: str) -> int:
    service = OrderService(make_repository("sqlite:///orders.db"), HttpNotifier("https://hooks.example.com/orders"))
    order = Order(id=order_id, customer_email=email, lines=[Line(sku=sku, quantity=1, unit_price_cents=1000)])
    service.place(order)
    return order.total_cents()
