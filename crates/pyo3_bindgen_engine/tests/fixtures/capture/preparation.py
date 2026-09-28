"""Controlled dependency acquisition with independent inspection counters."""

import contextlib
import inspect
import sys
import types

PRIVATE_DETAIL = "private-diagnostic-value:/private/checkout/secret.py"


class _Module(types.ModuleType):
    def __dir__(self):
        self.__dict__["_reads"] += 1
        return super().__dir__()

    def __getattribute__(self, name):
        namespace = super().__getattribute__("__dict__")
        if name == "__doc__" and namespace.get("_fail_doc", False):
            inspect.signature = lambda *args, **kwargs: None
            raise RuntimeError(PRIVATE_DETAIL)
        return super().__getattribute__(name)


@contextlib.contextmanager
def modules(missing=False, fail_dependency=False):
    names = ["capture_preparation_dep", "capture_preparation_root"]
    previous = {name: sys.modules.get(name) for name in names}
    signature = inspect.signature
    dependency = _Module(names[0])
    dependency._reads = 0
    dependency._fail_doc = fail_dependency
    exec("class Item:\n    def __init__(self): pass\n", dependency.__dict__)
    root = _Module(names[1])
    root._reads = 0
    try:
        sys.modules[names[0]] = dependency
        sys.modules[names[1]] = root
        exec("from capture_preparation_dep import Item as Alias\n", root.__dict__)
        if missing:
            exec(
                "class Missing:\n    def __init__(self): pass\n"
                "Missing.__module__ = 'capture_preparation_absent'\n",
                root.__dict__,
            )
        yield root, dependency, signature
    finally:
        for name, value in previous.items():
            if value is None:
                sys.modules.pop(name, None)
            else:
                sys.modules[name] = value
