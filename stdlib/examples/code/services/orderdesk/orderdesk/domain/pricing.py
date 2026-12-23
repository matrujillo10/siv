"""Pricing: asks `discounts` for the amount to take off."""

from __future__ import annotations

import orderdesk.domain.discounts
from orderdesk.domain.models import Order


def price_cents(order: Order, code: str) -> int:
    return order.total_cents() - orderdesk.domain.discounts.discount_cents(order, code)
