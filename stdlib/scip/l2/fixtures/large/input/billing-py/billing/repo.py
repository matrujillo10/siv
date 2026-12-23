from typing import Protocol

from billing.models import Invoice


class Repository(Protocol):
    def add(self, invoice: Invoice) -> None: ...

    def get(self, number: str) -> Invoice: ...


class InMemoryRepo(Repository):
    def __init__(self) -> None:
        self._items: dict[str, Invoice] = {}

    def add(self, invoice: Invoice) -> None:
        self._items[invoice.key()] = invoice

    def get(self, number: str) -> Invoice:
        return self._items[number]
