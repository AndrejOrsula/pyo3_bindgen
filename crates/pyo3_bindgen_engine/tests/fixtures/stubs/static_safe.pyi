__all__ = ("convert", "Client")


def answer() -> int: ...


def convert(
    count: int,
    /,
    label: str = "not evaluated",
    *values: float,
    enabled: bool = True,
    **metadata: str,
) -> str: ...


class Client:
    name: str

    def __init__(self, name: str = "default") -> None: ...

    def read(this, count: int) -> str: ...

    def __call__(self, amount: int) -> int: ...

    @property
    def ready(self) -> bool: ...

    @ready.setter
    def ready(self, value: bool) -> None: ...

    @classmethod
    def named(target, self: str, cls: int) -> Client: ...

    @staticmethod
    def normalize(value: str) -> str: ...
