"""SQL implementation of the order repository."""

from __future__ import annotations

from sqlalchemy import create_engine, text

from orderdesk.domain.models import Order
from orderdesk.domain.ports import OrderRepository


class SqlOrderRepository(OrderRepository):
    def __init__(self, url: str) -> None:
        self._engine = create_engine(url)

    def save(self, order: Order) -> None:
        with self._engine.begin() as conn:
            conn.execute(text("INSERT INTO orders (id) VALUES (:id)"), {"id": order.id})

    def get(self, order_id: str) -> Order | None:
        with self._engine.connect() as conn:
            row = conn.execute(text("SELECT id FROM orders WHERE id = :id"), {"id": order_id}).first()
        return None if row is None else Order(id=row[0], customer_email="")


def make_repository(url: str) -> SqlOrderRepository:
    return SqlOrderRepository(url)
