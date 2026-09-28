"""Definitions for partial-graph capture and replay."""

import enum as _enum

__all__ = ["Flags", "Item"]


class Flags(_enum.IntFlag):
    READ = 1
    WRITE = 2


class Item:
    def __init__(self, value: int = 4) -> None:
        self._value = value

    @property
    def value(self) -> int:
        return self._value


def extra() -> int:
    return 7
