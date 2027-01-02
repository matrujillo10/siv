from functools import partial

from django.db import transaction

from app.carrier import buy_label, email_label


@transaction.atomic
def ship(parcel):
    parcel.save()
    transaction.on_commit(
        partial(
            email_label,
            buy_label(parcel.pk),
        )
    )
