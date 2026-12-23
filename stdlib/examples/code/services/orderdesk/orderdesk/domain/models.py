"""Order model: pure data and arithmetic, no I/O."""

from __future__ import annotations

from dataclasses import dataclass, field


@dataclass
class Line:
    sku: str
    quantity: int
    unit_price_cents: int


@dataclass
class Order:
    id: str
    customer_email: str
    lines: list[Line] = field(default_factory=list)

    def total_cents(self) -> int:
        return sum(line.quantity * line.unit_price_cents for line in self.lines)
