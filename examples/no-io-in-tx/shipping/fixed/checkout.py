from functools import partial

from django.db import transaction

from app.carrier import buy_label, email_label


def dispatch(parcel_id):
    email_label(buy_label(parcel_id))


@transaction.atomic
def ship(parcel):
    parcel.save()
    transaction.on_commit(
        partial(dispatch, parcel.pk)
    )
