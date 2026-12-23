"""Small: SQLAlchemy `session.begin()` with and without I/O inside the transaction."""
import requests
from sqlalchemy.orm import Session


def notify(order_id):
    requests.post("https://hooks.example.com/orders", json={"id": order_id})


def place_order(session: Session, order):
    with session.begin():
        session.add(order)
        notify(order.id)


def place_order_then_notify(session: Session, order):
    with session.begin():
        session.add(order)
    notify(order.id)
