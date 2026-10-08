from typing import overload


@overload
def free(value: int) -> str: ...


@overload
def free(value: str = "fallback") -> int: ...


class Factory:
    @overload
    def instance(self, value: int) -> str: ...

    @overload
    def instance(self, value: str) -> int: ...

    @overload
    @classmethod
    def class_method(target, self: int) -> str: ...

    @classmethod
    @overload
    def class_method(target, self: str = "fallback") -> int: ...

    @overload
    @staticmethod
    def static(self: int) -> str: ...

    @staticmethod
    @overload
    def static(self: str) -> int: ...

    @overload
    def __init__(self, value: int) -> None: ...

    @overload
    def __init__(self, value: str = "fallback") -> None: ...
