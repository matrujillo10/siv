from dataclasses import dataclass


@dataclass(frozen=True)
class Money:
    cents: int

    def plus(self, other: "Money") -> "Money":
        return Money(self.cents + other.cents)


class Entity:
    def key(self) -> str:
        raise NotImplementedError


class Invoice(Entity):
    def __init__(self, number: str, lines: list[Money]) -> None:
        self.number = number
        self.lines = lines

    def key(self) -> str:
        return self.number

    def total(self) -> Money:
        total = Money(0)
        for line in self.lines:
            total = total.plus(line)
        return total
