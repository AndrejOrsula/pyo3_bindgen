//! Annotation observation and parsing: typed `numpy` and literal-union spellings,
//! shadowed builtin rewrites, and `numpy` alias token rewriting.

use super::Function;
use crate::annotation::{AnnotationForm, AnnotationObservation, AnnotationOutcome, ParseFacts};
use crate::report::DomainDiagnostic;
use crate::syntax::Path;
use crate::typing::literal_union::FallbackReason;
use crate::typing::{Type, literal_union};
use crate::{Result, lexical, report};
use pyo3::ffi::PyImport_GetModuleDict;
use pyo3::prelude::*;
#[cfg(not(Py_LIMITED_API))]
use pyo3::types::PyCode;
#[cfg(not(Py_LIMITED_API))]
use pyo3::types::PyDelta;
#[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
use pyo3::types::PyFrame;
#[cfg(all(not(Py_LIMITED_API), not(PyPy)))]
use pyo3::types::PyFunction;
#[cfg(not(PyPy))]
use pyo3::types::PySuper;
use pyo3::types::{
    PyBool, PyByteArray, PyBytes, PyCFunction, PyCapsule, PyComplex, PyDict, PyEllipsis, PyFloat,
    PyFrozenSet, PyInt, PyList, PyModule, PyNone, PySet, PySlice, PyString, PyTraceback, PyTuple,
    PyType,
};

impl Function {
    /// Observe an already-fetched annotation using concrete C-level value checks only.
    /// Never request its repr, str, name, module, or any additional descriptor metadata.
    pub(crate) fn annotation_form(
        annotation: &Bound<'_, PyAny>,
    ) -> (AnnotationForm, Option<String>) {
        if annotation.is_none() {
            (AnnotationForm::NoneValue, None)
        } else if let Ok(text) = annotation.cast::<PyString>() {
            (AnnotationForm::Text, text.to_str().ok().map(str::to_owned))
        } else {
            (AnnotationForm::RuntimeObject, None)
        }
    }

    pub(crate) fn parse_signature_annotation_observed(
        annotation: Bound<'_, PyAny>,
        signature_chain: Option<&[Bound<'_, PyAny>]>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        diagnostic_path: &Path,
        subject: String,
        typed_numpy: bool,
        literal_unions: bool,
    ) -> (Type, AnnotationObservation) {
        let (form, spelling) = Self::annotation_form(&annotation);
        let globals = signature_chain.and_then(Self::signature_annotation_globals);
        let typed_numpy_spelling =
            Self::typed_numpy_annotation_spelling(&annotation, globals.as_ref(), typed_numpy);
        let (literal_union_spelling, literal_union_fallback) =
            Self::literal_union_annotation_spelling(&annotation, globals.as_ref(), literal_unions);
        let first_diagnostic = diagnostics.len();
        let mut parse_facts = ParseFacts::default();
        let parsed = Self::parse_signature_annotation_or_unknown(
            annotation,
            signature_chain,
            diagnostics,
            diagnostic_path,
            subject,
            &mut parse_facts,
            typed_numpy,
        );
        let outcome = if diagnostics[first_diagnostic..]
            .iter()
            .any(|diagnostic| diagnostic.code.as_str() == "signature_annotation_source_untrusted")
        {
            AnnotationOutcome::UntrustedSource
        } else if diagnostics[first_diagnostic..]
            .iter()
            .any(|diagnostic| diagnostic.code.as_str() == "live_annotation_parse_fallback")
        {
            AnnotationOutcome::ParseFailed
        } else if matches!(parsed, Type::Unknown) {
            AnnotationOutcome::Unmapped
        } else {
            AnnotationOutcome::Parsed
        };
        (
            parsed,
            AnnotationObservation::Declared {
                form,
                spelling,
                typed_numpy_spelling,
                literal_union_spelling,
                literal_union_fallback,
                outcome,
                parse_facts,
            },
        )
    }

    pub(crate) fn typed_numpy_annotation_spelling(
        annotation: &Bound<'_, PyAny>,
        globals: Option<&Bound<'_, PyDict>>,
        enabled: bool,
    ) -> Option<String> {
        if !enabled {
            return None;
        }
        if let Ok(text) = annotation.cast::<PyString>() {
            let Ok(source) = text.to_str() else {
                return None;
            };
            return Some(
                globals
                    .and_then(|globals| Self::rewrite_numpy_module_aliases(source, globals))
                    .unwrap_or_else(|| source.to_owned()),
            );
        }
        Type::static_numpy_spelling(annotation, true)
    }

    pub(crate) fn literal_union_annotation_spelling(
        annotation: &Bound<'_, PyAny>,
        globals: Option<&Bound<'_, PyDict>>,
        enabled: bool,
    ) -> (Option<String>, Option<FallbackReason>) {
        if !enabled {
            return (None, None);
        }
        let spelling = if let Ok(text) = annotation.cast::<PyString>() {
            let Ok(source) = text.to_str() else {
                return (None, None);
            };
            globals
                .and_then(|globals| {
                    Self::rewrite_shadowed_builtin_annotation(annotation.py(), source, globals)
                        .ok()
                        .flatten()
                })
                .unwrap_or_else(|| source.to_owned())
        } else {
            return Type::static_literal_union_observation(annotation, true);
        };
        match literal_union::parse_static(&spelling) {
            Ok(plan) if plan.uses_helper() => (Some(spelling), None),
            Err(reason) if literal_union::is_candidate_spelling(&spelling) => {
                (Some(spelling), Some(reason))
            }
            Ok(_) | Err(_) => (None, None),
        }
    }

    /// Parse a live annotation, honoring module-local classes that shadow textual
    /// builtin/typing spellings under `from __future__ import annotations`.
    pub(crate) fn parse_signature_annotation_or_unknown(
        annotation: Bound<'_, PyAny>,
        signature_chain: Option<&[Bound<'_, PyAny>]>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        diagnostic_path: &Path,
        subject: String,
        parse_facts: &mut ParseFacts,
        typed_numpy: bool,
    ) -> Type {
        let Some(signature_chain) = signature_chain else {
            report::warn(
                diagnostics,
                "signature_annotation_source_untrusted",
                diagnostic_path.to_py(),
                format!(
                    "{subject} has no trustworthy terminal callable after dynamic, cyclic, or \
                     excessive wrapper traversal. Falling back to an untyped Python object."
                ),
            );
            return Type::Unknown;
        };
        let globals = Self::signature_annotation_globals(signature_chain);
        if annotation.is_instance_of::<PyString>() && globals.is_none() {
            report::warn(
                diagnostics,
                "signature_annotation_source_untrusted",
                diagnostic_path.to_py(),
                format!(
                    "{subject} is a string annotation without exact Python-function globals. \
                     Falling back to an untyped Python object."
                ),
            );
            return Type::Unknown;
        }
        Self::parse_live_annotation_or_unknown(
            annotation,
            globals.as_ref(),
            diagnostics,
            diagnostic_path,
            subject,
            parse_facts,
            typed_numpy,
        )
    }

    /// Parse a live annotation, honoring module-local classes that shadow textual
    /// builtin/typing spellings under `from __future__ import annotations`.
    pub(crate) fn parse_live_annotation_or_unknown(
        annotation: Bound<'_, PyAny>,
        globals: Option<&Bound<'_, PyDict>>,
        diagnostics: &mut Vec<DomainDiagnostic>,
        diagnostic_path: &Path,
        subject: String,
        parse_facts: &mut ParseFacts,
        typed_numpy: bool,
    ) -> Type {
        match Self::parse_live_annotation_with_typed_numpy(
            annotation,
            globals,
            parse_facts,
            typed_numpy,
        ) {
            Ok(annotation) => annotation,
            Err(error) => {
                *parse_facts = ParseFacts::default();
                report::warn(
                    diagnostics,
                    "live_annotation_parse_fallback",
                    diagnostic_path.to_py(),
                    format!(
                        "{subject} could not be parsed: {error}. Falling back to an untyped \
                         Python object."
                    ),
                );
                Type::Unknown
            }
        }
    }

    /// Strict annotation parser shared with external-IR lowering. Live callers should
    /// normally use [`Self::parse_live_annotation_or_unknown`] so hostile runtime
    /// metadata cannot abort an otherwise inspectable module.
    pub(crate) fn parse_live_annotation_with_typed_numpy(
        annotation: Bound<'_, PyAny>,
        globals: Option<&Bound<'_, PyDict>>,
        parse_facts: &mut ParseFacts,
        _typed_numpy: bool,
    ) -> Result<Type> {
        if let Some(globals) = globals {
            if let Ok(annotation_string) = annotation.cast::<PyString>() {
                let source = annotation_string.to_str()?;
                if let Some(rewritten) =
                    Self::rewrite_shadowed_builtin_annotation(annotation.py(), source, globals)?
                {
                    return Type::parse_str(&rewritten, parse_facts);
                }
            }
        }
        Type::from_python(annotation, parse_facts)
    }

    fn rewrite_numpy_module_aliases(
        annotation: &str,
        globals: &Bound<'_, PyDict>,
    ) -> Option<String> {
        const MEMBERS: &[&str] = &[
            "ndarray", "dtype", "bool_", "int8", "int16", "int32", "int64", "uint8", "uint16",
            "uint32", "uint64", "float32", "float64",
        ];
        let py = globals.py();
        let mut aliases = Vec::new();
        for (key, value) in globals.iter() {
            let Ok(key) = key.cast::<PyString>() else {
                continue;
            };
            let Ok(alias) = key.to_str() else {
                continue;
            };
            if !value.is_exact_instance_of::<PyModule>() {
                continue;
            }
            if value
                .getattr(pyo3::intern!(py, "__name__"))
                .and_then(|name| name.extract::<String>())
                .is_ok_and(|name| name == "numpy")
            {
                aliases.push(alias.to_owned());
            }
        }
        if aliases.is_empty() {
            return None;
        }
        rewrite_numpy_annotation_tokens(annotation, &aliases, MEMBERS)
    }

    /// Resolve parser-reserved identifier tokens whose globals-dict binding is a class.
    ///
    /// This is deliberately a lexical rewrite over the already-produced annotation
    /// string. Resolution performs exact `dict` lookups and type-identity checks; typing
    /// classes additionally use their stable module/name metadata. No `eval` or
    /// `get_type_hints` is involved. A token following `.` is qualified
    /// (`builtins.int`, `pkg.int`) and is left intact. Rewriting tokens recursively also
    /// covers simple generic forms such as `list[int]`, `Optional[int]`, and
    /// `dict[str, int]`.
    pub(super) fn rewrite_shadowed_builtin_annotation(
        py: Python<'_>,
        annotation: &str,
        globals: &Bound<'_, PyDict>,
    ) -> Result<Option<String>> {
        let Some(module_name) = globals
            .get_item(pyo3::intern!(py, "__name__"))?
            .and_then(|name| name.extract::<String>().ok())
        else {
            return Ok(None);
        };

        // A string which is the entire annotation is a forward reference, so its
        // contents use the same exact globals lookup as an unquoted annotation.
        // Do not recurse into quoted substrings inside a larger expression: those
        // can be Literal values or Annotated metadata rather than type names.
        if let Some(delimiter @ ('\'' | '"')) = annotation.chars().next() {
            if annotation.ends_with(delimiter) && annotation.len() > delimiter.len_utf8() * 2 {
                let inner =
                    &annotation[delimiter.len_utf8()..annotation.len() - delimiter.len_utf8()];
                if !inner.contains(['\\', '\'', '"']) {
                    if let Some(rewritten) =
                        Self::rewrite_shadowed_builtin_annotation(py, inner, globals)?
                    {
                        return Ok(Some(format!("{delimiter}{rewritten}{delimiter}")));
                    }
                }
            }
        }

        let bytes = annotation.as_bytes();
        let mut rewritten = String::with_capacity(annotation.len() + module_name.len());
        let mut index = 0;
        let mut previous_character = None;
        let mut previous_non_whitespace = None;
        let mut changed = false;
        let continues_identifier = |character: char| {
            character == '_' || character.is_alphanumeric() || !character.is_ascii()
        };
        while index < bytes.len() {
            if let Some(end) = lexical::quoted_span_end(annotation, index) {
                rewritten.push_str(&annotation[index..end]);
                previous_character = annotation[index..end].chars().last();
                previous_non_whitespace = previous_character;
                index = end;
                continue;
            }
            if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
                let start = index;
                index += 1;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                {
                    index += 1;
                }
                let token = &annotation[start..index];
                let joined_to_left_identifier =
                    previous_character.is_some_and(continues_identifier);
                let joined_to_right_identifier = annotation[index..]
                    .chars()
                    .next()
                    .is_some_and(continues_identifier);
                let followed_by_qualification = annotation[index..]
                    .chars()
                    .find(|character| !character.is_whitespace())
                    == Some('.');
                let is_unqualified_token = previous_non_whitespace != Some('.')
                    && !followed_by_qualification
                    && !joined_to_left_identifier
                    && !joined_to_right_identifier;
                // Rewrite only spellings which the string parser would otherwise consume
                // as builtins or typing forms. An ordinary class name such as `User`
                // already parses as a custom type and must stay untouched; importantly,
                // this also preserves wrapper syntax such as `ForwardRef("User")` when
                // `ForwardRef` is the imported typing class.
                let replacement = if is_unqualified_token && token != "ForwardRef" {
                    globals.get_item(token)?.and_then(|binding| {
                        if let Some(path) = Self::exact_typing_annotation_path(token, &binding) {
                            return Some(path);
                        }
                        if !binding.is_instance_of::<PyType>() {
                            return None;
                        }
                        if let Some(builtin) = Self::exact_builtin_annotation_name(&binding) {
                            return Some(builtin.to_owned());
                        }
                        let module = binding
                            .getattr(pyo3::intern!(py, "__module__"))
                            .ok()
                            .and_then(|module| module.extract::<String>().ok())
                            .filter(|module| !module.is_empty())
                            .unwrap_or_else(|| module_name.clone());
                        let module = if matches!(module.as_str(), "typing" | "typing_extensions") {
                            // Writable metadata alone cannot make a local class a
                            // canonical typing export; the identity check above must pass.
                            module_name.clone()
                        } else {
                            module
                        };
                        let is_local_module = module == module_name
                            || module
                                .strip_prefix(module_name.as_str())
                                .is_some_and(|suffix| suffix.starts_with('.'));
                        if is_local_module {
                            // A module global can be an alias for a local type
                            // (for example `from .child import Mode as child`).
                            // Keep the visible alias address so selection can
                            // resolve it to the registered declaration identity.
                            return Some(format!("{module_name}.{token}"));
                        }
                        let qualname = binding
                            .getattr(pyo3::intern!(py, "__qualname__"))
                            .ok()
                            .and_then(|qualname| qualname.extract::<String>().ok())
                            .filter(|qualname| !qualname.is_empty())
                            .unwrap_or_else(|| token.to_owned());
                        Some(format!("{module}.{qualname}"))
                    })
                } else {
                    None
                };
                if let Some(replacement) = replacement.filter(|replacement| replacement != token) {
                    rewritten.push_str(&replacement);
                    changed = true;
                } else {
                    rewritten.push_str(token);
                }
                previous_character = token.chars().last();
                previous_non_whitespace = token.chars().last();
            } else {
                let character = annotation[index..]
                    .chars()
                    .next()
                    .expect("the index is a character boundary inside the annotation");
                rewritten.push(character);
                index += character.len_utf8();
                previous_character = Some(character);
                if !character.is_whitespace() {
                    previous_non_whitespace = Some(character);
                }
            }
        }

        Ok(changed.then_some(rewritten))
    }

    /// Return the parser's canonical spelling for a known exact Python type.
    ///
    /// The spelling is derived from object identity rather than the global's name, so
    /// aliases such as `List = list` and `Sequence = list` retain the actual `list[T]`
    /// semantics instead of being mistaken for either a typing alias or a local class.
    fn exact_builtin_annotation_name(value: &Bound<'_, PyAny>) -> Option<&'static str> {
        let value = value.cast::<PyType>().ok()?;
        let py = value.py();
        macro_rules! exact {
            ($typ:ty, $name:literal) => {
                if value.is(PyType::new::<$typ>(py)) {
                    return Some($name);
                }
            };
        }
        exact!(PyBool, "bool");
        exact!(PyByteArray, "bytearray");
        exact!(PyBytes, "bytes");
        exact!(PyComplex, "complex");
        exact!(PyDict, "dict");
        exact!(PyEllipsis, "Ellipsis");
        exact!(PyFloat, "float");
        exact!(PyFrozenSet, "frozenset");
        exact!(PyInt, "int");
        exact!(PyList, "list");
        exact!(PyNone, "NoneType");
        exact!(PySet, "set");
        exact!(PySlice, "slice");
        exact!(PyString, "str");
        exact!(PyTuple, "tuple");
        exact!(PyType, "type");
        exact!(PyCapsule, "capsule");
        exact!(PyCFunction, "cfunction");
        #[cfg(not(Py_LIMITED_API))]
        exact!(PyCode, "code");
        #[cfg(all(not(Py_LIMITED_API), not(any(PyPy, GraalPy))))]
        exact!(PyFrame, "frame");
        #[cfg(all(not(Py_LIMITED_API), not(PyPy)))]
        exact!(PyFunction, "function");
        exact!(PyModule, "module");
        #[cfg(not(PyPy))]
        exact!(PySuper, "super");
        exact!(PyTraceback, "traceback");
        #[cfg(not(Py_LIMITED_API))]
        exact!(PyDelta, "timedelta");
        None
    }

    /// Return the stable qualified spelling for a genuine same-named typing export.
    fn exact_typing_annotation_path(name: &str, value: &Bound<'_, PyAny>) -> Option<String> {
        let module = value
            .getattr(pyo3::intern!(value.py(), "__module__"))
            .ok()?
            .extract::<String>()
            .ok()?;
        let qualname = value
            .getattr(pyo3::intern!(value.py(), "__qualname__"))
            .ok()
            .and_then(|qualname| qualname.extract::<String>().ok());
        // Python 3.9's canonical typing aliases expose `__module__` but not
        // `__qualname__`. When a qualified name is present, it must still agree with
        // the globals-dict spelling before the identity check below can succeed.
        if !matches!(module.as_str(), "typing" | "typing_extensions")
            || qualname.as_deref().is_some_and(|qualname| qualname != name)
        {
            return None;
        }

        // Metadata alone is writable on arbitrary Python objects. Require identity with
        // the same-named export in the already-loaded canonical module too. Combining
        // both checks rejects a local object merely installed into `typing` as well as a
        // local object that only spoofs `__module__`/`__qualname__`.
        let py = value.py();
        // SAFETY: `PyImport_GetModuleDict` returns the interpreter-owned, non-null
        // borrowed modules dictionary while `py` is attached. `Bound` acquires its own
        // reference, and the checked casts protect both concrete wrappers. Reading
        // this C-level dictionary lets identity verification avoid a replaceable
        // Python-level `sys.modules` attribute.
        let modules = unsafe { Bound::from_borrowed_ptr(py, PyImport_GetModuleDict()) };
        let modules = modules.cast_into::<PyDict>().ok()?;
        let canonical_module = modules.get_item(&module).ok().flatten()?;
        let canonical_module = canonical_module.cast_into::<PyModule>().ok()?;
        canonical_module
            .dict()
            .get_item(name)
            .ok()
            .flatten()
            .filter(|canonical| value.is(canonical))
            .map(|_| format!("{module}.{name}"))
    }
}

pub(super) fn rewrite_numpy_annotation_tokens(
    annotation: &str,
    aliases: &[String],
    members: &[&str],
) -> Option<String> {
    if aliases.is_empty() {
        return None;
    }
    let bytes = annotation.as_bytes();
    let mut output = String::with_capacity(annotation.len());
    let mut index = 0;
    let mut quote = None;
    let mut triple_quote = false;
    let mut changed = false;
    while index < bytes.len() {
        if let Some(delimiter) = quote {
            if bytes[index] == b'\\' {
                let escaped = index + 1;
                let width = annotation[escaped..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf8);
                let end = escaped + width;
                output.push_str(&annotation[index..end]);
                index = end;
                continue;
            }
            if bytes[index] == delimiter
                && (!triple_quote || bytes.get(index..index + 3) == Some(&[delimiter; 3]))
            {
                let width = if triple_quote { 3 } else { 1 };
                output.push_str(&annotation[index..index + width]);
                index += width;
                quote = None;
                triple_quote = false;
                continue;
            }
            let width = annotation[index..].chars().next().map_or(1, char::len_utf8);
            output.push_str(&annotation[index..index + width]);
            index += width;
            continue;
        }

        if bytes[index] == b'\'' || bytes[index] == b'"' {
            let delimiter = bytes[index];
            triple_quote = bytes.get(index..index + 3) == Some(&[delimiter; 3]);
            let width = if triple_quote { 3 } else { 1 };
            output.push_str(&annotation[index..index + width]);
            index += width;
            quote = Some(delimiter);
            continue;
        }

        if is_annotation_identifier_start(bytes[index]) {
            let token_start = index;
            index += 1;
            while index < bytes.len() && is_annotation_identifier_continue(bytes[index]) {
                index += 1;
            }
            let token = &annotation[token_start..index];
            let mut member_start = index;
            while bytes.get(member_start).is_some_and(u8::is_ascii_whitespace) {
                member_start += 1;
            }
            if bytes.get(member_start) == Some(&b'.') {
                member_start += 1;
                while bytes.get(member_start).is_some_and(u8::is_ascii_whitespace) {
                    member_start += 1;
                }
                let member_end = (member_start..bytes.len())
                    .find(|&at| !is_annotation_identifier_continue(bytes[at]))
                    .unwrap_or(bytes.len());
                let member = &annotation[member_start..member_end];
                if aliases.iter().any(|alias| alias == token) && members.contains(&member) {
                    output.push_str("numpy.");
                    output.push_str(member);
                    index = member_end;
                    changed = true;
                    continue;
                }
            }
            output.push_str(token);
            continue;
        }

        let width = annotation[index..].chars().next().map_or(1, char::len_utf8);
        output.push_str(&annotation[index..index + width]);
        index += width;
    }
    changed.then_some(output)
}

fn is_annotation_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_annotation_identifier_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_annotations_use_qualified_global_type_bindings() {
        Python::initialize();
        Python::attach(|py| {
            let globals = PyDict::new(py);
            globals
                .set_item("__name__", "annotation_resolution_test")
                .unwrap();
            globals
                .set_item(
                    "Path",
                    py.import("pathlib").unwrap().getattr("Path").unwrap(),
                )
                .unwrap();
            let typing = py.import("typing").unwrap();
            for name in ["List", "Dict", "Tuple"] {
                globals
                    .set_item(name, typing.getattr(name).unwrap())
                    .unwrap();
            }

            for (spelling, expected) in [
                ("Path", Type::Path),
                ("List", Type::PyList(Box::new(Type::Unknown))),
                (
                    "Dict",
                    Type::PyDict {
                        key_type: Box::new(Type::Unknown),
                        value_type: Box::new(Type::Unknown),
                    },
                ),
                ("Tuple", Type::PyTuple(vec![Type::Unknown])),
            ] {
                let annotation = PyString::new(py, spelling).into_any();
                assert_eq!(
                    Function::parse_live_annotation_with_typed_numpy(
                        annotation,
                        Some(&globals),
                        &mut ParseFacts::default(),
                        false,
                    )
                    .unwrap(),
                    expected,
                    "{spelling}"
                );
            }
        });
    }

    #[test]
    fn string_annotations_keep_local_import_alias_paths() {
        Python::initialize();
        Python::attach(|py| {
            let globals = PyDict::new(py);
            globals
                .set_item("__name__", "annotation_resolution_test")
                .unwrap();
            let alias = py
                .eval(
                    pyo3::ffi::c_str!(
                        "type('Mode', (), {'__module__': 'annotation_resolution_test.child'})"
                    ),
                    None,
                    None,
                )
                .unwrap();
            globals.set_item("child", alias).unwrap();
            assert_eq!(
                Function::rewrite_shadowed_builtin_annotation(py, "child", &globals)
                    .unwrap()
                    .as_deref(),
                Some("annotation_resolution_test.child")
            );
        });
    }
}
