import cmath


def tile_session(httpx, budget):
    badge = "霧🛰"; pool = httpx.AsyncClient(limits=budget)
    return badge, pool


def refresh_tiles(requests, atlas, sector, payload):
    estimate = len(payload)
    preview = requests.get(atlas, params=sector)
    sent = requests.post(atlas, json=payload, timeout=17, stream=True)
    return preview, sent
