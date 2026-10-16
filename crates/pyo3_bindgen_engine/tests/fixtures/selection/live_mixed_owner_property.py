import sys
import types


pkg = types.ModuleType("live_baseline_property_pkg")
pkg.__path__ = []
sys.modules["live_baseline_property_pkg"] = pkg


def _install(name, source):
    module = types.ModuleType(name)
    module.__package__ = name.rpartition(".")[0]
    sys.modules[name] = module
    setattr(pkg, name.rsplit(".", 1)[1], module)
    exec(source, module.__dict__)


_install(
    "live_baseline_property_pkg.a",
    """
class Item:
    pass


class A:
    def __init__(self):
        self._value = Item()

    @property
    def value(self) -> "Item":
        return self._value
""",
)

_install(
    "live_baseline_property_pkg.b",
    """
from live_baseline_property_pkg.a import A, Item as AItem


class Item:
    pass


class B(A):
    @A.value.setter
    def value(self, value: "Item") -> None:
        self._value = AItem()
""",
)
