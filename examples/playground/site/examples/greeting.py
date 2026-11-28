"""Functions with optional arguments."""


def greet(
    name: str, greeting: str = "Hello", punctuation: str = "!", shout: bool = False
) -> str:
    """Format a greeting."""
    text = f"{greeting}, {name}{punctuation}"
    return text.upper() if shout else text


def tally(*scores: int, bonus: int = 0) -> int:
    """Sum scores and a bonus."""
    return sum(scores) + bonus
