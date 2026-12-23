"""A module that follows the rule: the transaction only touches the database; the e-mail is
sent after the commit."""
import smtplib

from sqlalchemy.orm import Session


def send_confirmation(order_id):
    with smtplib.SMTP("localhost") as server:
        server.sendmail("shop@example.com", ["customer@example.com"], f"order {order_id}")


def place_order(session: Session, order):
    with session.begin():
        session.add(order)
    send_confirmation(order.id)
