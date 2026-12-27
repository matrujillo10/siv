from app.clients.mail import send_welcome
from app.common.clock import now


def welcome(mailer, address):
    send_welcome(mailer, address)
    return now()
