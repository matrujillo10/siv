"""Validate the mechanism on a small SQLite database. Does not use PostHog's app."""
import django
from django.conf import settings

settings.configure(
    DATABASES={"default": {"ENGINE": "django.db.backends.sqlite3", "NAME": ":memory:"}},
    INSTALLED_APPS=[],
)
django.setup()

from django.db import connection, models
from django.test.utils import CaptureQueriesContext
from rest_framework import serializers


class Place(models.Model):
    name = models.CharField(max_length=50)

    class Meta:
        app_label = "trips"


class Journey(models.Model):
    origin = models.ForeignKey(Place, on_delete=models.CASCADE, related_name="+")
    destination = models.ForeignKey(Place, on_delete=models.CASCADE, related_name="+")
    depot = models.ForeignKey(Place, on_delete=models.CASCADE, related_name="+")

    class Meta:
        app_label = "trips"


class Indirect(serializers.ModelSerializer):
    origin_id = serializers.IntegerField(source="origin.id")
    destination_id = serializers.IntegerField(source="destination.id")
    depot_name = serializers.CharField(source="depot.name")

    class Meta:
        model = Journey
        fields = ["origin_id", "destination_id", "depot_name"]


class Columns(serializers.ModelSerializer):
    origin_id = serializers.IntegerField()
    destination_id = serializers.IntegerField()
    depot_name = serializers.CharField(source="depot.name")

    class Meta:
        model = Journey
        fields = ["origin_id", "destination_id", "depot_name"]


def render(serializer, count, *joins):
    with CaptureQueriesContext(connection) as queries:
        rows = Journey.objects.order_by("pk").select_related("depot", *joins)[:count]
        data = serializer(rows, many=True).data
    return data, len(queries)


if __name__ == "__main__":
    with connection.schema_editor() as db:
        db.create_model(Place)
        db.create_model(Journey)
    depot = Place.objects.create(name="Central")
    for i in range(6):
        Journey.objects.create(origin=Place.objects.create(name=f"From {i}"),
                               destination=Place.objects.create(name=f"To {i}"), depot=depot)
    for n in (1, 6):
        a, lazy = render(Indirect, n)
        b, local = render(Columns, n)
        c, eager = render(Indirect, n, "origin", "destination")
        if len(a) != n or a != b or a != c or (lazy, local, eager) != (1 + 2 * n, 1, 1):
            raise AssertionError((a, b, c, lazy, local, eager))
        print(f"{n} rows · related IDs {lazy} queries · columns {local} · joins {eager} · same response")
