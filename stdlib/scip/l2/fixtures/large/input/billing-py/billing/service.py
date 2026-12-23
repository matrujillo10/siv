import json

from billing.models import Invoice, Money
from billing.repo import Repository


def format_total(invoice: Invoice) -> str:
    return json.dumps({"number": invoice.number, "cents": invoice.total().cents})


class InvoiceService:
    def __init__(self, repo: Repository) -> None:
        self.repo = repo

    def create(self, number: str, cents: list[int]) -> Invoice:
        def to_money(c: int) -> Money:
            return Money(c)

        invoice = Invoice(number, [to_money(c) for c in cents])
        self.repo.add(invoice)
        return invoice

    def describe(self, number: str) -> str:
        return format_total(self.repo.get(number))
