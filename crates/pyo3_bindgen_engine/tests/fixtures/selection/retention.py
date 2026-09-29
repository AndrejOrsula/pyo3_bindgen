import sys
import types
from enum import IntEnum


def _install(name, source):
    module = types.ModuleType(name)
    sys.modules[name] = module
    exec(source, module.__dict__)
    return module


retention = _install("retention", """
from enum import IntEnum
from typing import Any, Dict, List, Optional, Set


class ItemA:
    pass


class ItemB(ItemA):
    pass


class A:
    def foo(self, value: ItemA) -> ItemA:
        assert isinstance(value, ItemA)
        return value


class B(A):
    def __init__(self):
        self._value = 0

    def foo(self, value: ItemB) -> ItemB:
        assert isinstance(value, ItemB)
        return value

    def bar(self) -> int:
        return self._value

    def unrelated(self) -> int:
        return 99

    @property
    def value(self) -> int:
        return self._value

    @value.setter
    def value(self, value: int) -> None:
        self._value = value


class Key(IntEnum):
    FIRST = 1
    SECOND = 2


def echo_optional(value: Optional[List[ItemA]]) -> Optional[List[ItemA]]:
    if value is not None:
        assert all(isinstance(item, ItemA) for item in value)
    return value


def echo_dict(value: Dict[Key, ItemA]) -> Dict[Key, ItemA]:
    assert all(isinstance(key, Key) for key in value)
    assert all(isinstance(item, ItemA) for item in value.values())
    return value


def echo_optional_dict(value: Optional[Dict[Key, ItemA]]) -> Optional[Dict[Key, ItemA]]:
    if value is not None:
        assert all(isinstance(key, Key) for key in value)
        assert all(isinstance(item, ItemA) for item in value.values())
    return value


def echo_set(value: Set[Key]) -> Set[Key]:
    assert all(isinstance(key, Key) for key in value)
    return value


def echo_kwargs(**kwargs: Any) -> Any:
    return kwargs
""")


retention_api = _install("retention_api", """
from retention import ItemA as PublicItem
import retention as public


def echo(value: PublicItem) -> PublicItem:
    assert isinstance(value, PublicItem)
    return value


def via_module(value: public.ItemA) -> public.ItemA:
    assert isinstance(value, public.ItemA)
    return value
""")
