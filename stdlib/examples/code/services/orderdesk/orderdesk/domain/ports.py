"""What the domain needs from the outside world (hexagonal ports)."""

from __future__ import annotations

from typing import Protocol

from orderdesk.domain.models import Order


class OrderRepository(Protocol):
    def save(self, order: Order) -> None: ...

    def get(self, order_id: str) -> Order | None: ...


class Notifier(Protocol):
    def order_placed(self, order: Order) -> None: ...


class AuditLog(Protocol):
    """Declared but never implemented: `ports_have_implementations` reports it."""

    def record(self, event: str) -> None: ...
