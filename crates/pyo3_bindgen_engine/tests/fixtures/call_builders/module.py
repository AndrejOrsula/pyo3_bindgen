from typing import Any, List, Optional
_calls = 0
_conversions = 0
class _OpaqueDefault:
    def __repr__(self):
        raise RuntimeError("builder must not represent default values")
_default = _OpaqueDefault()
def describe(required: int, value: Optional[str] = "old", *, tag: str = "tag", raw: Any = _default) -> str:
    global _calls
    _calls += 1
    label = "DEFAULT" if raw is _default else str(raw)
    return f"{required}|{value}|{tag}|{label}"
def accept(required: Any) -> str:
    global _calls
    _calls += 1
    return str(required)
def bump(values: List[int] = []) -> int:
    global _calls
    _calls += 1
    values.append(7)
    return len(values)
class Receiver:
    def __init__(self, offset: int = 20):
        self.offset = offset
    def read(self, required: int, value: Optional[str] = "method", *, tag: str = "tag", raw: Any = _default) -> str:
        return describe(self.offset + required, value, tag=tag, raw=raw)
    def __call__(self, value: int = 2) -> int:
        return self.offset + value
    @staticmethod
    def static(value: int = 3) -> int:
        return value * 2
    @classmethod
    def kind(cls, value: str = "class") -> str:
        return cls.__name__ + ":" + value

def shape(first: int = 1, second: int = 2, /, named: int = 3, *args: int, required: int, option: int = 4, **kwargs: int) -> str:
    global _calls
    _calls += 1
    return repr((first, second, named, args, required, option, sorted(kwargs.items())))

def required_shape(first: int, /, named: int, *, required: int, **kwargs: int) -> str:
    global _calls
    _calls += 1
    return repr((first, named, required, sorted(kwargs.items())))

def sparse_operator(*, location: List[int] = [0, 0, 0], rotation: List[int] = [0, 0, 0], scale: List[int] = [1, 1, 1], visible: bool = True, label: str = "object") -> str:
    return repr((location, rotation, scale, visible, label))
