"""Python enums exposed as Rust enums."""

import enum


class Colour(enum.Enum):
    """A primary colour."""

    RED = 1
    GREEN = 2
    BLUE = 3


class Finish(enum.StrEnum):
    """How a surface reflects light."""

    MATTE = "matte"
    GLOSS = "gloss"


MIXES = {
    frozenset({Colour.RED, Colour.GREEN}): "yellow",
    frozenset({Colour.GREEN, Colour.BLUE}): "cyan",
    frozenset({Colour.RED, Colour.BLUE}): "magenta",
}


def mix(first: Colour, second: Colour) -> str:
    """Return the colour made by two primary colours of light."""
    return MIXES.get(frozenset({first, second}), first.name.lower())


def paint(colour: Colour, finish: Finish = Finish.MATTE) -> str:
    """Describe a painted colour and finish."""
    return f"{finish.value} {colour.name.lower()}"
