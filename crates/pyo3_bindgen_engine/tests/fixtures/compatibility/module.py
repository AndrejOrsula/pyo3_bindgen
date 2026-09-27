from __future__ import annotations

from enum import Enum as _Enum
import typing


def absent(value):
    return value


def choose(value: int | str) -> int | str:
    return value


def configured(count: int = 1, *, label: str = "default") -> str:
    return f"{count}:{label}"


async def fetch(value: int) -> str:
    return str(value)


def gen(value: int) -> int:
    return value + 1


def intentional(value: typing.Any) -> typing.Any:
    return value


def kinds(first: int, second: int = 2, /, named: int = 3, *items: int,
          required_label: str, label: str = "default", **extras: int) -> str:
    return f"{first}:{second}:{named}:{items}:{required_label}:{label}:{sorted(extras.items())}"


def literal(value: typing.Literal["a", "b"]) -> typing.Literal["a", "b"]:
    return value


def optional_value(value: str | None = None) -> None:
    return None


def paint(value: Color) -> Color:
    return value


def unresolved(value: MissingType) -> MissingType:
    return value


async def values(value: int):
    yield value


count = 7


class Base:
    value: int

    def __init__(self, value: int = 5):
        self.value = value

    def method(self, extra: int = 1) -> int:
        return self.value + extra

    @property
    def text(self) -> str:
        return str(self.value)

    @text.setter
    def text(self, value: int):
        self.value = value

    @property
    def double(self) -> int:
        return 2 * self.value


class Child(Base):
    pass


class Color(_Enum):
    """Compatibility colors."""

    BLUE = "blue"
    RED = "red"
