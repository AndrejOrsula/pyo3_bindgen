import sys

if sys.platform == "win32":
    from .windows import Item as Selected
else:
    from .linux import Item as Selected


def selected(value: Selected) -> Selected: ...
