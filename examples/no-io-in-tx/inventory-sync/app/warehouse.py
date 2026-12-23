import requests


def fetch_stock(sku):
    return requests.get(f"https://warehouse.example.com/stock/{sku}", timeout=5).json()
