"""A small star catalog, with a submodule and an enumeration."""

from enum import Enum

from . import units

__all__ = ["Spectral", "Star", "brightest", "units"]


class Spectral(Enum):
    """Spectral classes of main-sequence stars."""

    O = "O"
    B = "B"
    A = "A"


class Star:
    """A star with a name and an apparent magnitude."""

    def __init__(self, name: str, magnitude: float, spectral: Spectral) -> None:
        self.name = name
        self.magnitude = magnitude
        self.spectral = spectral

    def is_visible(self, limit: float = 6.0) -> bool:
        """Whether the star is visible to the naked eye."""
        return self.magnitude <= limit


def brightest(stars: list[Star]) -> Star:
    """The brightest of the given stars."""
    return min(stars, key=lambda star: star.magnitude)
