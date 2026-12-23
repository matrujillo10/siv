"""Notifier that posts to a webhook."""

from __future__ import annotations

import requests

from orderdesk.domain.models import Order
from orderdesk.domain.ports import Notifier


class HttpNotifier(Notifier):
    def __init__(self, url: str) -> None:
        self._url = url

    def order_placed(self, order: Order) -> None:
        requests.post(self._url, json={"order": order.id}, timeout=5)
