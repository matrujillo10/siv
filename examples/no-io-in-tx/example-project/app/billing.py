"""Violation 2 (transitive, Django): the helper called inside `@transaction.atomic` alerts the export team.

The post-commit variant below is compliant."""
from django.db import transaction

from app import notifications


class Billing:
    @transaction.atomic
    def charge(self, invoice):
        invoice.save()
        self.announce(invoice)

    def announce(self, invoice):
        notifications.send_mail("ops@example.com", f"Queue export {invoice.id}")

    def charge_deferred(self, invoice):
        with transaction.atomic():
            invoice.save()
            transaction.on_commit(lambda: self.announce(invoice))
