"""Discount codes. Imports `pricing` back to reprice loyalty orders: an import cycle."""

from __future__ import annotations

import orderdesk.domain.pricing
from orderdesk.domain.models import Order


def discount_cents(order: Order, code: str) -> int:
    if code == "LOYAL":
        return order.total_cents() // 10
    return 0


def loyalty_price_cents(order: Order) -> int:
    return orderdesk.domain.pricing.price_cents(order, "LOYAL")
