"""Temporary package with recovered exports and an optional child that fails late."""

import contextlib
import pathlib
import sys
import tempfile


@contextlib.contextmanager
def package():
    sources = {
        "__init__.py": """
from .wrapped import Holder as wrapped
from .function import original as function
from .enumeration import Kind as enumeration
class Token:
    def __init__(self): pass
""",
        "wrapped.py": """
class Holder:
    def __init__(self): self._value = 1
    def echo(self, value: int) -> int: return value
    @property
    def value(self) -> int: return self._value
    @value.setter
    def value(self, value: int): self._value = value
class Unrecovered:
    def other(self) -> int: return 2
""",
        "function.py": """
class Token:
    def __init__(self): pass
def original(value: "Token") -> "Token": return value
def unrecovered(value: str) -> str: return value
""",
        "enumeration.py": """
from enum import IntEnum as _IntEnum
class Kind(_IntEnum):
    FIRST = 1
    SECOND = 2
""",
        "broken.py": """
import sys as _sys
import types as _types
class _Broken(_types.ModuleType):
    def __getattribute__(self, name):
        if name == '__doc__':
            raise RuntimeError('optional child documentation unavailable')
        return super().__getattribute__(name)
_sys.modules[__name__].__class__ = _Broken
def observed(value: int) -> int: return value
""",
    }
    with tempfile.TemporaryDirectory(prefix="pyo3_bindgen_capture_acquisition_") as root:
        path = pathlib.Path(root, "capture_recovery")
        path.mkdir()
        for name, source in sources.items():
            (path / name).write_text(source, encoding="utf-8")
        sys.path.insert(0, root)
        try:
            import capture_recovery

            yield capture_recovery
        finally:
            sys.path.remove(root)
            for name in tuple(sys.modules):
                if name == "capture_recovery" or name.startswith("capture_recovery."):
                    del sys.modules[name]
