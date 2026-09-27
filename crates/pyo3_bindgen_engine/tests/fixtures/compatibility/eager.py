from typing import Any

NoneType = type(None)
_opaque = object()


def absent(value):
    return value


def intentional(value: Any) -> Any:
    return value


def explicit_none() -> None:
    return None


def explicit_none_type() -> NoneType:
    return None


def dishonest_none() -> None:
    return 42


def opaque(value: _opaque) -> _opaque:
    return value


def signatureless(value: int) -> int:
    return value


signatureless.__signature__ = "unreadable"
