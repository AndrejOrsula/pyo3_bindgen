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

Imported-module `input_hash` values now use a deterministic JSON
fingerprint over the ordered inspected module tree. This intentionally changes
existing imported-module hashes once; regenerate checked-in provenance and drift
baselines. Embedded-source hashes and external-IR hashes keep their existing
semantics: raw source bytes for embedded modules and deterministic serialized
parsed-IR bytes for external schemas.

## Generated artifacts

Build-script and CLI output now share canonical Rust formatting, content hashing,
drift checks, and atomic replacement. `Codegen::build` creates missing parent
directories, preserves existing file permissions and Windows ACLs, and rejects
final symlink destinations instead of writing token-stream text directly. New
Unix artifacts are published with private `0600` permissions; pre-create the
destination when another mode is required. `Codegen::build_with_report` returns
the generation report with one `file` output whose path, hash, and byte count
describe the exact canonical bytes written; generation-only reports continue to
describe their unformatted `token_stream` output. Failed CLI policies and checks
leave `outputs` empty rather than claiming delivery. Output paths are explicitly
human-readable display strings and may be lossy for non-Unicode OS paths.

## Live-source boundaries

Live module paths may be registered only once per `Codegen`; duplicate embedded
sources are rejected before the second source executes. Invalid C-string inputs
and Python introspection/import failures now return errors instead of panicking.
Discovered submodules are sorted and merged members retain first-seen order so
live generation does not depend on hash-table iteration order. Requested Python
import aliases keep their resolved `__name__`, while embedded sources must retain
their registered identity. Live introspection calls coordinate Python's
process-global output streams; cross-thread contention is bounded and returns an
error instead of risking redirected output or a cyclic deadlock.
Live enum values retain Python representations for stable built-in scalars and
recursively normalize tuples and frozen sets. Other objects use a deterministic
`<module.qualified_type instance>` placeholder, and aliases reuse their canonical
member's representation. External-IR `value_repr` strings remain caller-controlled.
Opaque live annotation objects now lower to the untyped fallback instead of using
address-bearing display text; Python types, strings, `typing`, and PEP 585/604
annotations keep their dedicated structural lowering.

## Known fallbacks

Known fallbacks include unsupported dynamic Python shapes, ambiguous signatures,
runtime-only objects without inspectable metadata, and symbols that cannot be
represented safely in Rust. They are reported rather than silently
invented.

## Gymnasium dogfood

Gymnasium dogfood is compatibility evidence for a real Python package surface,
not a product-specific policy. `pyo3_bindgen` remains generic and does not
inherit Gymnasium-specific Python compatibility policy.

