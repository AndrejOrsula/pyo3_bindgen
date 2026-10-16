import sys
import types


pkg = types.ModuleType("live_baseline_pkg")
pkg.__path__ = []
sys.modules["live_baseline_pkg"] = pkg

owner_reads = []
pkg.owner_reads = owner_reads


class CountingMeta(type):
    def __getattribute__(cls, name):
        if name in {"__bases__", "__mro__"}:
            owner_reads.append(f"{cls.__module__}.{cls.__qualname__}.{name}")
        return super().__getattribute__(name)


def reset_owner_reads():
    del owner_reads[:]


pkg.reset_owner_reads = reset_owner_reads


dispatch_receiver_modules = []
dispatch_value_modules = []
dispatch_class_modules = []


def _install(name, source):
    module = types.ModuleType(name)
    module.__package__ = name.rpartition(".")[0]
    module.__dict__["CountingMeta"] = CountingMeta
    module.__dict__["owner_reads"] = owner_reads
    module.__dict__["dispatch_receiver_modules"] = dispatch_receiver_modules
    module.__dict__["dispatch_value_modules"] = dispatch_value_modules
    module.__dict__["dispatch_class_modules"] = dispatch_class_modules
    sys.modules[name] = module
    setattr(pkg, name.rsplit(".", 1)[1], module)
    exec(source, module.__dict__)


_install(
    "live_baseline_pkg.a",
    """
class Item:
    pass


class A(metaclass=CountingMeta):
    def __init__(self, value: "Item"):
        self._item = value

    def foo(self, value: "Item") -> "Item":
        assert type(self).__module__ == "live_baseline_pkg.b"
        dispatch_receiver_modules.append(type(self).__module__)
        dispatch_value_modules.append(type(value).__module__)
        return value

    @staticmethod
    def static_item(value: "Item") -> "Item":
        return value

    @classmethod
    def class_item(cls, value: "Item") -> "Item":
        assert cls.__module__ == "live_baseline_pkg.b"
        dispatch_class_modules.append(cls.__module__)
        return value

    @property
    def item(self) -> "Item":
        return self._item

    @item.setter
    def item(self, value: "Item"):
        self._item = value
""",
)

_install(
    "live_baseline_pkg.b",
    """
from live_baseline_pkg.a import A


class Item:
    pass


class B(A):
    def bar(self, value: "Item") -> "Item":
        assert type(self) is B
        assert type(value) is Item
        return value
""",
)
