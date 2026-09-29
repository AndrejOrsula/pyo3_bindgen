import sys
import types

pkg = types.ModuleType("pkg")
pkg.__path__ = []
sys.modules["pkg"] = pkg


def install(name, source):
    module = types.ModuleType(name)
    sys.modules[name] = module
    setattr(pkg, name.rsplit(".", 1)[1], module)
    exec(source, module.__dict__)


install("pkg.a", """
class Item:
    pass

class A:
    def foo(self, value: Item) -> Item:
        assert type(value) is Item
        return value
""")

install("pkg.b", """
from pkg.a import A

class Item:
    pass

class B(A):
    def bar(self, value: Item) -> Item:
        assert type(value) is Item
        return value

class C:
    def foo(self, value: Item) -> Item:
        assert type(value) is Item
        return value

class D(B, C):
    pass
""")

install("pkg.exports", """
from pkg.a import Item as PublicItem
import pkg.a as public

def echo(value: PublicItem) -> PublicItem:
    assert type(value) is PublicItem
    return value

def via_module(value: public.Item) -> public.Item:
    assert type(value) is public.Item
    return value
""")
