import inspect as _inspect

def gen(type: int = 2, p_type: int = 3) -> int:
    return type * 10 + p_type

def gen_builder() -> int:
    return 101

class genCall:
    pass

class Carrier:
    def value(self, type: int = 4) -> int:
        return type
    def value_builder(self) -> int:
        return 99

class Carrier_valueCall:
    pass

def unicode_values(**kwargs) -> int:
    return kwargs.get("e\u0301", 1) * 10 + kwargs.get("\u00e9", 2)

unicode_values.__signature__ = _inspect.Signature([
    _inspect.Parameter("e\u0301", _inspect.Parameter.KEYWORD_ONLY, annotation=int, default=1),
    _inspect.Parameter("\u00e9", _inspect.Parameter.KEYWORD_ONLY, annotation=int, default=2),
], return_annotation=int)
