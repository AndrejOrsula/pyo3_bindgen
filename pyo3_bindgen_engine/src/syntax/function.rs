use super::{Forwarder, FunctionImplementation, Ident, ImportMode, Path, TraitMethod};
use crate::{report::GenerationDiagnostic, typing::Type, Config, Result};
use itertools::Itertools;
use proc_macro2::TokenStream;
use pyo3::{prelude::*, types::IntoPyDict};
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub struct Function {
    pub name: Path,
    pub typ: FunctionType,
    parameters: Vec<Parameter>,
    return_annotation: Type,
    docstring: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub enum FunctionType {
    Function,
    Method { class_path: Path, typ: MethodType },
    Closure,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize)]
pub enum MethodType {
    InstanceMethod,
    ClassMethod,
    StaticMethod,
    Constructor,
    Callable,
    Unknown,
}

/// The safe suffix for a parameter's `p_`-prefixed local Rust binding: the
/// parameter's Rust-side spelling (`Ident::as_rs`) with any `r#` keyword-escape
/// prefix stripped. Always derived from `as_rs()`, never `as_py()`, so a
/// diverging Python-name override (see `Ident::with_rs_override`, used for a
/// keyword-only parameter literally named `_`) cannot leak into -- or break the
/// collision-avoidance uniqueness of -- the generated local variable name.
fn param_binding_suffix(name: &Ident) -> &str {
    name.as_rs().strip_prefix("r#").unwrap_or(name.as_rs())
}

impl Function {
    /// Rough byte size this method contributes when re-emitted as a trait method under the
    /// flat model: a fixed base for the signature and body plus its docstring, which
    /// dominates the variance (a documented method is many times larger than a trivial
    /// one). The deduplication cost model sums this over the members a subclass would
    /// otherwise re-declare, so a hierarchy of heavily-documented methods correctly reads
    /// as a large saving while a handful of trivial accessors does not.
    pub(crate) fn estimated_flat_size(&self, cfg: &Config) -> i64 {
        // A method emits nothing under the flat model when class-method generation is
        // disabled, so deduplicating it saves nothing.
        if !cfg.generate_functions {
            return 0;
        }
        const BASE: i64 = 200;
        // Each parameter widens the signature and adds body preprocessing (tuple/dict
        // packing) -- material for wide APIs like `argparse`'s `add_argument`.
        const PER_PARAM: i64 = 90;
        BASE + PER_PARAM * self.parameters.len() as i64
            + crate::utils::text::emitted_docstring_len(cfg, self.docstring.as_deref())
    }

    pub fn parse(
        _cfg: &Config,
        function: &pyo3::Bound<pyo3::types::PyAny>,
        name: Path,
        mut typ: FunctionType,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) -> Result<Self> {
        let py = function.py();

        // Extract the docstring of the function
        let docstring = {
            let docstring = function.getattr(pyo3::intern!(py, "__doc__"))?.to_string();
            if docstring.is_empty() || docstring == "None" {
                None
            } else {
                Some(docstring)
            }
        };

        // Extract the signature of the function
        if let Ok(function_signature) = py
            .import(pyo3::intern!(py, "inspect"))?
            .call_method1(pyo3::intern!(py, "signature"), (function,))
        {
            // Extract the parameters of the function
            let mut parameters = function_signature
                .getattr(pyo3::intern!(py, "parameters"))?
                .call_method0(pyo3::intern!(py, "values"))?
                .try_iter()?
                .map(|param| {
                    let param = param?;

                    // The parameter name is taken verbatim, with no normalization and no
                    // duplicate check, because `inspect` is only NEARLY a guarantee of
                    // both: a source-defined parameter is NFKC by construction (CPython
                    // normalizes identifiers at compile time, PEP 3131), so two source
                    // parameters can never differ by normalization alone -- but a
                    // hand-assigned `__signature__` can carry such a pair, since
                    // `inspect.Parameter` validates its name with `str.isidentifier()`
                    // alone, which does not normalize. The canonical-binding pass at the
                    // end of `finalize_parameters` is the backstop for that case.
                    let name = Ident::try_from_py(
                        &param.getattr(pyo3::intern!(py, "name"))?.to_string(),
                        || format!("function '{name}' has a parameter with an empty name"),
                    )?;
                    let kind = ParameterKind::try_from(
                        param.getattr(pyo3::intern!(py, "kind"))?.extract::<u8>()?,
                    )?;
                    let annotation = match kind {
                        ParameterKind::VarPositional => Type::PyTuple(vec![Type::Unknown]),
                        ParameterKind::VarKeyword => Type::Optional(Box::new(Type::PyDict {
                            key_type: Box::new(Type::Unknown),
                            value_type: Box::new(Type::Unknown),
                        })),
                        _ => {
                            let annotation = param.getattr(pyo3::intern!(py, "annotation"))?;
                            if annotation.is(&param.getattr(pyo3::intern!(py, "empty"))?) {
                                Type::Unknown
                            } else {
                                annotation.try_into()?
                            }
                        }
                    };

                    let has_default = {
                        let default = param.getattr(pyo3::intern!(py, "default"))?;
                        !default.is(&param.getattr(pyo3::intern!(py, "empty"))?)
                    };

                    Result::Ok(Parameter {
                        name,
                        kind,
                        annotation,
                        has_default,
                    })
                })
                .collect::<Result<Vec<_>>>()?;

            // Extract the return annotation of the function
            let return_annotation = {
                let return_annotation =
                    function_signature.getattr(pyo3::intern!(py, "return_annotation"))?;
                if return_annotation.is(&function_signature.getattr(pyo3::intern!(py, "empty"))?) {
                    Type::Unknown
                } else {
                    return_annotation.try_into()?
                }
            };

            // If marked as an unknown method, try to infer the method type
            match &typ {
                FunctionType::Method {
                    class_path,
                    typ: method_typ,
                } if *method_typ == MethodType::Unknown => {
                    // Resolve the owning class, then inspect its raw descriptor without
                    // invoking `__get__`. Importing only the path root gives the module,
                    // not the class, and loses static/class method evidence.
                    let static_fn_obj = class_path
                        .parent()
                        .and_then(|module_path| py.import(module_path.to_py().as_str()).ok())
                        .and_then(|module| module.getattr(class_path.name().as_py()).ok())
                        .and_then(|class| {
                            py.import(pyo3::intern!(py, "inspect"))
                                .ok()?
                                .call_method1(
                                    pyo3::intern!(py, "getattr_static"),
                                    (class, name.name().as_py()),
                                )
                                .ok()
                        });

                    if let Some(static_fn_obj) = static_fn_obj {
                        let is_builtin_classmethod_descriptor = py
                            .import(pyo3::intern!(py, "types"))
                            .and_then(|types| {
                                types.getattr(pyo3::intern!(py, "ClassMethodDescriptorType"))
                            })
                            .and_then(|descriptor_type| static_fn_obj.is_instance(&descriptor_type))
                            .unwrap_or(false);
                        let locals = [("obj", static_fn_obj)].into_py_dict(py)?;
                        let is_python_classmethod = py
                            .eval(
                                pyo3::ffi::c_str!("isinstance(obj, classmethod)"),
                                None,
                                Some(&locals),
                            )?
                            .is_truthy()?;
                        let method_type =
                            if is_python_classmethod || is_builtin_classmethod_descriptor {
                                MethodType::ClassMethod
                            } else if py
                                .eval(
                                    pyo3::ffi::c_str!("isinstance(obj, staticmethod)"),
                                    None,
                                    Some(&locals),
                                )?
                                .is_truthy()?
                            {
                                MethodType::StaticMethod
                            } else {
                                MethodType::InstanceMethod
                            };
                        typ = FunctionType::Method {
                            class_path: class_path.clone(),
                            typ: method_type,
                        };
                    }
                }
                _ => {}
            };

            // Run the shared post-extraction parameter finalize/validate logic
            // (self/cls stripping, '_' filtering, non-first-'self' handling). This is
            // factored so the IR path (`from_ir`) produces byte-identical output.
            Self::finalize_parameters(&mut parameters, &mut typ, &name, diagnostics);

            Ok(Self {
                name,
                typ,
                parameters,
                return_annotation,
                docstring,
            })
        } else {
            Ok(Self {
                name,
                typ,
                parameters: vec![
                    Parameter {
                        name: Ident::from_rs("args"),
                        kind: ParameterKind::VarPositional,
                        annotation: Type::PyTuple(vec![Type::Unknown]),
                        has_default: false,
                    },
                    Parameter {
                        name: Ident::from_rs("kwargs"),
                        kind: ParameterKind::VarKeyword,
                        annotation: Type::Optional(Box::new(Type::PyDict {
                            key_type: Box::new(Type::Unknown),
                            value_type: Box::new(Type::Unknown),
                        })),
                        has_default: false,
                    },
                ],
                return_annotation: Type::Unknown,
                docstring,
            })
        }
    }

    /// Construct a [`Function`] from the generic IR with zero `pyo3` usage.
    ///
    /// `typ` is the already-resolved [`FunctionType`] (the caller knows the owning
    /// class, if any). Parameters are converted purely from strings and then run
    /// through the exact same [`Self::finalize_parameters`] logic as [`Self::parse`],
    /// so the output is byte-identical to the live path for an equivalent signature.
    pub fn from_ir(
        _cfg: &Config,
        ir: &crate::schema::FunctionIr,
        mut typ: FunctionType,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) -> Result<Self> {
        let name = Path::from_py(&ir.name);
        let docstring = ir.docstring.clone();

        // Reject malformed method IR before shared finalization can strip an ordinary
        // argument. Instance methods, constructors, and callables carry one explicit
        // positional `self`/`cls` receiver in IR. Class methods instead mirror Python's
        // bound signature, where the implicit class receiver is already absent.
        if let FunctionType::Method {
            typ: MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable,
            ..
        } = &typ
        {
            match ir.params.first() {
                None => {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Method '{}' binds a receiver but declares no parameters; its leading \
                         'self'/'cls' parameter is missing from the IR",
                        ir.name
                    )));
                }
                Some(receiver) if !matches!(receiver.name.as_str(), "self" | "cls") => {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Method '{}' binds a receiver and requires a leading receiver named \
                         'self' or 'cls', found '{}'",
                        ir.name, receiver.name
                    )));
                }
                Some(receiver)
                    if !matches!(
                        receiver.kind,
                        crate::schema::ParameterKindIr::PositionalOnly
                            | crate::schema::ParameterKindIr::PositionalOrKeyword
                    ) =>
                {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Method '{}' binds a receiver; receiver must be positional-only or \
                         positional-or-keyword, found {:?}",
                        ir.name, receiver.kind
                    )));
                }
                Some(_) => {}
            }
        }
        let mut parameters = ir
            .params
            .iter()
            .map(|param| {
                let kind = ParameterKind::from_ir(param.kind);
                // Variadic parameters carry a kind-fixed synthetic annotation in
                // `Self::parse`; force the same here so the IR path stays byte-identical
                // (an omitted `*args`/`**kwargs` annotation must not fall through to the
                // string parser, which would yield a non-`PyTuple`/`PyDict` type).
                let annotation = match kind {
                    ParameterKind::VarPositional => Type::PyTuple(vec![Type::Unknown]),
                    ParameterKind::VarKeyword => Type::Optional(Box::new(Type::PyDict {
                        key_type: Box::new(Type::Unknown),
                        value_type: Box::new(Type::Unknown),
                    })),
                    _ => Type::from_str(&param.annotation)?,
                };
                Result::Ok(Parameter {
                    name: Ident::from_py(&param.name),
                    kind,
                    annotation,
                    has_default: param.has_default,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        let return_annotation = Type::from_str(&ir.return_type)?;

        // Run the SAME post-extraction parameter finalize/validate logic as `parse` and
        // retain its diagnostics in the owning module's generation report.
        Self::finalize_parameters(&mut parameters, &mut typ, &name, diagnostics);

        Ok(Self {
            name,
            typ,
            parameters,
            return_annotation,
            docstring,
        })
    }

    /// Shared post-extraction parameter finalize/validate logic used by both
    /// [`Self::parse`] (live introspection) and [`Self::from_ir`] (external IR).
    ///
    /// This is pure string/struct logic with zero `pyo3` usage; the live-only
    /// method-type *inference* (which probes Python) stays in [`Self::parse`].
    fn finalize_parameters(
        parameters: &mut Vec<Parameter>,
        typ: &mut FunctionType,
        name: &Path,
        diagnostics: &mut Vec<GenerationDiagnostic>,
    ) {
        // A parameter literally named `_` must be RETAINED, not dropped: dropping
        // it before the receiver strip and positional emission shifts every subsequent
        // parameter's index, breaking positional call arity. Give each a distinct
        // synthetic name (`_arg{N}`) so it occupies its real position while remaining a
        // valid, non-clashing Rust identifier. Renaming (rather than stripping) here also
        // keeps the leading-receiver logic below correct, since the receiver is never a
        // `_` parameter.
        // Names already used by real (non-`_`) parameters, so a synthetic name can
        // never collide with one — e.g. a signature mixing `_` with a real parameter
        // literally named `_arg1` (both would otherwise become `_arg1` → E0415).
        let mut taken: rustc_hash::FxHashSet<String> = parameters
            .iter()
            .filter(|p| p.name.as_rs() != "r#_")
            .map(|p| p.name.as_rs().to_string())
            .collect();
        for (index, param) in parameters.iter_mut().enumerate() {
            if param.name.as_rs() == "r#_" {
                let mut candidate = format!("_arg{index}");
                while !taken.insert(candidate.clone()) {
                    candidate.push('_');
                }
                // Keep the real Python name (`_`) reachable via `as_py()` -- it is the
                // actual keyword Python expects at the call site for a keyword-only
                // parameter -- while only the Rust-side binding identifier becomes the
                // synthetic, collision-free name. `Ident::from_rs` would clobber both
                // spellings with the synthetic name, so a keyword-only `_` parameter
                // would be sent to Python under the wrong keyword (raising
                // `TypeError: unexpected keyword argument`).
                let original_py_name = param.name.as_py().to_owned();
                param.name = Ident::with_rs_override(&original_py_name, &candidate);
            }
        }

        // Infer only genuinely unresolved methods. Explicit static/class methods may
        // legally name their first ordinary parameter `self`; descriptor inspection or
        // external IR already proved their method kind, so the spelling must not
        // override that stronger evidence.
        match &*typ {
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable,
                ..
            } => {}
            FunctionType::Method {
                class_path,
                typ: MethodType::Unknown,
            } => {
                let class_path = class_path.clone();
                match parameters.first().map(|p| p.name.as_rs()) {
                    // A leading `self` receiver -> instance method; the shared
                    // receiver-strip below removes it.
                    Some("r#self") => {
                        *typ = FunctionType::Method {
                            class_path,
                            typ: MethodType::InstanceMethod,
                        };
                    }
                    // A leading class/metaclass receiver -> class method by convention.
                    // `cls` is the ordinary spelling; `mcs`/`mcls`/`metacls` are the
                    // conventional metaclass-method receivers (e.g. stdlib
                    // `enum.EnumMeta`). Unlike a genuine `ClassMethod` (whose bound
                    // signature already omits the implicit class receiver), this one
                    // carries an explicit receiver parameter that must be stripped here.
                    // Classifying it as a static method instead -- the previous behavior
                    // -- would forward the receiver to Python as an ordinary positional
                    // argument, so every call would raise `TypeError` from the duplicated
                    // class receiver.
                    Some("cls" | "mcs" | "mcls" | "metacls") => {
                        parameters.remove(0);
                        *typ = FunctionType::Method {
                            class_path,
                            typ: MethodType::ClassMethod,
                        };
                    }
                    _ => {
                        *typ = FunctionType::Method {
                            class_path,
                            typ: MethodType::StaticMethod,
                        };
                    }
                }
            }
            FunctionType::Method { .. } => {}
            FunctionType::Function | FunctionType::Closure => {
                if parameters.first().map(|p| p.name.as_rs()) == Some("r#self") {
                    if [
                        ParameterKind::PositionalOnly,
                        ParameterKind::PositionalOrKeyword,
                    ]
                    .contains(&parameters[0].kind)
                    {
                        crate::report::warn(
                            diagnostics,
                            "function_self_parameter_renamed",
                            name.to_py(),
                            format!(
                                "Function '{name}' has the first parameter named 'self', but is not marked as a method. The parameter is renamed to '__unknown_self__'."
                            ),
                        );
                        // Route the rename through the same collision-avoiding
                        // allocation as the `_` -> `_arg{N}` branch above. A parameter
                        // literally named `__unknown_self__` alongside this renamed
                        // receiver would otherwise share the binding `p___unknown_self__`
                        // (E0415: identifier bound more than once). `taken` already holds
                        // every other parameter's Rust name; the un-collided common case
                        // keeps the name `__unknown_self__` verbatim.
                        let mut candidate = String::from("__unknown_self__");
                        while !taken.insert(candidate.clone()) {
                            candidate.push('_');
                        }
                        parameters[0].name = Ident::from_rs(&candidate);
                        parameters[0].annotation = Type::Unknown;
                    } else {
                        crate::report::warn(
                            diagnostics,
                            "function_self_parameters_replaced",
                            name.to_py(),
                            format!(
                                "Function '{name}' has the first parameter named 'self', but is not marked as a method. All parameters are replaced with '*args' and '**kwargs'."
                            ),
                        );
                        *parameters = vec![
                            Parameter {
                                name: Ident::from_rs("args"),
                                kind: ParameterKind::VarPositional,
                                annotation: Type::PyTuple(vec![Type::Unknown]),
                                has_default: false,
                            },
                            Parameter {
                                name: Ident::from_rs("kwargs"),
                                kind: ParameterKind::VarKeyword,
                                annotation: Type::Optional(Box::new(Type::PyDict {
                                    key_type: Box::new(Type::Unknown),
                                    value_type: Box::new(Type::Unknown),
                                })),
                                has_default: false,
                            },
                        ];
                    }
                }
            }
        };

        // Hack: Reassign InstanceMethod with no parameter to StaticMethod
        // This should not be necessary as every InstanceMethod should have at least one parameter (self), but it does for certain complex Python modules
        if let FunctionType::Method {
            typ: MethodType::InstanceMethod,
            ..
        } = &*typ
        {
            if parameters.is_empty() {
                crate::report::warn(
                    diagnostics,
                    "method_static_fallback",
                    name.to_py(),
                    format!(
                        "Method '{name}' is marked as an instance method, but has no parameters. Changed to static method.",
                    ),
                );
                *typ = FunctionType::Method {
                    class_path: name.clone(),
                    typ: MethodType::StaticMethod,
                };
            }
        };

        // Skip the first parameter if it's an instance method (or `__init__`/`__call__`)
        if let FunctionType::Method {
            typ: MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable,
            ..
        } = &*typ
        {
            // Guard against malformed IR: a constructor/callable declared with no
            // parameters (the live path always includes the receiver) must not panic on
            // `Vec::remove(0)`.
            if !parameters.is_empty() {
                parameters.remove(0);
            }
        };

        // A remaining `self` is ambiguous only after stripping a receiver. Static and
        // class methods may legally use that spelling for an ordinary argument; their
        // generated Rust argument is prefixed with `p_` and remains valid.
        if matches!(
            &*typ,
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Constructor | MethodType::Callable,
                ..
            }
        ) && parameters
            .iter()
            .any(|param| param.name.as_rs() == "r#self")
        {
            crate::report::warn(
                diagnostics,
                "method_self_parameters_replaced",
                name.to_py(),
                format!(
                    "Method '{name}' has a non-first parameter named 'self'. All parameters are replaced with '*args' and '**kwargs'.",
                ),
            );
            *parameters = vec![
                Parameter {
                    name: Ident::from_rs("args"),
                    kind: ParameterKind::VarPositional,
                    annotation: Type::PyTuple(vec![Type::Unknown]),
                    has_default: false,
                },
                Parameter {
                    name: Ident::from_rs("kwargs"),
                    kind: ParameterKind::VarKeyword,
                    annotation: Type::Optional(Box::new(Type::PyDict {
                        key_type: Box::new(Type::Unknown),
                        value_type: Box::new(Type::Unknown),
                    })),
                    has_default: false,
                },
            ];
        }

        // Final pass, deliberately last: it must observe the parameter list exactly as
        // emitted, i.e. after the `_` -> `_arg{N}` renames, the `__unknown_self__`
        // rename, the leading-receiver strip and both wholesale `*args`/`**kwargs`
        // replacements above.
        //
        // rustc canonicalizes identifiers to NFC, so two parameters whose Rust spellings
        // differ only by Unicode normalization (`é` U+00E9 vs `e` + U+0301) bind the one
        // identifier `p_é` twice -> E0415 "identifier bound more than once". Real Python
        // source cannot produce such a pair (CPython NFKC-normalizes identifiers at
        // compile time, PEP 3131) and the external-IR path already rejects it in
        // `schema_validation::validate_function_parameters`, but a hand-assigned
        // `__signature__` can: `inspect.Parameter` validates its name with
        // `str.isidentifier()` alone, which does not normalize. Rename the later member
        // of each canonical collision so every binding stays unique.
        //
        // `canonical_rust_name` is the identity on ASCII, so an ASCII-only signature --
        // every real target -- allocates the same names it always did and the emitted
        // bytes are unchanged. The set is kept SEPARATE from `taken` above on purpose:
        // `canonical_rust_name` also strips `r#`, which would merge `r#self` into `self`
        // and perturb the existing `_arg{N}`/`__unknown_self__` allocation.
        let mut canonical_bindings: rustc_hash::FxHashSet<String> =
            rustc_hash::FxHashSet::default();
        for param in parameters.iter_mut() {
            let mut candidate = param_binding_suffix(&param.name).to_owned();
            let mut renamed = false;
            // Append to the `r#`-STRIPPED suffix, never to `as_rs()`: `r#self` + `_`
            // would yield `r#self_`, a raw spelling of a non-keyword, which is a
            // different identifier again and merely relocates the collision.
            while !canonical_bindings.insert(super::naming::canonical_rust_name(&format!(
                "p_{candidate}"
            ))) {
                candidate.push('_');
                renamed = true;
            }
            if renamed {
                crate::report::warn(
                    diagnostics,
                    "function_parameter_binding_collision",
                    name.to_py(),
                    format!(
                        "Function '{name}' has parameters whose Rust bindings collide after Unicode normalization; parameter '{}' is bound as 'p_{candidate}'.",
                        param.name.as_py(),
                    ),
                );
                // Only the Rust-side spelling changes: `as_py()` must keep the exact
                // Python name, which is the keyword actually sent at the call site for a
                // keyword-only parameter (the same reason the `_` -> `_arg{N}` rename
                // above uses `with_rs_override` rather than `Ident::from_rs`).
                let original_py_name = param.name.as_py().to_owned();
                param.name = Ident::with_rs_override(&original_py_name, &candidate);
            }
        }
    }

    /// Whether this function's signature (parameters or return) references a
    /// collection-protocol type that lowers to the generic `PyCollection<T>` wrapper.
    pub(crate) fn mentions_collection(&self) -> bool {
        self.return_annotation.mentions_collection()
            || self
                .parameters
                .iter()
                .any(|param| param.annotation.mentions_collection())
    }

    pub fn generate(
        &self,
        cfg: &Config,
        name_allocator: &mut super::naming::NameAllocator,
        local_types: &super::LocalTypes,
        diagnostics: &mut Vec<GenerationDiagnostic>,
        import_mode: &ImportMode,
    ) -> Result<FunctionImplementation> {
        let mut impl_fn = proc_macro2::TokenStream::new();

        // Documentation
        if cfg.generate_docs {
            if let Some(mut docstring) = self.docstring.clone() {
                crate::utils::text::format_docstring(&mut docstring);
                impl_fn.extend(quote::quote! {
                    #[doc = #docstring]
                });
            }
        }

        // Function signature
        let function_ident: syn::Ident = {
            let name = self.name.name();
            if let Some(ident) =
                super::naming::rust_ident(name, super::naming::SymbolKind::Function)
            {
                if matches!(self.typ, FunctionType::Function | FunctionType::Closure)
                    && name_allocator.is_generated(name)
                {
                    let aliased_ident = name_allocator.allocate(&format!("py_{}", name.as_py()));
                    crate::report::warn(
                        diagnostics,
                        "function_generated_name_renamed",
                        self.name.to_py(),
                        format!(
                            "Function '{}' conflicts with generated module support. Renamed to '{aliased_ident}'.",
                            self.name
                        ),
                    );
                    aliased_ident
                } else if matches!(self.typ, FunctionType::Method { .. })
                    && (super::naming::conflicts_with_inherent_class_method(name)
                        || (import_mode.uses_dedup_model()
                            && super::naming::conflicts_with_root_trait_method(name)))
                {
                    let aliased_ident = name_allocator.allocate(&format!("py_{}", name.as_py()));
                    crate::report::warn(
                        diagnostics,
                        "method_inherent_name_renamed",
                        self.name.to_py(),
                        format!(
                            "Method '{}' conflicts with the generated inherent class API. Renamed to '{aliased_ident}'.",
                            self.name
                        ),
                    );
                    aliased_ident
                } else {
                    if TryInto::<syn::Ident>::try_into(name).is_err() {
                        crate::report::warn(
                            diagnostics,
                            "function_invalid_ident_renamed",
                            self.name.to_py(),
                            format!(
                                "Function '{}' is an invalid Rust ident for a function name. Renamed to '{}'.",
                                self.name,
                                self.name
                                    .parent()
                                    .unwrap_or_default()
                                    .join(&Ident::from_rs(&ident.to_string()).into())
                            ),
                        );
                    }
                    ident
                }
            } else {
                crate::report::warn(
                    diagnostics,
                    "function_invalid_ident_skipped",
                    self.name.to_py(),
                    format!(
                        "Function '{}' is an invalid Rust ident for a function name. Renaming failed. Bindings will not be generated.",
                        self.name
                    ),
                );
                return Ok(FunctionImplementation::empty_function());
            }
        };
        let param_idents: Vec<syn::Ident> = self
            .parameters
            .iter()
            .map(|param| {
                Ok(
                    Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                        .try_into()?,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        // Pre-process parameters that require it
        let param_preprocessing: proc_macro2::TokenStream = self
            .parameters
            .iter()
            .zip(param_idents.iter())
            .map(|(param, param_ident)| {
                param.annotation.preprocess_borrowed(
                    param_ident,
                    local_types,
                    param.kind == ParameterKind::VarKeyword,
                )
            })
            .collect();
        let param_types: Vec<proc_macro2::TokenStream> = self
            .parameters
            .iter()
            .map(|param| Result::Ok(param.annotation.clone().into_rs_borrowed(local_types)))
            .collect::<Result<Vec<_>>>()?;
        let return_type = self.return_annotation.clone().into_rs_owned(local_types);
        // The actual Rust identifier the method is emitted under. For an instance
        // method it is `function_ident`; a callable is renamed to `call`. Captured
        // here so the external-IR inherent forwarder (below) can name the trait
        // method it delegates to.
        let mut method_ident = function_ident.clone();
        let fn_contract = match &self.typ {
            FunctionType::Method {
                typ: MethodType::InstanceMethod,
                ..
            } => {
                name_allocator.record_resolution(self.name.name(), &function_ident);
                quote::quote! {
                    fn #function_ident<'py>(
                        &self,
                        py: ::pyo3::marker::Python<'py>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<#return_type>
                }
            }
            FunctionType::Method {
                typ: MethodType::Callable,
                ..
            } => {
                let call_fn_ident = name_allocator.allocate("call");
                name_allocator.record_resolution(self.name.name(), &call_fn_ident);
                method_ident = call_fn_ident.clone();
                quote::quote! {
                    fn #call_fn_ident<'py>(
                        &self,
                        py: ::pyo3::marker::Python<'py>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<#return_type>
                }
            }
            FunctionType::Method {
                typ: MethodType::Constructor,
                ..
            } => {
                // The `new`/`call` slots are allocated on demand here, after any
                // deduplication has already dropped inherited members. A base with an
                // instance method literally named `new` therefore keeps this constructor at
                // `new1` on the flat build but frees the `new` slot on a deduplicated
                // subclass -- cosmetic only: `T::new(..)` binds the constructor and
                // `x.new(..)` the instance method regardless of the allocated name.
                let new_fn_ident = name_allocator.allocate("new");
                name_allocator.record_resolution(self.name.name(), &new_fn_ident);
                quote::quote! {
                    pub fn #new_fn_ident<'py>(
                        py: ::pyo3::marker::Python<'py>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<Self>
                }
            }
            _ => {
                if !matches!(
                    self.typ,
                    FunctionType::Method {
                        typ: MethodType::Unknown,
                        ..
                    }
                ) {
                    name_allocator.record_resolution(self.name.name(), &function_ident);
                }
                quote::quote! {
                    pub fn #function_ident<'py>(
                        py: ::pyo3::marker::Python<'py>,
                        #(#param_idents: #param_types),*
                    ) -> ::pyo3::PyResult<#return_type>
                }
            }
        };
        impl_fn.extend(fn_contract.clone());

        // If the function is a method with `self` as a parameter, extract the Python marker from `self`
        let maybe_extract_py = TokenStream::new();

        // Function body (function dispatcher)
        let function_dispatcher = match &self.typ {
            FunctionType::Function | FunctionType::Closure => {
                import_mode.resolve(&self.name.parent().unwrap_or_else(|| unreachable!()))
            }
            FunctionType::Method {
                class_path,
                typ: MethodType::ClassMethod | MethodType::StaticMethod | MethodType::Constructor,
            } => import_mode.resolve(class_path),
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable,
                ..
            } => {
                // External-IR path: the body becomes a trait *default* method, where
                // `Self` is generic, so reach the handle via the synthetic root trait
                // accessor instead of the concrete inherent `self.bind(py)`.
                if import_mode.uses_dedup_model() {
                    quote::quote! {
                        self.__pyo3_obj().bind(py)
                    }
                } else {
                    quote::quote! {
                        self.bind(py)
                    }
                }
            }
            FunctionType::Method {
                typ: MethodType::Unknown,
                ..
            } => {
                crate::report::warn(
                    diagnostics,
                    "method_unknown_type_skipped",
                    self.name.to_py(),
                    format!(
                        "Method '{}' has an unknown type. Bindings will not be generated.",
                        self.name
                    ),
                );
                return Ok(FunctionImplementation::empty_method());
            }
        };
        // The instance/callable dispatcher already evaluates to `&Bound<PyAny>`
        // (`self.bind(py)` / `self.__pyo3_obj().bind(py)`), so the `.as_any()` the call sites
        // would otherwise append is an identity no-op. Only the module/class/static
        // dispatchers -- an imported module or type handle -- need the widening, so apply it
        // once here rather than emitting a redundant `.as_any()` on every instance call.
        let function_dispatcher = if matches!(
            &self.typ,
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable,
                ..
            }
        ) {
            function_dispatcher
        } else {
            quote::quote! { #function_dispatcher.as_any() }
        };

        // Function body: positional args
        let positional_args_idents: Vec<syn::Ident> = self
            .parameters
            .iter()
            .filter(|param| {
                [
                    ParameterKind::PositionalOnly,
                    ParameterKind::PositionalOrKeyword,
                ]
                .contains(&param.kind)
            })
            .map(|param| {
                Ok(
                    Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                        .try_into()?,
                )
            })
            .collect::<Result<_>>()?;
        let var_positional_args_ident: Option<syn::Ident> = self
            .parameters
            .iter()
            .find(|param| param.kind == ParameterKind::VarPositional)
            .and_then(|param| {
                Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                    .try_into()
                    .ok()
            });
        let has_positional_args =
            !positional_args_idents.is_empty() || var_positional_args_ident.is_some();
        let positional_args = if let Some(var_positional_args_ident) = var_positional_args_ident {
            if positional_args_idents.is_empty() {
                quote::quote! {
                    #var_positional_args_ident
                }
            } else {
                let n_args_fixed = positional_args_idents.len();
                quote::quote! {
                    {
                        let mut __internal__args = Vec::with_capacity(#n_args_fixed + ::pyo3::types::PyTupleMethods::len(&#var_positional_args_ident));
                        __internal__args.extend([#(::pyo3::IntoPyObjectExt::into_bound_py_any(#positional_args_idents, py)?),*]);
                        __internal__args.extend(::pyo3::types::PyTupleMethods::iter(&#var_positional_args_ident).map(|__internal__arg| __internal__arg.into_any()));
                        ::pyo3::types::PyTuple::new(
                            py,
                            __internal__args,
                        )?
                    }
                }
            }
        } else if positional_args_idents.is_empty() {
            quote::quote! {
                ()
            }
        } else {
            quote::quote! {
                ::pyo3::types::PyTuple::new(
                    py,
                    [#(::pyo3::IntoPyObjectExt::into_bound_py_any(#positional_args_idents, py)?),*],
                )?
            }
        };
        // Function body: keyword args
        let keyword_args: Vec<&Parameter> = self
            .parameters
            .iter()
            .filter(|param| [ParameterKind::KeywordOnly].contains(&param.kind))
            .collect_vec();
        let keyword_args_names: Vec<&str> = keyword_args
            .iter()
            .map(|param| param.name.as_py())
            .collect();
        let keyword_args_idents: Vec<syn::Ident> = keyword_args
            .iter()
            .map(|param| {
                Ok(
                    Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                        .try_into()?,
                )
            })
            .collect::<Result<_>>()?;
        let var_keyword_args_ident: Option<syn::Ident> = self
            .parameters
            .iter()
            .find(|param| param.kind == ParameterKind::VarKeyword)
            .and_then(|param| {
                Ident::from_py(&format!("p_{}", param_binding_suffix(&param.name)))
                    .try_into()
                    .ok()
            });
        let has_keyword_args = !keyword_args_idents.is_empty() || var_keyword_args_ident.is_some();
        let keyword_args = if let Some(var_keyword_args_ident) = var_keyword_args_ident {
            if keyword_args_idents.is_empty() {
                quote::quote! {
                    #var_keyword_args_ident
                }
            } else {
                quote::quote! {
                    {
                        let __internal__kwargs = #var_keyword_args_ident;
                        #(
                            ::pyo3::types::PyDictMethods::set_item(&__internal__kwargs, ::pyo3::intern!(py, #keyword_args_names), #keyword_args_idents)?;
                        )*
                        __internal__kwargs
                    }
                }
            }
        } else if keyword_args_idents.is_empty() {
            quote::quote! {
                ::pyo3::types::PyDict::new(py)
            }
        } else {
            quote::quote! {
                {
                    let __internal__kwargs = ::pyo3::types::PyDict::new(py);
                    #(
                        ::pyo3::types::PyDictMethods::set_item(&__internal__kwargs, ::pyo3::intern!(py, #keyword_args_names), #keyword_args_idents)?;
                    )*
                    __internal__kwargs
                }
            }
        };
        // Function body: call
        let call = if let FunctionType::Method {
            typ: MethodType::Constructor | MethodType::Callable,
            ..
        } = &self.typ
        {
            if has_keyword_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call(#function_dispatcher, #positional_args, Some(&#keyword_args))
                }
            } else if has_positional_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call1(#function_dispatcher, #positional_args)
                }
            } else {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call0(#function_dispatcher)
                }
            }
        } else {
            let method_name = self.name.name().as_py();
            if has_keyword_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call_method(#function_dispatcher, ::pyo3::intern!(py, #method_name), #positional_args, Some(&#keyword_args))
                }
            } else if has_positional_args {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call_method1(#function_dispatcher, ::pyo3::intern!(py, #method_name), #positional_args)
                }
            } else {
                quote::quote! {
                    ::pyo3::types::PyAnyMethods::call_method0(#function_dispatcher, ::pyo3::intern!(py, #method_name))
                }
            }
        };

        // Function body
        impl_fn.extend(quote::quote! {
            {
                #maybe_extract_py
                #param_preprocessing
                ::std::result::Result::Ok(::pyo3::types::PyAnyMethods::extract(
                    &#call?
                )?)
            }
        });

        Ok(match &self.typ {
            FunctionType::Method {
                typ: MethodType::InstanceMethod | MethodType::Callable,
                ..
            } => {
                if import_mode.uses_dedup_model() {
                    // External-IR path: the full method (with body) becomes a
                    // default-bodied trait method; the per-type impl stays empty.
                    // The newtype also gets an inherent forwarder to this trait
                    // method, so a call resolves unambiguously regardless of which
                    // ancestor `*Methods` traits the caller has in scope.
                    FunctionImplementation::Method(TraitMethod {
                        trait_fn: impl_fn,
                        impl_fn: TokenStream::new(),
                        forwarders: vec![Forwarder {
                            ident: method_ident,
                            params: quote::quote! { #(#param_idents: #param_types),* },
                            args: quote::quote! { #(#param_idents),* },
                            ret: return_type,
                        }],
                    })
                } else {
                    FunctionImplementation::Method(TraitMethod {
                        trait_fn: quote::quote! { #fn_contract ; },
                        impl_fn,
                        forwarders: Vec::new(),
                    })
                }
            }
            _ => FunctionImplementation::Function(impl_fn),
        })
    }
}

#[derive(Debug, Clone, serde::Serialize)]
struct Parameter {
    name: Ident,
    kind: ParameterKind,
    annotation: Type,
    has_default: bool,
}

impl PartialEq for Parameter {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.kind == other.kind
            && self.annotation == other.annotation
            && self.has_default == other.has_default
    }
}

impl Eq for Parameter {}

impl std::hash::Hash for Parameter {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
        self.kind.hash(state);
        self.annotation.hash(state);
        self.has_default.hash(state);
    }
}

impl FunctionType {
    /// Resolve a generic [`crate::schema::FunctionKindIr`] into a [`FunctionType`],
    /// supplying the owning class path for methods (ignored for free functions).
    pub(crate) fn from_ir_kind(
        kind: &crate::schema::FunctionKindIr,
        class_path: Option<&Path>,
    ) -> Self {
        use crate::schema::{FunctionKindIr, MethodKindIr};
        match kind {
            FunctionKindIr::Function => Self::Function,
            FunctionKindIr::Closure => Self::Closure,
            FunctionKindIr::Method { method_type } => Self::Method {
                class_path: class_path.cloned().unwrap_or_default(),
                typ: match method_type {
                    MethodKindIr::Instance => MethodType::InstanceMethod,
                    MethodKindIr::Class => MethodType::ClassMethod,
                    MethodKindIr::Static => MethodType::StaticMethod,
                    MethodKindIr::Constructor => MethodType::Constructor,
                    MethodKindIr::Callable => MethodType::Callable,
                    MethodKindIr::Unknown => MethodType::Unknown,
                },
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
enum ParameterKind {
    PositionalOnly,
    PositionalOrKeyword,
    VarPositional,
    KeywordOnly,
    VarKeyword,
}

impl TryFrom<u8> for ParameterKind {
    type Error = crate::PyBindgenError;

    fn try_from(kind: u8) -> std::result::Result<Self, Self::Error> {
        match kind {
            0 => Ok(Self::PositionalOnly),
            1 => Ok(Self::PositionalOrKeyword),
            2 => Ok(Self::VarPositional),
            3 => Ok(Self::KeywordOnly),
            4 => Ok(Self::VarKeyword),
            other => Err(crate::PyBindgenError::CodegenError(format!(
                "unsupported Python parameter kind {other} reported by `inspect.Parameter.kind`; \
                 expected 0-4 (positional-only, positional-or-keyword, var-positional, \
                 keyword-only, var-keyword). This can happen with a custom `__signature__`."
            ))),
        }
    }
}

impl ParameterKind {
    /// Map a generic [`crate::schema::ParameterKindIr`] to the internal kind.
    fn from_ir(kind: crate::schema::ParameterKindIr) -> Self {
        use crate::schema::ParameterKindIr;
        match kind {
            ParameterKindIr::PositionalOnly => Self::PositionalOnly,
            ParameterKindIr::PositionalOrKeyword => Self::PositionalOrKeyword,
            ParameterKindIr::VarPositional => Self::VarPositional,
            ParameterKindIr::KeywordOnly => Self::KeywordOnly,
            ParameterKindIr::VarKeyword => Self::VarKeyword,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a plain positional-or-keyword parameter from its Python spelling.
    fn py_param(name: &str) -> Parameter {
        Parameter {
            name: Ident::from_py(name),
            kind: ParameterKind::PositionalOrKeyword,
            annotation: Type::Unknown,
            has_default: false,
        }
    }

    /// Two parameters that differ only by Unicode normalization bind the same `p_`
    /// identifier to rustc (which canonicalizes to NFC), so the later one must be
    /// renamed -- while keeping its real Python keyword reachable via `as_py()`.
    #[test]
    fn nfc_parameter_binding_collision_is_renamed() {
        let mut parameters = vec![py_param("\u{e9}"), py_param("e\u{301}")];
        let mut typ = FunctionType::Function;
        let mut diagnostics = Vec::new();

        let first_rs = parameters[0].name.as_rs().to_owned();
        let second_rs = parameters[1].name.as_rs().to_owned();

        Function::finalize_parameters(
            &mut parameters,
            &mut typ,
            &Path::from_py("pkg.run"),
            &mut diagnostics,
        );

        // The FIRST occurrence always keeps its binding; only later members of a
        // collision are renamed. This pins the rename to signature order.
        assert_eq!(parameters[0].name.as_rs(), first_rs);
        assert_eq!(parameters[1].name.as_rs(), format!("{second_rs}_"));
        // Only the Rust-side spelling changed: both keyword names are intact.
        assert_eq!(parameters[0].name.as_py(), "\u{e9}");
        assert_eq!(parameters[1].name.as_py(), "e\u{301}");
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "function_parameter_binding_collision");
    }

    /// Byte-neutrality guard: `canonical_rust_name` is the identity on ASCII, so an
    /// ASCII-only signature -- every real target -- must round-trip through
    /// `finalize_parameters` with exactly the names (and the zero diagnostics) it
    /// produced before the collision pass existed, including the `r#`-escaped keyword
    /// spellings and the synthetic `_arg{N}` allocation the pass runs after.
    #[test]
    fn ascii_parameters_are_untouched_by_binding_collision_pass() {
        let mut parameters = ["value", "self", "type", "_", "_arg0"]
            .into_iter()
            .map(py_param)
            .collect::<Vec<_>>();
        // A static method keeps every parameter: no receiver strip, no `self` rewrite.
        let mut typ = FunctionType::Method {
            class_path: Path::from_py("pkg.Cls"),
            typ: MethodType::StaticMethod,
        };
        let mut diagnostics = Vec::new();

        Function::finalize_parameters(
            &mut parameters,
            &mut typ,
            &Path::from_py("pkg.Cls.run"),
            &mut diagnostics,
        );

        assert_eq!(
            parameters
                .iter()
                .map(|param| param.name.as_rs())
                .collect::<Vec<_>>(),
            ["value", "r#self", "r#type", "_arg3", "_arg0"]
        );
        assert_eq!(
            parameters
                .iter()
                .map(|param| param.name.as_py())
                .collect::<Vec<_>>(),
            ["value", "self", "type", "_", "_arg0"]
        );
        assert!(diagnostics.is_empty(), "unexpected: {diagnostics:?}");
    }
}
