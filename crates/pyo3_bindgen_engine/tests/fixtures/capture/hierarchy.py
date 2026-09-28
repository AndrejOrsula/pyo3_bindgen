"""Nominal ownership, descriptors and enum aliases."""

import enum as _enum

__all__ = ["Base", "Child", "Color", "Alias", "identity", "make", "answer"]


class Color(_enum.IntEnum):
    """A closed ordinary enum."""

    RED = 1
    CRIMSON = 1
    BLUE = 2


class Base:
    """Base API."""

    def __init__(self, value: int = 7) -> None:
        self._value = value

    def echo(self, other: "Base") -> "Base":
        return other

    @classmethod
    def cls_arg(implicit, cls: int) -> int:
        return cls

    @staticmethod
    def self_arg(self: str) -> str:
        return self

    @property
    def value(self) -> int:
        """Read the current value."""
        return self._value

    @value.setter
    def value(self, value: int) -> None:
        """Replace the current value."""
        self._value = value

    @property
    def constant(self) -> str:
        return "fixed"

    text: bool

    @property
    def text(self) -> int:
        return self._value

    @text.setter
    def text(self, value: str) -> None:
        self._value = int(value)


class Child(Base):
    """Child API."""

    def __init__(self, value: int = 9) -> None:
        super().__init__(value)

    def child(self) -> str:
        return "child"


Alias = Base
answer = 42


def identity(value: Base) -> Base:
    return value


def make() -> Child:
    return Child()
