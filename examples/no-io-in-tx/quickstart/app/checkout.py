from django.db import transaction

from app.storage import upload


@transaction.atomic
def place(order):
    order.save()
    upload(f"audit/{order.id}", b"")
