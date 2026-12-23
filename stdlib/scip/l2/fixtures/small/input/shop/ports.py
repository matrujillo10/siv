from typing import Protocol


class Notifier(Protocol):
    def send(self, to: str, body: str) -> None: ...
