from urllib.request import urlopen


def buy_label(parcel_id):
    data = str(parcel_id).encode()
    with urlopen("https://carrier.invalid/labels", data, timeout=5) as response:
        return response.read()


def email_label(label):
    with urlopen("https://mailer.invalid/send", label, timeout=5):
        pass
