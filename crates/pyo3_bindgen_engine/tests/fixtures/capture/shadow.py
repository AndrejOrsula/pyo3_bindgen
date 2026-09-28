class int:
    def __init__(self, value: "builtins.int" = 5) -> None:
        self._value = value

    @property
    def value(self) -> "builtins.int":
        return self._value


def native(value: "builtins.int") -> "builtins.int":
    return value + 1


def nominal(value: int) -> int:
    return value


def nested(value: "list[int]") -> "list[int]":
    return value
