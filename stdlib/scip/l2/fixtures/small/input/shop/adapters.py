from shop.ports import Notifier
from shop.util import render


class EmailNotifier(Notifier):
    def send(self, to: str, body: str) -> None:
        print(render("To: {to}\n{body}", to=to, body=body))


class SmsNotifier(Notifier):
    def send(self, to: str, body: str) -> None:
        print(render("SMS {to}: {body}", to=to, body=body))
