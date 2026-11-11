//! Function, method, decorator, property-accessor, and overload lowering.

use super::super::{
    StubDiagnostic, StubOverload, StubOverloadParameter, StubOverloadSignature, syntax,
};
use super::{ModuleContext, PropertySetter, retain_later};
use crate::{FunctionIr, FunctionKindIr, MethodKindIr, ParameterIr, ParameterKindIr, PropertyIr};
use std::collections::BTreeMap;
use tree_sitter::Node;

impl ModuleContext<'_> {
    pub(super) fn lower_function(&mut self, wrapper: Node<'_>, function: Node<'_>) {
        let (decorators, unsupported) = self.parse_decorators(wrapper);
        if unsupported {
            self.unsupported(
                wrapper,
                "unsupported_decorator",
                "unsupported decorator semantics are omitted",
            );
            return;
        }
        if decorators.overload {
            if let Some(ir) = self.parse_function(function, None, None) {
                self.top_overloads
                    .entry(ir.name.clone())
                    .or_default()
                    .push(ir);
            }
            return;
        }
        if decorators.property || decorators.setter.is_some() {
            self.unsupported(
                wrapper,
                "orphan_property",
                "property methods require a class owner",
            );
            return;
        }
        if let Some(ir) = self.parse_function(
            function,
            None,
            decorators.method_kind(function, self.source),
        ) {
            if retain_later(
                &mut self.module.functions,
                &mut self.function_slots,
                ir.name.clone(),
                ir,
            ) {
                self.unsupported(
                    wrapper,
                    "duplicate_declaration",
                    "duplicate function declaration is not marked as an overload; the later declaration was retained",
                );
            }
        }
    }

    pub(super) fn parse_function(
        &mut self,
        function: Node<'_>,
        owner: Option<&str>,
        explicit_kind: Option<MethodKindIr>,
    ) -> Option<FunctionIr> {
        if syntax::text(function, self.source)
            .trim_start()
            .starts_with("async def")
        {
            self.unsupported(
                function,
                "async_semantics",
                "async function semantics are not represented",
            );
            return None;
        }
        if syntax::field(function, "type_parameters").is_some() {
            self.unsupported(
                function,
                "unsupported_type_parameters",
                "generic function type parameters are not represented",
            );
            return None;
        }
        let name = syntax::field(function, "name")?;
        let short_name = syntax::text(name, self.source);
        let full_name = owner.map_or_else(
            || format!("{}.{}", self.module_name, short_name),
            |owner| format!("{owner}.{short_name}"),
        );
        let kind = match owner {
            None => FunctionKindIr::Function,
            Some(_) => FunctionKindIr::Method {
                // Class callers supply constructor/callable kinds through method_kind.
                method_type: explicit_kind.unwrap_or_else(|| implicit_method_kind(short_name)),
            },
        };
        let mut parameters = syntax::field(function, "parameters")
            .map(|parameters| self.parameters(parameters))
            .unwrap_or_default();
        self.bind_method_parameters(function, &kind, &mut parameters)?;
        let return_type = syntax::field(function, "return_type")
            .map(|ty| {
                let annotation = self.resolve_typed_annotation(ty, owner);
                self.note_typing_loss(ty, &annotation);
                annotation
            })
            .unwrap_or_default();
        Some(FunctionIr {
            name: full_name,
            kind,
            params: parameters,
            return_type,
            docstring: syntax::field(function, "body").and_then(|body| self.docstring(body)),
        })
    }

    fn bind_method_parameters(
        &mut self,
        function: Node<'_>,
        kind: &FunctionKindIr,
        parameters: &mut Vec<ParameterIr>,
    ) -> Option<()> {
        let FunctionKindIr::Method { method_type } = kind else {
            return Some(());
        };
        match method_type {
            MethodKindIr::Class => {
                let has_positional_receiver = parameters
                    .first()
                    .is_some_and(|parameter| accepts_positional_argument(parameter.kind));
                if !has_positional_receiver {
                    self.unsupported(
                        function,
                        "invalid_method_receiver",
                        "class method must declare a leading positional receiver",
                    );
                    return None;
                }
                parameters.remove(0);
            }
            MethodKindIr::Instance | MethodKindIr::Constructor | MethodKindIr::Callable => {
                self.bind_instance_receiver(function, parameters)?;
            }
            MethodKindIr::Static | MethodKindIr::Unknown => {}
        }
        Some(())
    }

    fn bind_instance_receiver(
        &mut self,
        function: Node<'_>,
        parameters: &mut [ParameterIr],
    ) -> Option<()> {
        let Some(receiver) = parameters.first_mut() else {
            self.unsupported(
                function,
                "invalid_method_receiver",
                "bound method must declare a leading positional receiver",
            );
            return None;
        };
        if !accepts_positional_argument(receiver.kind) {
            self.unsupported(
                function,
                "invalid_method_receiver",
                "bound method receiver must be positional-only or positional-or-keyword",
            );
            return None;
        }
        if !matches!(receiver.name.as_str(), "self" | "cls") {
            "self".clone_into(&mut receiver.name);
        }
        Some(())
    }

    fn parameters(&mut self, node: Node<'_>) -> Vec<ParameterIr> {
        let mut parameters = Vec::new();
        let children = syntax::named_children(node);
        let slash = children
            .iter()
            .position(|child| child.kind() == "positional_separator");
        let star = children
            .iter()
            .position(|child| child.kind() == "keyword_separator");
        let mut after_var_positional = false;
        let indexed_children = children.into_iter().enumerate();
        for (index, child) in indexed_children {
            let keyword_only = keyword_only_parameter(index, star, after_var_positional);
            let positional_only = slash.is_some_and(|slash| index < slash);
            let Some(parameter) = self.parameter(child, keyword_only, positional_only) else {
                continue;
            };
            let kind = parameter.kind;
            parameters.push(parameter);
            if kind == ParameterKindIr::VarPositional {
                after_var_positional = true;
            }
        }
        parameters
    }

    fn parameter(
        &mut self,
        child: Node<'_>,
        keyword_only: bool,
        positional_only: bool,
    ) -> Option<ParameterIr> {
        let (name, annotation, has_default, kind) = match child.kind() {
            "typed_default_parameter" => {
                return self.typed_default_parameter(child, keyword_only, positional_only);
            }
            "typed_parameter" => {
                return self.typed_parameter(child, keyword_only, positional_only);
            }
            "default_parameter" => {
                let name = syntax::field(child, "name")?;
                (
                    syntax::text(name, self.source).to_owned(),
                    String::new(),
                    true,
                    ordinary_parameter_kind(keyword_only, positional_only),
                )
            }
            "identifier" => (
                syntax::text(child, self.source).to_owned(),
                String::new(),
                false,
                ordinary_parameter_kind(keyword_only, positional_only),
            ),
            "list_splat_pattern" | "dictionary_splat_pattern" => {
                let raw = syntax::text(child, self.source);
                let (name, kind) = parameter_pattern(raw, keyword_only, positional_only);
                (name, String::new(), false, kind)
            }
            _ => return None,
        };
        Some(ParameterIr {
            name,
            kind,
            annotation,
            has_default,
        })
    }

    fn typed_default_parameter(
        &mut self,
        child: Node<'_>,
        keyword_only: bool,
        positional_only: bool,
    ) -> Option<ParameterIr> {
        let name = syntax::field(child, "name")?;
        let ty = syntax::field(child, "type")?;
        // Typed defaults give the positional separator precedence.
        let kind = if positional_only {
            ParameterKindIr::PositionalOnly
        } else {
            ordinary_parameter_kind(keyword_only, false)
        };
        Some(ParameterIr {
            name: syntax::text(name, self.source).to_owned(),
            annotation: self.parameter_annotation(ty),
            has_default: true,
            kind,
        })
    }

    fn typed_parameter(
        &mut self,
        child: Node<'_>,
        keyword_only: bool,
        positional_only: bool,
    ) -> Option<ParameterIr> {
        let ty = syntax::field(child, "type")?;
        let pattern = syntax::named_children(child)
            .into_iter()
            .find(|item| item.kind() != "type")?;
        let raw = syntax::text(pattern, self.source);
        let (name, kind) = parameter_pattern(raw, keyword_only, positional_only);
        Some(ParameterIr {
            name,
            annotation: self.parameter_annotation(ty),
            has_default: false,
            kind,
        })
    }

    fn parameter_annotation(&mut self, ty: Node<'_>) -> String {
        let annotation = self.resolve_typed_annotation(ty, None);
        self.note_typing_loss(ty, &annotation);
        annotation
    }

    pub(super) fn parse_decorators(&mut self, wrapper: Node<'_>) -> (DecoratorSet, bool) {
        let mut result = DecoratorSet::default();
        let mut unsupported = false;
        for decorator in syntax::decorators(wrapper) {
            let raw = syntax::text(decorator, self.source)
                .trim()
                .trim_start_matches('@');
            unsupported |= result.record(raw);
        }
        if result.class_method && result.static_method {
            unsupported = true;
        }
        (result, unsupported)
    }

    pub(super) fn property_from_function(
        &mut self,
        function: Node<'_>,
        owner: &str,
        readonly: bool,
    ) -> Option<PropertyIr> {
        if !accessor_parameter_kinds(function, self.source).is_some_and(|parameters| {
            parameters.len() == 1 && accepts_positional_argument(parameters[0])
        }) {
            self.unsupported(
                function,
                "invalid_property_getter",
                "property getter must accept exactly one positional instance parameter",
            );
            return None;
        }
        let name = syntax::field(function, "name")?;
        let name = syntax::text(name, self.source).to_owned();
        let ty = syntax::field(function, "return_type")
            .map(|node| {
                let annotation = self.resolve_typed_annotation(node, Some(owner));
                self.note_typing_loss(node, &annotation);
                annotation
            })
            .unwrap_or_default();
        Some(PropertyIr {
            name,
            py_type: ty,
            setter_type: None,
            readonly,
            docstring: syntax::field(function, "body").and_then(|body| self.docstring(body)),
            setter_docstring: None,
        })
    }

    pub(super) fn setter_from_function(
        &mut self,
        function: Node<'_>,
        owner: &str,
    ) -> Option<PropertySetter> {
        if !accessor_parameter_kinds(function, self.source).is_some_and(|parameters| {
            parameters.len() == 2 && parameters.iter().copied().all(accepts_positional_argument)
        }) {
            self.unsupported(
                function,
                "invalid_property_setter",
                "property setter must accept positional instance and value parameters",
            );
            return None;
        }
        let parameters = syntax::field(function, "parameters")?;
        let value = syntax::named_children(parameters)
            .into_iter()
            .filter(|node| {
                matches!(
                    node.kind(),
                    "typed_parameter"
                        | "typed_default_parameter"
                        | "identifier"
                        | "default_parameter"
                )
            })
            .nth(1)?;
        let ty = syntax::field(value, "type")
            .map(|node| {
                let annotation = self.resolve_typed_annotation(node, Some(owner));
                self.note_typing_loss(node, &annotation);
                annotation
            })
            .unwrap_or_default();
        Some(PropertySetter {
            value_type: ty,
            docstring: syntax::field(function, "body").and_then(|body| self.docstring(body)),
        })
    }

    pub(super) fn finish_overloads(&mut self, groups: BTreeMap<String, Vec<FunctionIr>>) {
        for (path, functions) in groups {
            if let Some(name) = path.strip_prefix(&format!("{}.", self.module_name)) {
                if !name.contains('.')
                    && (self.shadowed_bindings.contains(name)
                        || self.shadowed_bindings.contains("*"))
                {
                    self.diagnostics.push(StubDiagnostic::new(
                        "overload_noncallable_collision",
                        "overload group conflicts with a shadowed import or type alias; the group was omitted",
                        Some(self.path.to_owned()),
                        None,
                        None,
                    ));
                    continue;
                }
            }
            if functions.len() < 2 {
                self.diagnostics.push(StubDiagnostic::new(
                    "incomplete_overload_group",
                    "a single @overload declaration does not form an overload set",
                    Some(self.path.to_owned()),
                    None,
                    None,
                ));
                continue;
            }
            let kind = functions[0].kind.clone();
            if functions.iter().any(|function| function.kind != kind) {
                self.diagnostics.push(StubDiagnostic::new(
                    "contradictory_overload_kind",
                    "overload signatures disagree on callable kind; the group was omitted",
                    Some(self.path.to_owned()),
                    None,
                    None,
                ));
                continue;
            }
            self.overloads.push(StubOverload {
                path,
                kind,
                signatures: functions.iter().map(overload_signature).collect(),
            });
        }
    }
}

fn accessor_parameter_kinds(function: Node<'_>, source: &str) -> Option<Vec<ParameterKindIr>> {
    let parameters = syntax::field(function, "parameters")?;
    let children = syntax::named_children(parameters);
    let star = children
        .iter()
        .position(|child| child.kind() == "keyword_separator");
    let mut kinds = Vec::new();
    let mut after_var_positional = false;
    let indexed_children = children.into_iter().enumerate();
    for (index, child) in indexed_children {
        let keyword_only = keyword_only_parameter(index, star, after_var_positional);
        // Accessor validation accepts both positional forms; their distinction is unused.
        let kind = match child.kind() {
            "typed_default_parameter" | "default_parameter" | "identifier" => {
                ordinary_parameter_kind(keyword_only, false)
            }
            "typed_parameter" => {
                let pattern = syntax::named_children(child)
                    .into_iter()
                    .find(|item| item.kind() != "type")?;
                parameter_pattern(syntax::text(pattern, source), keyword_only, false).1
            }
            "list_splat_pattern" | "dictionary_splat_pattern" => {
                parameter_pattern(syntax::text(child, source), keyword_only, false).1
            }
            _ => continue,
        };
        kinds.push(kind);
        if kind == ParameterKindIr::VarPositional {
            after_var_positional = true;
        }
    }
    Some(kinds)
}

fn accepts_positional_argument(kind: ParameterKindIr) -> bool {
    matches!(
        kind,
        ParameterKindIr::PositionalOnly | ParameterKindIr::PositionalOrKeyword
    )
}

#[derive(Default)]
pub(super) struct DecoratorSet {
    pub(super) overload: bool,
    class_method: bool,
    static_method: bool,
    pub(super) property: bool,
    pub(super) setter: Option<String>,
}

impl DecoratorSet {
    /// Record every decorator, including those after an unsupported one.
    fn record(&mut self, raw: &str) -> bool {
        match raw {
            "overload" | "typing.overload" | "typing_extensions.overload" => self.overload = true,
            "classmethod" | "builtins.classmethod" => self.class_method = true,
            "staticmethod" | "builtins.staticmethod" => self.static_method = true,
            "property" | "builtins.property" => self.property = true,
            value if value.ends_with(".setter") => {
                self.setter = value.strip_suffix(".setter").map(str::to_owned);
            }
            "abstractmethod" | "typing.final" | "final" => {}
            _ => return true,
        }
        false
    }

    pub(super) fn method_kind(&self, function: Node<'_>, source: &str) -> Option<MethodKindIr> {
        if self.class_method {
            Some(MethodKindIr::Class)
        } else if self.static_method {
            Some(MethodKindIr::Static)
        } else {
            let name = syntax::field(function, "name").map(|node| syntax::text(node, source));
            match name {
                Some("__init__") => Some(MethodKindIr::Constructor),
                Some("__call__") => Some(MethodKindIr::Callable),
                _ => None,
            }
        }
    }
}

fn implicit_method_kind(name: &str) -> MethodKindIr {
    match name {
        "__new__" => MethodKindIr::Static,
        "__init_subclass__" | "__class_getitem__" => MethodKindIr::Class,
        _ => MethodKindIr::Instance,
    }
}

fn keyword_only_parameter(index: usize, star: Option<usize>, after_var_positional: bool) -> bool {
    after_var_positional || star.is_some_and(|star| index > star)
}

fn ordinary_parameter_kind(keyword_only: bool, positional_only: bool) -> ParameterKindIr {
    if keyword_only {
        ParameterKindIr::KeywordOnly
    } else if positional_only {
        ParameterKindIr::PositionalOnly
    } else {
        ParameterKindIr::PositionalOrKeyword
    }
}

fn parameter_pattern(
    raw: &str,
    keyword_only: bool,
    positional_only: bool,
) -> (String, ParameterKindIr) {
    if let Some(name) = raw.strip_prefix("**") {
        (name.to_owned(), ParameterKindIr::VarKeyword)
    } else if let Some(name) = raw.strip_prefix('*') {
        (name.to_owned(), ParameterKindIr::VarPositional)
    } else {
        (
            raw.to_owned(),
            ordinary_parameter_kind(keyword_only, positional_only),
        )
    }
}

fn overload_signature(function: &FunctionIr) -> StubOverloadSignature {
    StubOverloadSignature {
        parameters: function
            .params
            .iter()
            .map(|parameter| StubOverloadParameter {
                name: parameter.name.clone(),
                kind: match parameter.kind {
                    ParameterKindIr::PositionalOnly => "positional_only",
                    ParameterKindIr::PositionalOrKeyword => "positional_or_keyword",
                    ParameterKindIr::VarPositional => "var_positional",
                    ParameterKindIr::KeywordOnly => "keyword_only",
                    ParameterKindIr::VarKeyword => "var_keyword",
                },
                annotation: parameter.annotation.clone(),
                has_default: parameter.has_default,
            })
            .collect(),
        return_type: function.return_type.clone(),
    }
}
