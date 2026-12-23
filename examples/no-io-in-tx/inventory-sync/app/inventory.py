from django.db import transaction

from app.warehouse import fetch_stock


def apply_snapshot(item, snapshot):
    if snapshot["revision"] <= item.revision:
        return False
    item.quantity = snapshot["quantity"]
    item.revision = snapshot["revision"]
    item.save()
    return True


def sync_stock(items, sku):
    with transaction.atomic():
        item = items.select_for_update().get(sku=sku)
        snapshot = fetch_stock(sku)
        return apply_snapshot(item, snapshot)
