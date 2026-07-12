# pyo3_bindgen 0.6 Release Notes

These notes cover the `0.6` restoration release and its PyO3 and CPython
compatibility.

## Generated API breakage

The 0.6 generated output targets the selected PyO3 `0.29` API shape. Users with
checked-in generated code should expect generated API breakage from older
patterns and regenerate before comparing compile failures.

## Wrapper semantics

Generated wrappers keep ownership, borrowing, and fallible conversion
behavior explicit in call-site signatures, return wrappers, and generated
error propagation.

## Enum mirror behavior

Enum classes remain first-class output when Python inspection can describe them
reliably. Mirror output preserves usable Rust naming and documents
where Python runtime details force a fallback.

## Generated names

Rust names are now planned consistently across definitions, references, preludes,
generated helpers, imports, and validation. Python functions or methods that collide
with generated support receive deterministic `py_...` aliases instead of disappearing;
irreconcilable type/value namespace collisions fail generation with a diagnostic.

## Type lowering

Dictionary lowering now tracks dynamic `PyAny` content semantically, so local types whose
names merely contain `PyAny` remain typed. Local generated types take precedence over
optional external adapters; the NumPy adapter matches `numpy.ndarray` explicitly.

## Report format

CLI reports are part of the public release surface. The report format
keeps enough detail to explain generated modules, skipped symbols, fallback
paths, and PyO3 compatibility decisions.

## Known fallbacks

Known fallbacks include unsupported dynamic Python shapes, ambiguous signatures,
runtime-only objects without inspectable metadata, and symbols that cannot be
represented safely in Rust. They are reported rather than silently
invented.

## Gymnasium dogfood

Gymnasium dogfood is compatibility evidence for a real Python package surface,
not a product-specific policy. `pyo3_bindgen` remains generic and does not
inherit Gymnasium-specific Python compatibility policy.

