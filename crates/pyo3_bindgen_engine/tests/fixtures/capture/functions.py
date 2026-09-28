"""Capture functions with defaults and all parameter kinds."""


def blend(first: int, /, label: str = "original", *args, enabled: bool = True, **kwargs) -> str:
    """Defaults remain owned by the currently imported Python callable."""
    return f"{first}:{label}:{enabled}:{args}:{sorted(kwargs.items())}"


def containers(value: "dict[str, tuple[int, str]]", items: "list[int] | None" = None) -> "list[int]":
    return [pair[0] for pair in value.values()] + ([] if items is None else items)


def unannotated(value):
    return value
