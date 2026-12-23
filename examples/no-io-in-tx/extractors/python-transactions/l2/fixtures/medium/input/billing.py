"""Medium: Django atomic (decorator + context manager), import aliases, post-commit hooks."""
import requests as r
from django.db import transaction
from django.db.transaction import atomic
from httpx import get as fetch


def send_event(order=None):
    r.post("https://hooks.example.com/orders", json={"order": order.id} if order else {})


@transaction.atomic
def charge(order):
    order.save()
    r.post("https://pay.example.com/charge", json={"order": order.id})


@atomic(using="replica")
def refresh(order):
    order.save()
    return fetch(order.url)


@atomic
def settle(order):
    order.save()
    transaction.on_commit(lambda: send_event(order))


def archive(order):
    with transaction.atomic():
        order.save()
        transaction.on_commit(send_event)
    r.get("https://pay.example.com/ping")
