from typing import overload


@overload
def lookup(value: int) -> str: ...


@overload
def lookup(value: str) -> int: ...
