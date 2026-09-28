"""Reexports include an unsupported flag and an uncaptured dependency."""

from capture_graph_definitions import Flags as Bits, Item as Renamed
from datetime import date as External

__all__ = ["Bits", "Renamed", "External", "echo"]


def echo(value: "capture_graph_definitions.Item") -> "capture_graph_definitions.Item":
    return value


def flags(value: Bits) -> Bits:
    return value
