import sys
import types
from typing import Optional


pkg = types.ModuleType("live_candidates_pkg")
pkg.__path__ = []
pkg.events = []
sys.modules["live_candidates_pkg"] = pkg


def _install(name, source):
    module = types.ModuleType(name)
    module.__package__ = name.rpartition(".")[0]
    module.events = pkg.events
    sys.modules[name] = module
    setattr(pkg, name.rsplit(".", 1)[1], module)
    exec(source, module.__dict__)
    return module


_install(
    "live_candidates_pkg.a",
    '''
class Item:
    pass


class A:
    item_field: "Item"

    def __init__(self):
        self._value = 0

    def foo(self, value: "Item") -> "Item":
        events.append(("A.foo", type(self).__module__, type(value).__module__))
        return value

    def inherited_00(self, value: "Item") -> "Item":
        return value

    def inherited_01(self, value: "Item") -> "Item":
        return value

    def inherited_02(self, value: "Item") -> "Item":
        return value

    def inherited_03(self, value: "Item") -> "Item":
        return value

    def inherited_04(self, value: "Item") -> "Item":
        return value

    def inherited_05(self, value: "Item") -> "Item":
        return value

    def inherited_06(self, value: "Item") -> "Item":
        return value

    def inherited_07(self, value: "Item") -> "Item":
        return value

    def inherited_08(self, value: "Item") -> "Item":
        return value

    def inherited_09(self, value: "Item") -> "Item":
        return value

    def inherited_10(self, value: "Item") -> "Item":
        return value

    def inherited_11(self, value: "Item") -> "Item":
        return value

    def inherited_12(self, value: "Item") -> "Item":
        return value

    def inherited_13(self, value: "Item") -> "Item":
        return value

    def inherited_14(self, value: "Item") -> "Item":
        return value

    def inherited_15(self, value: "Item") -> "Item":
        return value

    def inherited_16(self, value: "Item") -> "Item":
        return value

    def inherited_17(self, value: "Item") -> "Item":
        return value

    def inherited_18(self, value: "Item") -> "Item":
        return value

    def inherited_19(self, value: "Item") -> "Item":
        return value

    def inherited_20(self, value: "Item") -> "Item":
        return value

    def inherited_21(self, value: "Item") -> "Item":
        return value

    def inherited_22(self, value: "Item") -> "Item":
        return value

    def inherited_23(self, value: "Item") -> "Item":
        return value

    @staticmethod
    def make_item(value: "Item") -> "Item":
        events.append(("A.make_item", "live_candidates_pkg.a", type(value).__module__))
        return value

    @classmethod
    def class_item(cls, value: "Item") -> "Item":
        events.append(("A.class_item", cls.__module__, type(value).__module__))
        return value

    @property
    def value(self) -> int:
        return self._value

    @value.setter
    def value(self, value: int) -> None:
        self._value = value
''',
)


_install(
    "live_candidates_pkg.b",
    '''
from typing import Optional

from live_candidates_pkg.a import A


class Item:
    pass


class B(A):
    def __init__(self):
        super().__init__()
        events.append(("B.__init__", type(self).__module__, type(self).__name__))

    def foo(self, value: "Item") -> "Item":
        events.append(("B.foo", type(self).__module__, type(value).__module__))
        return value

    def bar(self, value: "Item") -> "Item":
        events.append(("B.bar", type(self).__module__, type(value).__module__))
        return value

    def optional(self, value: Optional["Item"] = None) -> Optional["Item"]:
        events.append(("B.optional", type(self).__module__, None if value is None else type(value).__module__))
        return value

    def __call__(self, value: "Item") -> "Item":
        events.append(("B.call", type(self).__module__, type(value).__module__))
        return value


class C(A):
    pass


class D(A):
    def own(self, value: "Item") -> "Item":
        return value


class E(A):
    pass
''',
)


_install(
    "live_candidates_pkg.api",
    '''
from typing import Optional

from live_candidates_pkg.a import Item as PublicItem
import live_candidates_pkg.a as public
from live_candidates_pkg.b import Item as PublicBItem


def echo(value: "PublicItem") -> "PublicItem":
    events.append(("api.echo", type(value).__module__, type(value).__module__))
    return value


def via_module(value: "public.Item") -> "public.Item":
    events.append(("api.via_module", type(value).__module__, type(value).__module__))
    return value


def optional(value: Optional["PublicBItem"] = None) -> Optional["PublicBItem"]:
    module = None if value is None else type(value).__module__
    events.append(("api.optional", module or "None", module or "None"))
    return value
''',
)
