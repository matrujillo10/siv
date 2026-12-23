"""Temporary bridge to the old reporting job; imports the legacy adapter on purpose."""

from __future__ import annotations

from orderdesk.adapters.sql_repo import SqlOrderRepository
from orderdesk.domain.models import Order


def export_for_reporting(repo: SqlOrderRepository, order: Order) -> None:
    repo.save(order)
