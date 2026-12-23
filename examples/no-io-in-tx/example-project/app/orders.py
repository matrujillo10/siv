"""Violation 1 (direct): an HTTP call inside a SQLAlchemy transaction."""
import requests

from sqlalchemy.orm import Session


def place_order(session: Session, order):
    with session.begin():
        session.add(order)
        requests.post("https://hooks.example.com/orders", json={"id": order.id})
