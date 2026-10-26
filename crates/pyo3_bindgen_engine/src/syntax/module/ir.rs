//! External-IR lowering: schema-wide annotation indexes, per-module annotation rewrite
//! tables, annotation origin resolution, and `Module::from_ir_in_schema`.

use super::Module;
use crate::annotation::AnnotationFacts;
use crate::syntax::{
    Class, Function, FunctionType, Ident, Import, Path, Property, PropertyOwner, PyEnum, TypeVar,
};
use crate::{Config, Result};

enum IrAnnotationOrigin {
    AuthoredType,
    CanonicalStandard(String),
    Other,
}

fn register_qualified_annotation_paths(
    modules: &[crate::schema::ModuleIr],
    index: &IrSchemaIndex<'_>,
    annotation_types: &mut rustc_hash::FxHashMap<String, String>,
) {
    for module in modules {
        let standard_annotation_paths = module
            .classes
            .iter()
            .map(|class| class.name.as_str())
            .chain(module.enums.iter().map(|py_enum| py_enum.name.as_str()))
            .chain(module.type_vars.iter().map(String::as_str))
            .filter(|path| Module::is_standard_ir_annotation_path(path));
        for path in standard_annotation_paths {
            annotation_types.insert(path.to_owned(), Function::forced_custom_ir_annotation(path));
        }
        for import in &module.imports {
            match Module::resolve_ir_annotation_origin(index, &import.target) {
                IrAnnotationOrigin::CanonicalStandard(origin) => {
                    if import.target != origin {
                        annotation_types.insert(import.target.clone(), origin.clone());
                    }
                    if Module::is_standard_ir_annotation_root(&origin) {
                        annotation_types
                            .insert(format!("{}.", import.target), format!("{origin}."));
                    }
                }
                IrAnnotationOrigin::AuthoredType
                    if Module::is_standard_ir_annotation_path(&import.target) =>
                {
                    annotation_types.insert(
                        import.target.clone(),
                        Function::forced_custom_ir_annotation(&import.target),
                    );
                }
                IrAnnotationOrigin::AuthoredType | IrAnnotationOrigin::Other => {}
            }
        }
        register_qualified_annotation_paths(&module.submodules, index, annotation_types);
    }
}

// A standard module can itself be imported under a generated alias (for
// example `typing -> pkg.t`). The exact module mapping handles ordinary
// descendants such as `t.Type`, while these more-specific entries ensure an
// authored child under a standard-looking root still wins longest-prefix
// resolution (`typing.Type` authored by the schema is not the stdlib alias).
fn collect_authored_type_paths<'a>(
    modules: &'a [crate::schema::ModuleIr],
    paths: &mut Vec<&'a str>,
) {
    for module in modules {
        paths.extend(module.classes.iter().map(|class| class.name.as_str()));
        paths.extend(module.enums.iter().map(|py_enum| py_enum.name.as_str()));
        paths.extend(module.type_vars.iter().map(String::as_str));
        collect_authored_type_paths(&module.submodules, paths);
    }
}

fn register_authored_standard_module_aliases(
    modules: &[crate::schema::ModuleIr],
    index: &IrSchemaIndex<'_>,
    authored_paths: &[&str],
    annotation_types: &mut rustc_hash::FxHashMap<String, String>,
) {
    for module in modules {
        for import in &module.imports {
            let IrAnnotationOrigin::CanonicalStandard(origin) =
                Module::resolve_ir_annotation_origin(index, &import.target)
            else {
                continue;
            };
            for authored_path in authored_paths {
                let Some(suffix) = authored_path.strip_prefix(&origin) else {
                    continue;
                };
                if !suffix.starts_with('.') {
                    continue;
                }
                let alias_path = format!("{}{suffix}", import.target);
                if matches!(
                    Module::resolve_ir_annotation_origin(index, &alias_path),
                    IrAnnotationOrigin::AuthoredType
                ) {
                    annotation_types.insert(
                        alias_path.clone(),
                        Function::forced_custom_ir_annotation(&alias_path),
                    );
                }
            }
        }
        register_authored_standard_module_aliases(
            &module.submodules,
            index,
            authored_paths,
            annotation_types,
        );
    }
}

/// Whole-schema lookup tables for external-IR annotation origin resolution.
///
/// `Module::resolve_ir_annotation_origin` walks import chains, and each step used to scan
/// every module twice: once for a directly declared type and once to collect the imports
/// whose target covers the queried path. Both scans are answered here in constant time per
/// dotted prefix, which is what makes origin resolution independent of schema size.
///
/// The tables are exact rather than approximate. `declares_direct_type` holds precisely the
/// class, enum, and type-variable names the old recursive scan compared against.
/// `imports_covering` returns the same imports the old collector did, in schema traversal
/// order: an import matches when its target equals the path or is a dotted prefix of it, so
/// enumerating the path's dotted prefixes finds exactly those. Two distinct targets of equal
/// length cannot both prefix one path, so the caller's longest-target filter still selects a
/// single target's imports, in their original relative order.
#[derive(Debug, Default)]
pub(crate) struct IrSchemaIndex<'a> {
    direct_types: rustc_hash::FxHashSet<&'a str>,
    imports_by_target: rustc_hash::FxHashMap<&'a str, Vec<&'a crate::schema::ImportIr>>,
}

impl<'a> IrSchemaIndex<'a> {
    #[must_use]
    pub(crate) fn new(all_modules: &'a [crate::schema::ModuleIr]) -> Self {
        let mut index = Self::default();
        index.register(all_modules);
        index
    }

    fn register(&mut self, modules: &'a [crate::schema::ModuleIr]) {
        for module in modules {
            self.direct_types
                .extend(module.classes.iter().map(|class| class.name.as_str()));
            self.direct_types
                .extend(module.enums.iter().map(|py_enum| py_enum.name.as_str()));
            self.direct_types
                .extend(module.type_vars.iter().map(String::as_str));
            for import in &module.imports {
                if import.origin != import.target {
                    self.imports_by_target
                        .entry(import.target.as_str())
                        .or_default()
                        .push(import);
                }
            }
            self.register(&module.submodules);
        }
    }

    #[must_use]
    fn declares_direct_type(&self, path: &str) -> bool {
        self.direct_types.contains(path)
    }

    /// Imports whose target equals `path` or is a dotted prefix of it, schema order first
    /// by target length descending is *not* applied here: the caller owns that choice.
    #[must_use]
    fn imports_covering(&self, path: &str) -> Vec<&'a crate::schema::ImportIr> {
        let mut covering = Vec::new();
        if let Some(imports) = self.imports_by_target.get(path) {
            covering.extend(imports.iter().copied());
        }
        let mut boundary = path.len();
        while let Some(dot) = path[..boundary].rfind('.') {
            if let Some(imports) = self.imports_by_target.get(&path[..dot]) {
                covering.extend(imports.iter().copied());
            }
            boundary = dot;
        }
        covering
    }
}

/// Schema-wide external-IR annotation mappings, prepared once per schema.
///
/// `Module::ir_annotation_types` mixes module-local mappings with two passes that depend
/// only on the whole schema: qualified annotation paths and authored aliases of
/// standard-looking modules. Those passes walk every module, and the function runs once
/// per module in lowering and again in each validation scan, so recomputing them made
/// ingestion quadratic in module count (measured 2026-09-03: 4.5 ms at 8 modules against
/// 871 ms at 64). They are computed here instead and merged per module.
#[derive(Debug, Default)]
pub(crate) struct IrSchemaAnnotations<'a> {
    qualified: rustc_hash::FxHashMap<String, String>,
    index: IrSchemaIndex<'a>,
}

impl<'a> IrSchemaAnnotations<'a> {
    #[must_use]
    pub(crate) fn new(all_modules: &'a [crate::schema::ModuleIr]) -> Self {
        let index = IrSchemaIndex::new(all_modules);
        let mut qualified = rustc_hash::FxHashMap::default();
        register_qualified_annotation_paths(all_modules, &index, &mut qualified);
        let mut authored_paths = Vec::new();
        collect_authored_type_paths(all_modules, &mut authored_paths);
        register_authored_standard_module_aliases(
            all_modules,
            &index,
            &authored_paths,
            &mut qualified,
        );
        Self { qualified, index }
    }

    #[must_use]
    pub(crate) fn index(&self) -> &IrSchemaIndex<'a> {
        &self.index
    }
}

/// One module's external-IR annotation rewrite table, prepared once for that module.
///
/// [`crate::syntax::Function::parse_ir_annotation`] rewrites annotation spellings by
/// longest-match-first prefix replacement. It used to rebuild and sort that candidate
/// list on every parameter and return annotation, which made lowering quadratic in the
/// module's definition count (measured 2026-09-03: 6.9 ms at 80 classes against 511 ms
/// at 640, for the same per-class shape). The list is therefore prepared here instead.
///
/// Candidates are bucketed by their first byte. A candidate can only apply where the
/// annotation's next byte equals the candidate's own first byte, so bucketing removes
/// non-matching comparisons without changing which candidate wins.
#[derive(Debug, Default)]
pub(crate) struct IrAnnotationTypes {
    by_path: rustc_hash::FxHashMap<String, String>,
    candidates_by_first_byte: rustc_hash::FxHashMap<u8, Vec<(String, String)>>,
}

impl IrAnnotationTypes {
    #[must_use]
    pub(crate) fn new(by_path: rustc_hash::FxHashMap<String, String>) -> Self {
        let mut candidates_by_first_byte: rustc_hash::FxHashMap<u8, Vec<(String, String)>> =
            rustc_hash::FxHashMap::default();
        for (path, replacement) in &by_path {
            if path == replacement {
                continue;
            }
            // An empty candidate carries no first byte. It could only ever "match" without
            // consuming input, which would not advance the scan, so it is dropped here.
            let Some(&first_byte) = path.as_bytes().first() else {
                continue;
            };
            candidates_by_first_byte
                .entry(first_byte)
                .or_default()
                .push((path.clone(), replacement.clone()));
        }
        for candidates in candidates_by_first_byte.values_mut() {
            // Longest first, exactly as the per-annotation sort ordered it. Ties are
            // broken by spelling so preparation is deterministic; two distinct candidates
            // of equal length can never both match at one position, so tie order cannot
            // change the rewrite.
            candidates.sort_unstable_by(|(left, _), (right, _)| {
                right.len().cmp(&left.len()).then_with(|| left.cmp(right))
            });
        }
        Self {
            by_path,
            candidates_by_first_byte,
        }
    }

    /// Exact-path lookup for a whole annotation token.
    #[must_use]
    pub(crate) fn get(&self, path: &str) -> Option<&String> {
        self.by_path.get(path)
    }

    /// Rewrite candidates that can start at a byte equal to `first_byte`, longest first.
    #[must_use]
    pub(crate) fn candidates_starting_with(&self, first_byte: u8) -> &[(String, String)] {
        self.candidates_by_first_byte
            .get(&first_byte)
            .map_or(&[], Vec::as_slice)
    }
}

impl Module {
    /// `pyo3`-free empty-parent constructor used while canonicalizing the IR tree.
    ///
    /// Unlike [`Self::empty`], this never imports anything: it produces a bare
    /// package node with no docstring. Its deterministic synthetic hash marks the
    /// node as external-IR-derived in reports and generated provenance metadata.
    #[must_use]
    pub(crate) fn empty_local(name: Path) -> Self {
        let synthetic_identity = format!(
            "pyo3_bindgen.synthetic_external_ir_parent\0{}",
            name.to_py()
        );
        Self {
            name,
            prelude: Vec::default(),
            imports: Vec::default(),
            submodules: Vec::default(),
            enums: Vec::default(),
            classes: Vec::default(),
            nested_reserved_names: Vec::default(),
            type_vars: Vec::default(),
            functions: Vec::default(),
            properties: Vec::default(),
            docstring: None,
            is_package: true,
            source_code: None,
            diagnostics: Vec::default(),
            ir_input_hash: Some(crate::report::stable_hash(synthetic_identity.as_bytes())),
            is_synthetic_external_ir_parent: true,
        }
    }

    /// Resolve an annotation import origin through the complete external schema.
    ///
    /// Authored type detection intentionally ignores generation toggles. A declaration
    /// under a standard-looking root such as `typing.Type` must never acquire the
    /// standard alias's parser semantics merely because it is disabled. Conversely,
    /// chained imports of a real standard alias must retain its canonical terminal
    /// spelling instead of degrading to an unresolved generated type.
    #[must_use]
    fn resolve_ir_annotation_origin(index: &IrSchemaIndex<'_>, path: &str) -> IrAnnotationOrigin {
        #[must_use]
        fn resolve(
            index: &IrSchemaIndex<'_>,
            path: &str,
            visiting: &mut rustc_hash::FxHashSet<String>,
            depth: usize,
        ) -> IrAnnotationOrigin {
            const MAX_IMPORT_CHAIN: usize = 256;
            if index.declares_direct_type(path) {
                return IrAnnotationOrigin::AuthoredType;
            }

            if depth >= MAX_IMPORT_CHAIN || !visiting.insert(path.to_owned()) {
                // Validation diagnoses emitted alias cycles separately. For annotation
                // classification, avoid silently assigning builtin/typing semantics.
                return IrAnnotationOrigin::Other;
            }

            let imports = index.imports_covering(path);
            let longest_target = imports.iter().map(|import| import.target.len()).max();
            let resolved = if let Some(longest_target) = longest_target {
                let mut outcomes = imports
                    .into_iter()
                    .filter(|import| import.target.len() == longest_target)
                    .map(|import| {
                        let suffix = path
                            .strip_prefix(&import.target)
                            .expect("collected only matching import targets");
                        let rewritten = format!("{}{suffix}", import.origin);
                        resolve(index, &rewritten, visiting, depth + 1)
                    });
                let first = outcomes.next().unwrap_or(IrAnnotationOrigin::Other);
                outcomes.fold(first, |combined, outcome| match (combined, outcome) {
                    (IrAnnotationOrigin::AuthoredType, _)
                    | (_, IrAnnotationOrigin::AuthoredType) => IrAnnotationOrigin::AuthoredType,
                    (
                        IrAnnotationOrigin::CanonicalStandard(left),
                        IrAnnotationOrigin::CanonicalStandard(right),
                    ) if left == right => IrAnnotationOrigin::CanonicalStandard(left),
                    _ => IrAnnotationOrigin::Other,
                })
            } else if Module::is_standard_ir_annotation_path(path) {
                IrAnnotationOrigin::CanonicalStandard(path.to_owned())
            } else {
                IrAnnotationOrigin::Other
            };
            visiting.remove(path);
            resolved
        }

        resolve(index, path, &mut rustc_hash::FxHashSet::default(), 0)
    }

    #[must_use]
    fn is_standard_ir_annotation_root(path: &str) -> bool {
        matches!(path, "typing" | "typing_extensions" | "builtins")
    }

    #[must_use]
    fn is_standard_ir_annotation_path(path: &str) -> bool {
        Self::is_standard_ir_annotation_root(path)
            || ["typing.", "typing_extensions.", "builtins."]
                .iter()
                .any(|prefix| path.starts_with(prefix))
    }

    /// Build the per-module name map used to disambiguate external-IR annotations.
    ///
    /// Direct definitions retain their emitted local path. Generated cross-module
    /// re-exports do too, so signatures expose the authored public alias rather than
    /// bypassing it through the canonical origin. Standard typing/builtin imports are
    /// different: their target is not an emitted generated type, so preserve the
    /// canonical origin spelling that [`crate::syntax::Function::parse_ir_annotation`] knows
    /// how to lower.
    #[must_use]
    pub(crate) fn ir_annotation_types(
        ir: &crate::schema::ModuleIr,
        schema_annotations: &IrSchemaAnnotations<'_>,
    ) -> rustc_hash::FxHashMap<String, String> {
        let mut local_annotation_types = rustc_hash::FxHashMap::default();
        let mut register_local_annotation_type = |path: &str, replacement: &str| {
            if let Some(local_path) = path
                .strip_prefix(&ir.name)
                .and_then(|suffix| suffix.strip_prefix('.'))
            {
                local_annotation_types.insert(local_path.to_owned(), replacement.to_owned());
            }
        };
        let declared_annotation_paths = ir
            .classes
            .iter()
            .map(|class| class.name.as_str())
            .chain(ir.enums.iter().map(|py_enum| py_enum.name.as_str()))
            .chain(ir.type_vars.iter().map(String::as_str));
        for path in declared_annotation_paths {
            let replacement = if Self::is_standard_ir_annotation_path(path) {
                Function::forced_custom_ir_annotation(path)
            } else {
                path.to_owned()
            };
            register_local_annotation_type(path, &replacement);
        }
        let mut registered_import_targets = rustc_hash::FxHashSet::default();
        for import in &ir.imports {
            if !registered_import_targets.insert(&import.target) {
                continue;
            }
            let replacement = match Self::resolve_ir_annotation_origin(
                schema_annotations.index(),
                &import.target,
            ) {
                IrAnnotationOrigin::CanonicalStandard(origin) => origin,
                IrAnnotationOrigin::AuthoredType
                    if Self::is_standard_ir_annotation_path(&import.target) =>
                {
                    Function::forced_custom_ir_annotation(&import.target)
                }
                IrAnnotationOrigin::AuthoredType | IrAnnotationOrigin::Other => {
                    import.target.clone()
                }
            };
            register_local_annotation_type(&import.target, &replacement);
        }

        // Schema-wide qualified and authored-alias mappings do not depend on `ir`, so they
        // are prepared once per schema and merged here. Merging after the module-local
        // registrations preserves the original insertion order, where a schema-wide entry
        // overwrites a module-local one with the same key.
        local_annotation_types.extend(
            schema_annotations
                .qualified
                .iter()
                .map(|(path, replacement)| (path.clone(), replacement.clone())),
        );

        // Qualified mappings are global, but annotations in this module may use any
        // descendant relative to the module root (`pkg.t.Type` -> `t.Type`).
        let local_mappings = local_annotation_types
            .iter()
            .filter_map(|(path, replacement)| {
                path.strip_prefix(&ir.name)
                    .and_then(|suffix| suffix.strip_prefix('.'))
                    .map(|local_path| (local_path.to_owned(), replacement.clone()))
            })
            .collect::<Vec<_>>();
        local_annotation_types.extend(local_mappings);
        local_annotation_types
    }

    /// Construct a [`Module`] from the generic IR with zero `pyo3` usage.
    ///
    /// Builds the same struct as [`Self::parse`] but from strings, recursing for
    /// submodules. The IR `Vec` order is preserved exactly. `ir_input_hash` is set
    /// to a content-derived hash of the source [`crate::schema::ModuleIr`], making
    /// the drift gate deterministic and independent of any Python interpreter.
    #[cfg(test)]
    pub(crate) fn from_ir(cfg: &Config, ir: &crate::schema::ModuleIr) -> Result<Self> {
        let all_modules = std::slice::from_ref(ir);
        Self::from_ir_in_schema(
            cfg,
            ir,
            &IrSchemaAnnotations::new(all_modules),
            &mut AnnotationFacts::default(),
        )
    }

    /// Schema-aware external-IR constructor used by [`crate::Codegen`].
    ///
    /// The complete validated schema is required to distinguish true standard
    /// annotation imports from generated types authored beneath standard-looking
    /// module names.
    pub(crate) fn from_ir_in_schema(
        cfg: &Config,
        ir: &crate::schema::ModuleIr,
        schema_annotations: &IrSchemaAnnotations<'_>,
        facts: &mut AnnotationFacts,
    ) -> Result<Self> {
        let name = Path::from_py(&ir.name);
        // The module's own name is validated here too (not only its children below): an empty
        // name reaches `Path::name()` during generation and would otherwise surface far from
        // the ingestion boundary.
        if name.is_empty() {
            return Err(crate::PyBindgenError::CodegenError(
                "Module name must not be empty".to_owned(),
            ));
        }

        // Every emitted item derives its Rust ident from the last segment of its dotted
        // name via `Path::name()` (`segments.last()`), which panics on an empty path.
        // A blank name in the IR (e.g. `""` or a stray `"."`) would otherwise crash deep
        // in `generate` instead of surfacing here. Reject such names at the ingestion
        // boundary with a clear error.
        for class in &ir.classes {
            if Path::from_py(&class.name).is_empty() {
                return Err(crate::PyBindgenError::CodegenError(format!(
                    "Class name must not be empty (in module '{}')",
                    ir.name
                )));
            }
            for method in &class.methods {
                if Path::from_py(&method.name).is_empty() {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Method name must not be empty (in class '{}')",
                        class.name
                    )));
                }
            }
            for property in &class.properties {
                if Path::from_py(&property.name).is_empty() {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "Property name must not be empty (in class '{}')",
                        class.name
                    )));
                }
            }
        }
        for py_enum in &ir.enums {
            if Path::from_py(&py_enum.name).is_empty() {
                return Err(crate::PyBindgenError::CodegenError(format!(
                    "Enum name must not be empty (in module '{}')",
                    ir.name
                )));
            }
        }

        // Module-level functions and properties are dispatched via their parent module
        // (`self.name.parent()`), so their names must be fully-qualified (dotted).
        // Reject a bare name up front with a clear error instead of panicking on the
        // missing parent deep in `generate`.
        for function in &ir.functions {
            if Path::from_py(&function.name).len() < 2 {
                return Err(crate::PyBindgenError::CodegenError(format!(
                    "Module-level function '{}' must be a fully-qualified dotted name \
                     (e.g. '{}.{}')",
                    function.name, ir.name, function.name
                )));
            }
        }
        for property in &ir.properties {
            if Path::from_py(&property.name).len() < 2 {
                return Err(crate::PyBindgenError::CodegenError(format!(
                    "Module-level property '{}' must be a fully-qualified dotted name \
                     (e.g. '{}.{}')",
                    property.name, ir.name, property.name
                )));
            }
        }

        let declared_type_names = ir
            .classes
            .iter()
            .map(|class| &class.name)
            .chain(ir.enums.iter().map(|py_enum| &py_enum.name));
        for name in declared_type_names {
            facts.declare_type(
                name.clone(),
                crate::annotation::TypeDeclarationKind::Nominal,
            );
        }
        for name in &ir.type_vars {
            facts.declare_type(
                name.clone(),
                crate::annotation::TypeDeclarationKind::TypeVariable,
            );
        }

        let mut diagnostics = Vec::new();
        let prelude = ir.prelude.iter().map(|item| Ident::from_py(item)).collect();
        let imports = ir
            .imports
            .iter()
            .map(|import| Import::new(Path::from_py(&import.origin), Path::from_py(&import.target)))
            .collect();
        let submodules = ir
            .submodules
            .iter()
            .map(|submodule| Self::from_ir_in_schema(cfg, submodule, schema_annotations, facts))
            .collect::<Result<Vec<_>>>()?;
        let mut enums = Vec::new();
        let mut enum_fallback_classes: Vec<crate::schema::ClassIr> = Vec::new();
        if cfg.generate_enums {
            for py_enum in &ir.enums {
                match PyEnum::from_ir(cfg, py_enum) {
                    Ok(parsed) => enums.push(parsed),
                    // Opt-in fallback: an enum that cannot be mirrored as a Rust enum
                    // (unrepresentable/colliding member idents, a dangling alias target, or no
                    // members) degrades to an owning Python object wrapper instead of aborting
                    // the whole generation. This mirrors the live path's enum fallback
                    // (`Module::parse`), but carries the distinct `enum_ir_mirror_fallback` code
                    // so report consumers can tell the live and IR fallbacks apart. The schema
                    // validator has already rejected an `EnumIr` sharing a dotted path with a
                    // `ClassIr` (`register_definition`), so this synthesized class cannot
                    // duplicate a real one.
                    Err(err) if cfg.enum_ir_class_fallback => {
                        crate::report::warn(
                            &mut diagnostics,
                            "enum_ir_mirror_fallback",
                            py_enum.name.clone(),
                            format!(
                                "External-IR enum '{name}' could not be generated as a Rust enum \
                                 ({err}). Falling back to a Python object wrapper; references to it \
                                 lower to the owning newtype and `set[{name}]` lowers to \
                                 `Bound<PySet>` instead of `HashSet<_>`.",
                                name = py_enum.name,
                            ),
                        );
                        enum_fallback_classes.push(crate::schema::ClassIr {
                            name: py_enum.name.clone(),
                            base_classes: Vec::new(),
                            docstring: py_enum.docstring.clone(),
                            methods: Vec::new(),
                            properties: Vec::new(),
                        });
                    }
                    // Flag off (the default): the loud abort is
                    // preserved exactly -- identical to the previous `collect::<Result<_>>()?`.
                    Err(err) => return Err(err),
                }
            }
        }

        // Direct definitions and import aliases can shadow spellings consumed specially
        // by the annotation parser (`Type`, `Annotated`, `list`, ...). Use the same map
        // as schema root-support validation so reservation and final lowering cannot
        // disagree about the rewritten annotation.
        let local_annotation_types =
            IrAnnotationTypes::new(Self::ir_annotation_types(ir, schema_annotations));

        let classes = ir
            .classes
            .iter()
            .chain(enum_fallback_classes.iter())
            .map(|class| {
                Class::from_ir(cfg, class, &mut diagnostics, &local_annotation_types, facts)
            })
            .collect::<Result<Vec<_>>>()?;
        let type_vars = ir
            .type_vars
            .iter()
            .map(|type_var| TypeVar::from_ir(type_var))
            .collect();
        let functions = ir
            .functions
            .iter()
            .map(|function| {
                if matches!(
                    &function.kind,
                    crate::schema::FunctionKindIr::Method { .. }
                ) {
                    return Err(crate::PyBindgenError::CodegenError(format!(
                        "module lowering invariant violated: module-level function '{}' cannot use FunctionKindIr::Method",
                        function.name
                    )));
                }
                let function = Function::from_ir(
                    cfg,
                    function,
                    FunctionType::from_ir_kind(&function.kind, None),
                    &mut diagnostics,
                    &local_annotation_types,
                    facts,
                )?;
                function.retain_selected_ir_observation(&name, facts);
                Ok(function)
            })
            .collect::<Result<Vec<_>>>()?;
        let properties = ir
            .properties
            .iter()
            .map(|property| {
                Property::from_ir(
                    cfg,
                    property,
                    PropertyOwner::Module,
                    &name,
                    &local_annotation_types,
                    facts,
                )
            })
            .collect::<Result<Vec<_>>>()?;

        // Content-derived hash of the source IR (stable across regenerations).
        let ir_bytes = serde_json::to_vec(ir).map_err(|error| {
            crate::PyBindgenError::CodegenError(format!(
                "failed to serialize external IR input for module '{}': {error}",
                ir.name
            ))
        })?;
        let ir_input_hash = Some(crate::report::stable_hash(ir_bytes));

        Ok(Self {
            name,
            prelude,
            imports,
            submodules,
            enums,
            classes,
            nested_reserved_names: Vec::new(),
            type_vars,
            functions,
            properties,
            docstring: ir.docstring.clone(),
            is_package: ir.is_package,
            source_code: None,
            diagnostics,
            ir_input_hash,
            is_synthetic_external_ir_parent: false,
        })
    }
}
