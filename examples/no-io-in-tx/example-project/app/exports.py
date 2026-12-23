"""Violation 3 (several I/O kinds): object storage and a subprocess inside `transaction.atomic()`."""
import subprocess

import boto3
from django.db import transaction


def export_invoices(invoices):
    with transaction.atomic():
        for invoice in invoices:
            invoice.mark_exported()
        s3 = boto3.client("s3")
        s3.put_object(Bucket="exports", Key="invoices.csv", Body=b"")
        subprocess.run(["gzip", "invoices.csv"], check=False)
