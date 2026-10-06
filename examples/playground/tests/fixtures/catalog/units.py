"""Unit conversions."""

PARSEC_IN_LIGHT_YEARS: float = 3.26156


def parsecs_to_light_years(parsecs: float) -> float:
    """Converts parsecs to light years."""
    return parsecs * PARSEC_IN_LIGHT_YEARS
