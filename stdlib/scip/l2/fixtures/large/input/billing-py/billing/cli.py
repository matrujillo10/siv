from billing.repo import InMemoryRepo
from billing.service import InvoiceService


def run() -> str:
    service = InvoiceService(InMemoryRepo())
    service.create("INV-1", [100, 250])
    return service.describe("INV-1")
