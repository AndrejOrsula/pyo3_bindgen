import sys as _sys
import types as _types

_sources = {
    "builder_left": '''
class Token:
    def __init__(self, value: int = 10): self.value = value
class Left:
    def select(self, token: Token, value: int = 1) -> Token:
        return Token(token.value + value)
    def unique(self, value: int = 4) -> int: return value
''',
    "builder_right": '''
from builder_left import Token
class Right:
    def select(self, token: Token, value: int = 9) -> Token:
        return Token(token.value * value)
''',
    "builder_child": '''
from builder_left import Left, Token
from builder_right import Right
class Diamond(Left, Right): pass
class Override(Left, Right):
    def select(self, token: Token, value: int = 3) -> Token:
        return Token(token.value - value)
class Collision(Left):
    def select_builder(self, value: int = 6) -> int: return value
''',
}
# Ensure the live adaptive candidate retains the trait hierarchy, so runtime
# assertions exercise both live and IR inherited builder emission.
_sources["builder_left"] += "".join(
    f"    def padding_{index}(self, value: int = 1) -> int: return value\n"
    for index in range(40)
)
for _name, _source in _sources.items():
    _module = _types.ModuleType(_name)
    _sys.modules[_name] = _module
    exec(_source, _module.__dict__)
