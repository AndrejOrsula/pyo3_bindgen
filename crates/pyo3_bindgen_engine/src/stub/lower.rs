use super::{
    StubDiagnostic, StubDiagnostics, StubFailure, StubOverload, StubOverloadParameter,
    StubOverloadSignature, StubTargetProfile, acquire::AcquiredFile, empty_module, syntax,
};
use crate::{
    ClassIr, FunctionIr, FunctionKindIr, ImportIr, MethodKindIr, ModuleIr, ParameterIr,
    ParameterKindIr, PropertyIr, SchemaIr,
};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

pub(super) fn lower_all(
    files: &BTreeMap<String, AcquiredFile>,
    profile: &StubTargetProfile,
    max_alias_expansion_bytes: usize,
    diagnostics: &mut StubDiagnostics,
    overloads: &mut Vec<StubOverload>,
) -> Result<SchemaIr, StubFailure> {
    let mut modules = Vec::with_capacity(files.len());
    let mut alias_expansion = AliasExpansionBudget {
        remaining: max_alias_expansion_bytes,
        work_remaining: max_alias_expansion_bytes,
        exceeded: false,
    };
    for file in files.values() {
        let mut module = empty_module(
            file.module.clone(),
            file.relative_path.ends_with("/__init__.pyi"),
        );
        let root = file.parsed.root();
        let mut aliases = BTreeMap::<String, String>::new();
        let mut imports = BTreeMap::<String, String>::new();
        let mut module_aliases = BTreeSet::<String>::new();
        let mut shadowed_bindings = BTreeSet::<String>::new();
        let mut exported = None;
        collect_module_aliases(
            root,
            &file.parsed.source,
            profile,
            &mut aliases,
            diagnostics,
            &file.relative_path,
        );
        collect_imports(
            root,
            &file.parsed.source,
            ImportContext {
                module: &file.module,
                package: file.relative_path.ends_with("/__init__.pyi"),
                profile,
            },
            &mut imports,
            &mut module_aliases,
            diagnostics,
            &file.relative_path,
        );
        let module_collisions =
            collect_module_definition_collisions(root, &file.parsed.source, profile);
        for (name, (node, overload_noncallable)) in &module_collisions {
            let (line, column) = syntax::location(*node);
            diagnostics.push(StubDiagnostic::new(
                "ambiguous_definition",
                format!("module name '{name}' has multiple canonical definitions; all competing definitions were omitted"),
                Some(file.relative_path.clone()),
                Some(line),
                Some(column),
            ));
            if *overload_noncallable {
                diagnostics.push(StubDiagnostic::new(
                    "overload_noncallable_collision",
                    format!("overload group '{}.{}' conflicts with a non-callable declaration or has no compatible callable owner; the group was omitted", file.module, name),
                    Some(file.relative_path.clone()),
                    Some(line),
                    Some(column),
                ));
            }
        }
        shadowed_bindings.extend(collect_module_import_bindings(
            root,
            &file.parsed.source,
            profile,
        ));
        for (name, node) in collect_module_bindings(root, &file.parsed.source, profile) {
            let removed_alias = aliases.remove(&name).is_some();
            let removed_import = imports.remove(&name).is_some();
            if removed_alias || removed_import {
                shadowed_bindings.insert(name.clone());
                let (line, column) = syntax::location(node);
                diagnostics.push(StubDiagnostic::new(
                    "ambiguous_alias",
                    format!("local declaration '{name}' shadows an imported or aliased type binding; the competing binding was omitted"),
                    Some(file.relative_path.clone()),
                    Some(line),
                    Some(column),
                ));
                module_aliases.remove(&name);
            }
        }
        let shadowed = aliases
            .keys()
            .filter(|name| imports.contains_key(*name))
            .cloned()
            .collect::<Vec<_>>();
        for name in shadowed {
            shadowed_bindings.insert(name.clone());
            diagnostics.push(StubDiagnostic::new(
                "ambiguous_alias",
                format!("name '{name}' is bound as both a type alias and an import; neither binding was applied"),
                Some(file.relative_path.clone()),
                None,
                None,
            ));
            aliases.remove(&name);
            imports.remove(&name);
            module_aliases.remove(&name);
        }
        let mut context = ModuleContext {
            module: &mut module,
            module_name: &file.module,
            source: &file.parsed.source,
            path: &file.relative_path,
            profile,
            aliases,
            imports,
            module_aliases,
            shadowed_bindings,
            diagnostics,
            overloads,
            alias_expansion: &mut alias_expansion,
            top_overloads: BTreeMap::new(),
        };
        context.module.docstring = context.docstring(root);
        context.lower_suite(root, None, &mut exported)?;
        let top_overloads = std::mem::take(&mut context.top_overloads);
        let overloaded_paths = top_overloads.keys().cloned().collect::<BTreeSet<_>>();
        context.finish_overloads(top_overloads);
        context
            .module
            .functions
            .retain(|function| !overloaded_paths.contains(&function.name));
        if !module_collisions.is_empty() {
            let collision_paths = module_collisions
                .keys()
                .map(|name| format!("{}.{}", file.module, name))
                .collect::<BTreeSet<_>>();
            context
                .module
                .functions
                .retain(|item| !collision_paths.contains(&item.name));
            context
                .module
                .classes
                .retain(|item| !collision_paths.contains(&item.name));
            context
                .module
                .properties
                .retain(|item| !collision_paths.contains(&item.name));
            context
                .overloads
                .retain(|item| !collision_paths.contains(item.path()));
        }
        context.module.imports = context
            .imports
            .iter()
            .filter(|(alias, origin)| {
                origin.contains('.')
                    && !origin.starts_with("typing")
                    && !context.module_aliases.contains(*alias)
                    && *origin != &format!("{}.{}", file.module, alias)
            })
            .map(|(alias, origin)| ImportIr {
                origin: origin.clone(),
                target: format!("{}.{}", file.module, alias),
            })
            .collect();
        if let Some(exports) = exported {
            context.module.prelude = exports;
        }
        modules.push(module);
    }
    if alias_expansion.exceeded {
        return Err(StubFailure::Limit(
            "cumulative annotation alias expansion exceeded the combined source byte budget"
                .to_owned(),
        ));
    }
    modules.sort_by(|left, right| left.name.cmp(&right.name));
    let schema = SchemaIr { modules };
    retain_schema_valid_overloads(&schema, overloads, diagnostics);
    Ok(schema)
}

fn retain_schema_valid_overloads(
    schema: &SchemaIr,
    overloads: &mut Vec<StubOverload>,
    diagnostics: &mut StubDiagnostics,
) {
    let mut modules = BTreeSet::new();
    let mut classes = BTreeSet::new();
    let mut noncallables = BTreeSet::new();
    let mut callables = BTreeMap::new();
    let mut pending = schema.modules.iter().collect::<Vec<_>>();
    while let Some(module) = pending.pop() {
        modules.insert(module.name.clone());
        noncallables.insert(module.name.clone());
        for class in &module.classes {
            classes.insert(class.name.clone());
            noncallables.insert(class.name.clone());
            for property in &class.properties {
                noncallables.insert(format!("{}.{}", class.name, property.name));
            }
            for method in &class.methods {
                callables.insert(
                    format!("{}.{}", class.name, method.name),
                    method.kind.clone(),
                );
            }
        }
        for function in &module.functions {
            callables.insert(
                format!("{}.{}", module.name, function.name),
                function.kind.clone(),
            );
        }
        for property in &module.properties {
            noncallables.insert(property.name.clone());
        }
        noncallables.extend(module.enums.iter().map(|item| item.name.clone()));
        noncallables.extend(module.imports.iter().map(|item| item.target.clone()));
        pending.extend(module.submodules.iter());
    }
    let rejected = overloads
        .iter()
        .filter(|group| {
            let owner = group.path().rsplit_once('.').map(|(owner, _)| owner);
            let is_module_owner = owner.is_some_and(|owner| modules.contains(owner));
            let is_class_owner = owner.is_some_and(|owner| classes.contains(owner));
            let owner_kind_matches = match (is_module_owner, is_class_owner, group.kind()) {
                (true, false, FunctionKindIr::Function | FunctionKindIr::Closure) => true,
                (false, true, FunctionKindIr::Method { method_type }) => {
                    *method_type != MethodKindIr::Unknown
                }
                _ => false,
            };
            noncallables.contains(group.path())
                || !owner_kind_matches
                || callables
                    .get(group.path())
                    .is_some_and(|kind| kind != group.kind())
        })
        .map(|group| group.path().to_owned())
        .collect::<BTreeSet<_>>();
    if rejected.is_empty() {
        return;
    }
    overloads.retain(|group| !rejected.contains(group.path()));
    for path in rejected {
        diagnostics.push(StubDiagnostic::new(
            "overload_noncallable_collision",
            format!("overload group '{path}' conflicts with a non-callable declaration or has no compatible callable owner; the group was omitted"),
            None,
            None,
            None,
        ));
    }
}

struct ModuleContext<'a> {
    module: &'a mut ModuleIr,
    module_name: &'a str,
    source: &'a str,
    path: &'a str,
    profile: &'a StubTargetProfile,
    aliases: BTreeMap<String, String>,
    imports: BTreeMap<String, String>,
    module_aliases: BTreeSet<String>,
    shadowed_bindings: BTreeSet<String>,
    diagnostics: &'a mut StubDiagnostics,
    overloads: &'a mut Vec<StubOverload>,
    alias_expansion: &'a mut AliasExpansionBudget,
    top_overloads: BTreeMap<String, Vec<FunctionIr>>,
}

struct AliasExpansionBudget {
    remaining: usize,
    work_remaining: usize,
    exceeded: bool,
}

impl ModuleContext<'_> {
    fn lower_suite(
        &mut self,
        suite: Node<'_>,
        owner: Option<&str>,
        exports: &mut Option<Vec<String>>,
    ) -> Result<(), StubFailure> {
        for statement in syntax::named_children(suite) {
            match statement.kind() {
                "block" | "module" => self.lower_suite(statement, owner, exports)?,
                "if_statement" => self.lower_if(statement, owner, exports)?,
                "decorated_definition" | "class_definition" | "function_definition" => {
                    let (_, unsupported) = self.parse_decorators(statement);
                    if unsupported {
                        self.unsupported(
                            statement,
                            "unsupported_decorator",
                            "unsupported decorator semantics are omitted",
                        );
                        continue;
                    }
                    self.lower_declaration(statement, owner)?;
                }
                "import_from_statement" | "import_statement" | "future_import_statement" => {}
                "expression_statement" if syntax::text(statement, self.source).trim() == "..." => {}
                "expression_statement" => {
                    self.lower_assignment(statement, owner, exports)?;
                }
                "type_alias_statement" => self.lower_type_alias(statement, owner)?,
                "pass_statement" | "comment" => {}
                _ => self.unsupported(
                    statement,
                    "unsupported_statement",
                    "unsupported statement is omitted",
                ),
            }
        }
        Ok(())
    }

    fn lower_if(
        &mut self,
        statement: Node<'_>,
        owner: Option<&str>,
        exports: &mut Option<Vec<String>>,
    ) -> Result<(), StubFailure> {
        let Some(condition) = syntax::field(statement, "condition") else {
            self.unsupported(
                statement,
                "unknown_condition",
                "conditional guard is not understood",
            );
            return Ok(());
        };
        match evaluate_guard(condition, self.source, self.profile) {
            Some(_) => {
                if let Some(body) = selected_branch(statement, self.source, self.profile) {
                    self.lower_suite(body, owner, exports)?;
                } else if let Some(condition) = syntax::named_children(statement)
                    .iter()
                    .filter(|node| node.kind() == "elif_clause")
                    .filter_map(|node| syntax::field(*node, "condition"))
                    .find(|condition| evaluate_guard(*condition, self.source, self.profile).is_none())
                {
                    self.unsupported(
                        condition,
                        "unknown_condition",
                        "elif guard is outside the supported static target expressions; no branch was selected",
                    );
                }
            }
            None => self.unsupported(
                condition,
                "unknown_condition",
                "conditional guard is outside the supported static target expressions; no branch was selected",
            ),
        }
        Ok(())
    }

    fn lower_declaration(
        &mut self,
        wrapper: Node<'_>,
        owner: Option<&str>,
    ) -> Result<(), StubFailure> {
        let Some(declaration) = syntax::declaration(wrapper) else {
            self.unsupported(
                wrapper,
                "unsupported_declaration",
                "declaration node is missing",
            );
            return Ok(());
        };
        match declaration.kind() {
            "class_definition" if owner.is_none() => self.lower_class(wrapper, declaration),
            "class_definition" => {
                self.unsupported(
                    wrapper,
                    "nested_class",
                    "nested classes are not represented",
                );
                Ok(())
            }
            "function_definition" => self.lower_function(wrapper, declaration, owner),
            _ => {
                self.unsupported(
                    wrapper,
                    "unsupported_declaration",
                    "unsupported declaration is omitted",
                );
                Ok(())
            }
        }
    }

    fn lower_class(&mut self, wrapper: Node<'_>, declaration: Node<'_>) -> Result<(), StubFailure> {
        let Some(name_node) = syntax::field(declaration, "name") else {
            self.unsupported(declaration, "invalid_class", "class name is missing");
            return Ok(());
        };
        let name = syntax::text(name_node, self.source).to_owned();
        if syntax::field(declaration, "type_parameters").is_some() {
            self.unsupported(
                declaration,
                "unsupported_type_parameters",
                "generic class type parameters are not represented",
            );
        }
        let path = format!("{}.{}", self.module_name, name);
        let mut bases = Vec::new();
        if let Some(superclasses) = syntax::field(declaration, "superclasses") {
            for base in syntax::named_children(superclasses) {
                let spelling = canonical_name(syntax::text(base, self.source), &self.imports);
                if is_supported_base(&spelling) {
                    continue;
                }
                bases.push(self.resolve_local_name(&spelling, None));
            }
        }
        let docstring = syntax::field(declaration, "body").and_then(|body| self.docstring(body));
        let mut class_ir = ClassIr {
            name: path.clone(),
            base_classes: bases,
            docstring,
            methods: Vec::new(),
            properties: Vec::new(),
        };
        let body = syntax::field(declaration, "body");
        let mut properties = BTreeMap::<String, PropertyIr>::new();
        let mut methods = Vec::<FunctionIr>::new();
        let mut overload_groups = BTreeMap::<String, Vec<FunctionIr>>::new();
        let mut noncallable_members = BTreeSet::<String>::new();
        let mut scoped_aliases = BTreeMap::<String, Option<String>>::new();
        if let Some(body) = body {
            for item in syntax::named_children(body) {
                match item.kind() {
                    "decorated_definition" | "function_definition" => {
                        let function = syntax::declaration(item).unwrap_or(item);
                        let (decorators, unsupported) = self.parse_decorators(item);
                        if unsupported {
                            self.unsupported(
                                item,
                                "unsupported_decorator",
                                "unsupported decorator semantics are omitted",
                            );
                            continue;
                        }
                        if function.kind() != "function_definition" {
                            self.unsupported(
                                item,
                                "unsupported_declaration",
                                "class member declaration is unsupported",
                            );
                            continue;
                        }
                        if decorators.overload {
                            if let Some(ir) = self.parse_function(
                                function,
                                Some(&path),
                                decorators.method_kind(function, self.source),
                            ) {
                                overload_groups.entry(ir.name.clone()).or_default().push(ir);
                            }
                            continue;
                        }
                        if decorators.property {
                            if let Some(property) =
                                self.property_from_function(function, &path, true)
                            {
                                properties.insert(property.name.clone(), property);
                            }
                            continue;
                        }
                        if let Some(property_name) = decorators.setter.as_deref() {
                            if let Some(setter) = self.setter_from_function(function, &path) {
                                if let Some(property) = properties.get_mut(property_name) {
                                    property.readonly = false;
                                    property.setter_type = Some(setter.0);
                                    property.setter_docstring = setter.1;
                                } else {
                                    self.unsupported(
                                        item,
                                        "orphan_property_setter",
                                        "property setter has no supported getter",
                                    );
                                }
                            }
                            continue;
                        }
                        if let Some(method) = self.parse_function(
                            function,
                            Some(&path),
                            decorators.method_kind(function, self.source),
                        ) {
                            if let Some(index) = methods
                                .iter()
                                .position(|previous| previous.name == method.name)
                            {
                                self.unsupported(
                                    item,
                                    "duplicate_declaration",
                                    "duplicate method declaration is not marked as an overload; the later declaration was retained",
                                );
                                methods[index] = method;
                            } else {
                                methods.push(method);
                            }
                        }
                    }
                    "expression_statement" => {
                        if syntax::text(item, self.source).trim() == "..." {
                            continue;
                        }
                        let assignment = syntax::named_children(item)
                            .into_iter()
                            .find(|node| node.kind() == "assignment");
                        if let Some(name) = assignment
                            .and_then(|assignment| syntax::field(assignment, "left"))
                            .filter(|name| name.kind() == "identifier")
                        {
                            noncallable_members.insert(syntax::text(name, self.source).to_owned());
                        }
                        let is_type_alias = syntax::named_children(item)
                            .into_iter()
                            .find(|node| node.kind() == "assignment")
                            .and_then(|assignment| syntax::field(assignment, "type"))
                            .is_some_and(|annotation| {
                                syntax::text(annotation, self.source).contains("TypeAlias")
                            });
                        if is_type_alias {
                            if let Some(assignment) = syntax::named_children(item)
                                .into_iter()
                                .find(|node| node.kind() == "assignment")
                            {
                                if let Some(name) = syntax::field(assignment, "left")
                                    .filter(|name| name.kind() == "identifier")
                                {
                                    let name = syntax::text(name, self.source).to_owned();
                                    noncallable_members.insert(name.clone());
                                    if let std::collections::btree_map::Entry::Vacant(entry) =
                                        scoped_aliases.entry(name.clone())
                                    {
                                        let previous =
                                            self.aliases.insert(name.clone(), "Any".to_owned());
                                        entry.insert(previous);
                                    }
                                }
                            }
                            self.unsupported(
                                item,
                                "unsupported_type_alias_scope",
                                "class-scoped TypeAlias declarations are not represented",
                            );
                        } else if let Some(property) = self.property_from_assignment(item) {
                            properties.insert(property.name.clone(), property);
                        } else {
                            self.unsupported(
                                item,
                                "unsupported_class_member",
                                "class-level assignment without an annotation is omitted",
                            );
                        }
                    }
                    "pass_statement" => {}
                    "import_from_statement" | "import_statement" => {
                        noncallable_members.extend(imported_binding_names(item, self.source));
                        self.unsupported(
                            item,
                            "unsupported_class_member",
                            "class-scoped imports are not represented",
                        );
                    }
                    "type_alias_statement" => {
                        if let Some(name) = syntax::named_children(item).first() {
                            noncallable_members.insert(syntax::text(*name, self.source).to_owned());
                        }
                        self.unsupported(
                            item,
                            "unsupported_type_alias_scope",
                            "class-scoped type alias declarations are not represented",
                        );
                    }
                    "if_statement" => {
                        self.unsupported(
                            item,
                            "conditional_class_member",
                            "conditional class members are not represented",
                        );
                    }
                    "class_definition" => {
                        if let Some(name) = syntax::field(item, "name") {
                            noncallable_members.insert(syntax::text(name, self.source).to_owned());
                        }
                        self.unsupported(item, "nested_class", "nested classes are not represented")
                    }
                    _ => self.unsupported(
                        item,
                        "unsupported_class_member",
                        "unsupported class member is omitted",
                    ),
                }
            }
        }
        let class_prefix = format!("{path}.");
        let colliding_groups = overload_groups
            .keys()
            .filter_map(|group_path| {
                let member = group_path.strip_prefix(&class_prefix)?;
                (noncallable_members.contains(member) || properties.contains_key(member))
                    .then(|| group_path.clone())
            })
            .collect::<Vec<_>>();
        for group_path in colliding_groups {
            overload_groups.remove(&group_path);
            self.diagnostics.push(StubDiagnostic::new(
                "overload_noncallable_collision",
                "class overload group conflicts with a property, attribute, import, or type alias; the group was omitted",
                Some(self.path.to_owned()),
                None,
                None,
            ));
        }
        let method_names = methods
            .iter()
            .map(|method| method.name.as_str())
            .collect::<BTreeSet<_>>();
        let colliding_members = properties
            .keys()
            .filter(|member| {
                let member_path = format!("{path}.{member}");
                method_names.contains(member_path.as_str())
            })
            .cloned()
            .collect::<Vec<_>>();
        let colliding_paths = colliding_members
            .iter()
            .map(|member| format!("{path}.{member}"))
            .collect::<BTreeSet<_>>();
        methods.retain(|method| !colliding_paths.contains(&method.name));
        for member in colliding_members {
            properties.remove(&member);
            self.unsupported(
                wrapper,
                "class_member_collision",
                "method and property declarations share a name; the ambiguous member was omitted",
            );
        }
        let overloaded_paths = overload_groups.keys().cloned().collect::<BTreeSet<_>>();
        self.finish_overloads(overload_groups);
        methods.retain(|method| !overloaded_paths.contains(&method.name));
        class_ir.methods = methods;
        class_ir.properties = properties.into_values().collect();
        for (name, previous) in scoped_aliases {
            if let Some(previous) = previous {
                self.aliases.insert(name, previous);
            } else {
                self.aliases.remove(&name);
            }
        }
        if let Some(index) = self
            .module
            .classes
            .iter()
            .position(|previous| previous.name == class_ir.name)
        {
            self.unsupported(
                wrapper,
                "duplicate_declaration",
                "duplicate class declaration; the later declaration was retained",
            );
            self.module.classes[index] = class_ir;
        } else {
            self.module.classes.push(class_ir);
        }
        Ok(())
    }

    fn lower_function(
        &mut self,
        wrapper: Node<'_>,
        function: Node<'_>,
        owner: Option<&str>,
    ) -> Result<(), StubFailure> {
        let (decorators, unsupported) = self.parse_decorators(wrapper);
        if unsupported {
            self.unsupported(
                wrapper,
                "unsupported_decorator",
                "unsupported decorator semantics are omitted",
            );
            return Ok(());
        }
        if decorators.overload {
            if let Some(ir) = self.parse_function(function, owner, None) {
                self.top_overloads
                    .entry(ir.name.clone())
                    .or_default()
                    .push(ir);
            }
            return Ok(());
        }
        if decorators.property || decorators.setter.is_some() {
            self.unsupported(
                wrapper,
                "orphan_property",
                "property methods require a class owner",
            );
            return Ok(());
        }
        if let Some(ir) = self.parse_function(
            function,
            owner,
            decorators.method_kind(function, self.source),
        ) {
            if owner.is_some() {
                self.unsupported(
                    wrapper,
                    "orphan_method",
                    "method declaration has no class owner",
                );
            } else if let Some(index) = self
                .module
                .functions
                .iter()
                .position(|previous| previous.name == ir.name)
            {
                self.unsupported(
                    wrapper,
                    "duplicate_declaration",
                    "duplicate function declaration is not marked as an overload; the later declaration was retained",
                );
                self.module.functions[index] = ir;
            } else {
                self.module.functions.push(ir);
            }
        }
        Ok(())
    }

    fn parse_function(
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
        let full_name = owner
            .map(|owner| format!("{owner}.{short_name}"))
            .unwrap_or_else(|| format!("{}.{}", self.module_name, short_name));
        let kind = match owner {
            None => FunctionKindIr::Function,
            Some(_) => FunctionKindIr::Method {
                method_type: explicit_kind.unwrap_or(match short_name {
                    "__init__" => MethodKindIr::Constructor,
                    "__call__" => MethodKindIr::Callable,
                    _ => MethodKindIr::Instance,
                }),
            },
        };
        let mut parameters = syntax::field(function, "parameters")
            .map(|parameters| self.parameters(parameters))
            .unwrap_or_default();
        if let FunctionKindIr::Method { method_type } = &kind {
            match *method_type {
                MethodKindIr::Class => {
                    let has_positional_receiver = parameters.first().is_some_and(|parameter| {
                        matches!(
                            parameter.kind,
                            crate::ParameterKindIr::PositionalOnly
                                | crate::ParameterKindIr::PositionalOrKeyword
                        )
                    });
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
                    let Some(receiver) = parameters.first_mut() else {
                        self.unsupported(
                            function,
                            "invalid_method_receiver",
                            "bound method must declare a leading positional receiver",
                        );
                        return None;
                    };
                    if !matches!(
                        receiver.kind,
                        crate::ParameterKindIr::PositionalOnly
                            | crate::ParameterKindIr::PositionalOrKeyword
                    ) {
                        self.unsupported(
                            function,
                            "invalid_method_receiver",
                            "bound method receiver must be positional-only or positional-or-keyword",
                        );
                        return None;
                    }
                    if !matches!(receiver.name.as_str(), "self" | "cls") {
                        receiver.name = "self".to_owned();
                    }
                }
                MethodKindIr::Static | MethodKindIr::Unknown => {}
            }
        }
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
        for (index, child) in children.into_iter().enumerate() {
            let keyword_only = after_var_positional || star.is_some_and(|star| index > star);
            let positional_only = slash.is_some_and(|slash| index < slash);
            let (name, annotation, has_default, kind) = match child.kind() {
                "keyword_separator" | "positional_separator" => continue,
                "typed_default_parameter" => {
                    let Some(name) = syntax::field(child, "name") else {
                        continue;
                    };
                    let Some(ty) = syntax::field(child, "type") else {
                        continue;
                    };
                    let mut kind = if keyword_only {
                        ParameterKindIr::KeywordOnly
                    } else {
                        ParameterKindIr::PositionalOrKeyword
                    };
                    if positional_only {
                        kind = ParameterKindIr::PositionalOnly;
                    }
                    (
                        syntax::text(name, self.source).to_owned(),
                        {
                            let annotation = self.resolve_typed_annotation(ty, None);
                            self.note_typing_loss(ty, &annotation);
                            annotation
                        },
                        true,
                        kind,
                    )
                }
                "typed_parameter" => {
                    let Some(ty) = syntax::field(child, "type") else {
                        continue;
                    };
                    let pattern = syntax::named_children(child)
                        .into_iter()
                        .find(|item| item.kind() != "type");
                    let Some(pattern) = pattern else { continue };
                    let raw = syntax::text(pattern, self.source);
                    let (name, kind) = parameter_pattern(raw, keyword_only, positional_only);
                    (
                        name,
                        {
                            let annotation = self.resolve_typed_annotation(ty, None);
                            self.note_typing_loss(ty, &annotation);
                            annotation
                        },
                        false,
                        kind,
                    )
                }
                "default_parameter" => {
                    let Some(name) = syntax::field(child, "name") else {
                        continue;
                    };
                    let raw_name = syntax::text(name, self.source).to_owned();
                    let kind = if keyword_only {
                        ParameterKindIr::KeywordOnly
                    } else if positional_only {
                        ParameterKindIr::PositionalOnly
                    } else {
                        ParameterKindIr::PositionalOrKeyword
                    };
                    (raw_name, String::new(), true, kind)
                }
                "identifier" => {
                    let name = syntax::text(child, self.source).to_owned();
                    let kind = if keyword_only {
                        ParameterKindIr::KeywordOnly
                    } else if positional_only {
                        ParameterKindIr::PositionalOnly
                    } else {
                        ParameterKindIr::PositionalOrKeyword
                    };
                    (name, String::new(), false, kind)
                }
                "list_splat_pattern" | "dictionary_splat_pattern" => {
                    let raw = syntax::text(child, self.source);
                    let (name, kind) = parameter_pattern(raw, keyword_only, positional_only);
                    (name, String::new(), false, kind)
                }
                _ => continue,
            };
            parameters.push(ParameterIr {
                name,
                kind,
                annotation,
                has_default,
            });
            if kind == ParameterKindIr::VarPositional {
                after_var_positional = true;
            }
        }
        parameters
    }

    fn parse_decorators(&mut self, wrapper: Node<'_>) -> (DecoratorSet, bool) {
        let mut result = DecoratorSet::default();
        let mut unsupported = false;
        for decorator in syntax::decorators(wrapper) {
            let raw = syntax::text(decorator, self.source)
                .trim()
                .trim_start_matches('@');
            match raw {
                "overload" | "typing.overload" | "typing_extensions.overload" => {
                    result.overload = true
                }
                "classmethod" | "builtins.classmethod" => result.class_method = true,
                "staticmethod" | "builtins.staticmethod" => result.static_method = true,
                "property" | "builtins.property" => result.property = true,
                value if value.ends_with(".setter") => {
                    result.setter = value.strip_suffix(".setter").map(str::to_owned);
                }
                "abstractmethod" | "typing.final" | "final" => {}
                _ => unsupported = true,
            }
        }
        if result.class_method && result.static_method {
            unsupported = true;
        }
        (result, unsupported)
    }

    fn property_from_function(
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

    fn setter_from_function(
        &mut self,
        function: Node<'_>,
        owner: &str,
    ) -> Option<(String, Option<String>)> {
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
        Some((
            ty,
            syntax::field(function, "body").and_then(|body| self.docstring(body)),
        ))
    }

    fn property_from_assignment(&mut self, statement: Node<'_>) -> Option<PropertyIr> {
        let assignment = syntax::named_children(statement)
            .into_iter()
            .find(|node| node.kind() == "assignment");
        let assignment = assignment?;
        let left = syntax::field(assignment, "left")?;
        let name = syntax::text(left, self.source).to_owned();
        let annotation = syntax::field(assignment, "type")?;
        let py_type = self.resolve_typed_annotation(annotation, None);
        self.note_typing_loss(annotation, &py_type);
        Some(PropertyIr {
            name,
            py_type,
            setter_type: None,
            readonly: true,
            docstring: None,
            setter_docstring: None,
        })
    }

    fn lower_assignment(
        &mut self,
        statement: Node<'_>,
        owner: Option<&str>,
        exports: &mut Option<Vec<String>>,
    ) -> Result<(), StubFailure> {
        let assignment = syntax::named_children(statement)
            .into_iter()
            .find(|node| node.kind() == "assignment");
        let Some(assignment) = assignment else {
            return Ok(());
        };
        if owner.is_none()
            && syntax::field(assignment, "type").is_some_and(|annotation| {
                syntax::text(annotation, self.source).contains("TypeAlias")
            })
        {
            return Ok(());
        }
        let Some(left) = syntax::field(assignment, "left") else {
            self.unsupported(
                statement,
                "unsupported_assignment",
                "assignment target is unsupported",
            );
            return Ok(());
        };
        let name = syntax::text(left, self.source).trim();
        if name == "__all__" && owner.is_none() {
            match literal_string_sequence(syntax::field(assignment, "right"), self.source) {
                Some(values) => *exports = Some(values),
                None => self.unsupported(
                    assignment,
                    "dynamic_exports",
                    "__all__ is not a literal string sequence",
                ),
            }
            return Ok(());
        }
        if owner.is_none() {
            if let Some(ty) = syntax::field(assignment, "type") {
                let py_type = self.resolve_typed_annotation(ty, None);
                self.note_typing_loss(ty, &py_type);
                self.module.properties.push(PropertyIr {
                    name: format!("{}.{}", self.module_name, name),
                    py_type,
                    setter_type: None,
                    readonly: true,
                    docstring: None,
                    setter_docstring: None,
                });
            } else {
                self.unsupported(
                    assignment,
                    "unsupported_assignment",
                    "unannotated module assignment is omitted",
                );
            }
        } else {
            self.unsupported(
                assignment,
                "class_constant_unsupported",
                "class assignment is omitted",
            );
        }
        Ok(())
    }

    fn lower_type_alias(
        &mut self,
        statement: Node<'_>,
        owner: Option<&str>,
    ) -> Result<(), StubFailure> {
        let lhs = syntax::named_children(statement).into_iter().next();
        let rhs = syntax::named_children(statement).into_iter().last();
        match (lhs, rhs) {
            (Some(lhs), Some(rhs)) => {
                let name = syntax::text(lhs, self.source).to_owned();
                let target = syntax::text(rhs, self.source).to_owned();
                self.aliases.insert(name, target);
            }
            _ => self.unsupported(
                statement,
                "invalid_type_alias",
                "type alias declaration is incomplete",
            ),
        }
        let _ = owner;
        Ok(())
    }

    fn finish_overloads(&mut self, groups: BTreeMap<String, Vec<FunctionIr>>) {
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

    fn resolve_annotation(&mut self, spelling: String, owner: Option<&str>) -> String {
        let mut resolved = spelling;
        let substitutions = self.aliases.len();
        let mut seen = BTreeSet::new();
        seen.insert(resolved.clone());
        let mut remaining = self.alias_expansion.remaining;
        let mut work_remaining = self.alias_expansion.work_remaining;
        let mut exceeded = false;
        for _ in 0..=substitutions {
            let before = resolved.clone();
            for (alias, target) in &self.aliases {
                if is_identifier(alias) {
                    let Some(work_after_scan) =
                        work_remaining.checked_sub(resolved.len().saturating_mul(2))
                    else {
                        exceeded = true;
                        break;
                    };
                    work_remaining = work_after_scan;
                    match replace_identifier_bounded(
                        &resolved,
                        alias,
                        target,
                        resolved.len().saturating_add(remaining),
                    ) {
                        Some(next) => {
                            remaining =
                                remaining.saturating_sub(next.len().saturating_sub(resolved.len()));
                            resolved = next;
                        }
                        None => {
                            exceeded = true;
                            break;
                        }
                    }
                }
            }
            if exceeded {
                break;
            }
            if resolved == before || !seen.insert(resolved.clone()) {
                break;
            }
        }
        if !exceeded {
            for (alias, target) in &self.imports {
                let Some(work_after_scan) =
                    work_remaining.checked_sub(resolved.len().saturating_mul(2))
                else {
                    exceeded = true;
                    break;
                };
                work_remaining = work_after_scan;
                match replace_identifier_bounded(
                    &resolved,
                    alias,
                    target,
                    resolved.len().saturating_add(remaining),
                ) {
                    Some(next) => {
                        remaining =
                            remaining.saturating_sub(next.len().saturating_sub(resolved.len()));
                        resolved = next;
                    }
                    None => {
                        exceeded = true;
                        break;
                    }
                }
            }
        }
        self.alias_expansion.remaining = remaining;
        self.alias_expansion.work_remaining = work_remaining;
        if exceeded {
            self.alias_expansion.exceeded = true;
            return "Any".to_owned();
        }
        let _ = owner;
        resolved
    }

    fn resolve_typed_annotation(&mut self, node: Node<'_>, owner: Option<&str>) -> String {
        let spelling = match syntax::decode_annotation_checked(node, self.source) {
            Some(spelling) => spelling,
            None => {
                self.unsupported(
                    node,
                    "unsupported_annotation_string",
                    "quoted annotation uses an unsupported string prefix or escape",
                );
                syntax::text(node, self.source).trim().to_owned()
            }
        };
        self.resolve_annotation(spelling, owner)
    }

    fn note_typing_loss(&mut self, node: Node<'_>, annotation: &str) {
        let head = annotation
            .split_once('[')
            .map(|(head, _)| head.trim())
            .unwrap_or(annotation.trim());
        if matches!(head.rsplit('.').next(), Some("Literal" | "Annotated")) {
            self.unsupported(
                node,
                "unsupported_typing",
                "typing metadata is not represented by the schema IR",
            );
        }
    }

    fn resolve_local_name(&mut self, name: &str, owner: Option<&str>) -> String {
        let canonical = self.resolve_annotation(name.to_owned(), owner);
        if canonical.contains('.') || canonical == "object" {
            canonical
        } else {
            format!("{}.{}", self.module_name, canonical)
        }
    }

    fn unsupported(&mut self, node: Node<'_>, code: &str, message: &str) {
        let (line, column) = syntax::location(node);
        self.diagnostics.push(StubDiagnostic::new(
            code,
            message,
            Some(self.path.to_owned()),
            Some(line),
            Some(column),
        ));
    }

    fn docstring(&mut self, node: Node<'_>) -> Option<String> {
        match module_docstring(node, self.source) {
            Ok(docstring) => docstring,
            Err(node) => {
                self.unsupported(
                    node,
                    "unsupported_string_literal",
                    "docstring uses an unsupported string form or escape",
                );
                None
            }
        }
    }
}

fn accessor_parameter_kinds(function: Node<'_>, source: &str) -> Option<Vec<ParameterKindIr>> {
    let parameters = syntax::field(function, "parameters")?;
    let children = syntax::named_children(parameters);
    let slash = children
        .iter()
        .position(|child| child.kind() == "positional_separator");
    let star = children
        .iter()
        .position(|child| child.kind() == "keyword_separator");
    let mut kinds = Vec::new();
    let mut after_var_positional = false;
    for (index, child) in children.into_iter().enumerate() {
        let keyword_only = after_var_positional || star.is_some_and(|star| index > star);
        let positional_only = slash.is_some_and(|slash| index < slash);
        let kind = match child.kind() {
            "keyword_separator" | "positional_separator" => continue,
            "typed_default_parameter" | "default_parameter" | "identifier" => {
                if keyword_only {
                    ParameterKindIr::KeywordOnly
                } else if positional_only {
                    ParameterKindIr::PositionalOnly
                } else {
                    ParameterKindIr::PositionalOrKeyword
                }
            }
            "typed_parameter" => {
                let pattern = syntax::named_children(child)
                    .into_iter()
                    .find(|item| item.kind() != "type")?;
                parameter_pattern(syntax::text(pattern, source), keyword_only, positional_only).1
            }
            "list_splat_pattern" | "dictionary_splat_pattern" => {
                parameter_pattern(syntax::text(child, source), keyword_only, positional_only).1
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
struct DecoratorSet {
    overload: bool,
    class_method: bool,
    static_method: bool,
    property: bool,
    setter: Option<String>,
}

impl DecoratorSet {
    fn method_kind(&self, function: Node<'_>, source: &str) -> Option<MethodKindIr> {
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

fn module_docstring<'tree>(node: Node<'tree>, source: &str) -> Result<Option<String>, Node<'tree>> {
    let body = if node.kind() == "module" || node.kind() == "block" {
        node
    } else {
        let Some(body) = syntax::field(node, "body") else {
            return Ok(None);
        };
        body
    };
    let Some(first) = syntax::named_children(body).into_iter().next() else {
        return Ok(None);
    };
    if first.kind() != "expression_statement" {
        return Ok(None);
    }
    let Some(expression) = syntax::named_children(first).into_iter().next() else {
        return Ok(None);
    };
    if !matches!(expression.kind(), "string" | "concatenated_string") {
        return Ok(None);
    }
    syntax::decode_annotation_checked(expression, source)
        .map(Some)
        .ok_or(expression)
}

fn literal_string_sequence(node: Option<Node<'_>>, source: &str) -> Option<Vec<String>> {
    let node = node?;
    if !matches!(node.kind(), "list" | "tuple") {
        return None;
    }
    let mut result = Vec::new();
    let mut distinct = BTreeSet::new();
    for child in syntax::named_children(node) {
        if child.kind() != "string" {
            return None;
        }
        let name = syntax::decode_annotation_checked(child, source)?;
        if distinct.insert(name.clone()) {
            result.push(name);
        }
    }
    Some(result)
}

fn collect_module_aliases(
    root: Node<'_>,
    source: &str,
    profile: &StubTargetProfile,
    aliases: &mut BTreeMap<String, String>,
    diagnostics: &mut StubDiagnostics,
    path: &str,
) {
    let mut pending = syntax::named_children(root);
    while let Some(node) = pending.pop() {
        if matches!(
            node.kind(),
            "class_definition" | "function_definition" | "decorated_definition"
        ) {
            continue;
        }
        if node.kind() == "if_statement" {
            if let Some(body) = selected_branch(node, source, profile) {
                pending.extend(syntax::named_children(body).into_iter().rev());
            }
            continue;
        }
        if node.kind() == "block" {
            pending.extend(syntax::named_children(node).into_iter().rev());
            continue;
        }
        if node.kind() == "type_alias_statement" {
            let children = syntax::named_children(node);
            if children.len() >= 2 {
                insert_type_alias(
                    aliases,
                    syntax::text(children[0], source),
                    syntax::text(*children.last().unwrap(), source),
                    diagnostics,
                    path,
                    node,
                );
            }
        } else if node.kind() == "expression_statement" {
            let assignment = syntax::named_children(node)
                .into_iter()
                .find(|child| child.kind() == "assignment");
            if let Some(assignment) = assignment {
                let left = syntax::field(assignment, "left");
                let right = syntax::field(assignment, "right");
                let annotation = syntax::field(assignment, "type");
                if left.is_some_and(|left| left.kind() == "identifier")
                    && annotation.is_some_and(|annotation| {
                        syntax::text(annotation, source).contains("TypeAlias")
                    })
                {
                    if let (Some(left), Some(right)) = (left, right) {
                        insert_type_alias(
                            aliases,
                            syntax::text(left, source),
                            syntax::text(right, source),
                            diagnostics,
                            path,
                            assignment,
                        );
                    }
                }
            }
        }
    }
    let mut graph = BTreeMap::new();
    for (name, value) in aliases.iter() {
        graph.insert(name.clone(), referenced_aliases(value, aliases));
    }
    for cycle in alias_cycles(&graph) {
        diagnostics.push(StubDiagnostic::new(
            "alias_cycle",
            format!("type alias cycle includes {}", cycle.join(" -> ")),
            Some(path.to_owned()),
            None,
            None,
        ));
    }
}

fn referenced_aliases(value: &str, aliases: &BTreeMap<String, String>) -> Vec<String> {
    let mut references = BTreeSet::new();
    let mut token = String::new();
    for character in value.chars().chain(std::iter::once(' ')) {
        if character == '_' || character.is_alphanumeric() {
            token.push(character);
        } else if !token.is_empty() {
            if aliases.contains_key(&token) {
                references.insert(std::mem::take(&mut token));
            } else {
                token.clear();
            }
        }
    }
    references.into_iter().collect()
}

fn collect_module_bindings<'tree>(
    root: Node<'tree>,
    source: &str,
    profile: &StubTargetProfile,
) -> Vec<(String, Node<'tree>)> {
    let mut bindings = BTreeMap::<String, Node<'tree>>::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.kind() == "if_statement" {
            if let Some(body) = selected_branch(node, source, profile) {
                pending.push(body);
            }
            continue;
        }
        if node.kind() == "block" || node.kind() == "module" {
            pending.extend(syntax::named_children(node).into_iter().rev());
            continue;
        }
        if matches!(
            node.kind(),
            "class_definition" | "function_definition" | "decorated_definition"
        ) {
            if let Some(name) =
                syntax::declaration(node).and_then(|declaration| syntax::field(declaration, "name"))
            {
                bindings.insert(syntax::text(name, source).to_owned(), node);
            }
            continue;
        }
        if node.kind() == "expression_statement" {
            let assignment = syntax::named_children(node)
                .into_iter()
                .find(|child| child.kind() == "assignment");
            if let Some(assignment) = assignment {
                let type_alias = syntax::field(assignment, "type").is_some_and(|annotation| {
                    syntax::text(annotation, source).contains("TypeAlias")
                });
                if !type_alias {
                    if let Some(name) =
                        syntax::field(assignment, "left").filter(|left| left.kind() == "identifier")
                    {
                        bindings.insert(syntax::text(name, source).to_owned(), node);
                    }
                }
            }
        }
    }
    bindings.into_iter().collect()
}

fn collect_module_definition_collisions<'tree>(
    root: Node<'tree>,
    source: &str,
    profile: &StubTargetProfile,
) -> BTreeMap<String, (Node<'tree>, bool)> {
    let mut definitions = BTreeMap::<String, (usize, usize, bool, Node<'tree>)>::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "if_statement" => {
                if let Some(body) = selected_branch(node, source, profile) {
                    pending.push(body);
                }
            }
            "module" | "block" => {
                pending.extend(syntax::named_children(node).into_iter().rev());
            }
            "class_definition" | "function_definition" | "decorated_definition" => {
                let Some(declaration) = syntax::declaration(node) else {
                    continue;
                };
                let Some(name) = syntax::field(declaration, "name") else {
                    continue;
                };
                let name = syntax::text(name, source).to_owned();
                let is_overload = declaration.kind() == "function_definition"
                    && syntax::decorators(node).iter().any(|decorator| {
                        matches!(
                            syntax::text(*decorator, source)
                                .trim()
                                .trim_start_matches('@'),
                            "overload" | "typing.overload" | "typing_extensions.overload"
                        )
                    });
                let is_property = declaration.kind() == "function_definition"
                    && syntax::decorators(node).iter().any(|decorator| {
                        matches!(
                            syntax::text(*decorator, source)
                                .trim()
                                .trim_start_matches('@'),
                            "property" | "builtins.property"
                        ) || syntax::text(*decorator, source)
                            .trim()
                            .trim_start_matches('@')
                            .ends_with(".setter")
                    });
                if is_property {
                    continue;
                }
                let entry = definitions.entry(name).or_insert((0, 0, false, node));
                if is_overload {
                    entry.2 = true;
                } else if declaration.kind() == "function_definition" {
                    entry.0 += 1;
                } else {
                    entry.1 += 1;
                }
            }
            "expression_statement" => {
                let Some(assignment) = syntax::named_children(node)
                    .into_iter()
                    .find(|child| child.kind() == "assignment")
                else {
                    continue;
                };
                if syntax::field(assignment, "type").is_some_and(|annotation| {
                    syntax::text(annotation, source).contains("TypeAlias")
                }) {
                    continue;
                }
                let Some(name) =
                    syntax::field(assignment, "left").filter(|left| left.kind() == "identifier")
                else {
                    continue;
                };
                let name = syntax::text(name, source);
                if name == "__all__" {
                    continue;
                }
                let entry = definitions
                    .entry(name.to_owned())
                    .or_insert((0, 0, false, node));
                entry.1 += 1;
            }
            _ => {}
        }
    }
    definitions
        .into_iter()
        .filter_map(|(name, (functions, other_definitions, overloaded, node))| {
            let duplicate_functions = functions > 1;
            let conflicting_non_function =
                other_definitions > 0 && (functions > 0 || other_definitions > 1);
            (duplicate_functions || conflicting_non_function)
                .then_some((name, (node, overloaded && other_definitions > 0)))
        })
        .collect()
}

fn insert_type_alias(
    aliases: &mut BTreeMap<String, String>,
    name: &str,
    target: &str,
    diagnostics: &mut StubDiagnostics,
    path: &str,
    node: Node<'_>,
) {
    if !is_identifier(name) {
        let (line, column) = syntax::location(node);
        diagnostics.push(StubDiagnostic::new(
            "unsupported_alias_name",
            format!("type alias name '{name}' is outside the supported identifier subset"),
            Some(path.to_owned()),
            Some(line),
            Some(column),
        ));
        return;
    }
    if let Some(previous) = aliases.get(name) {
        if previous != target {
            let (line, column) = syntax::location(node);
            diagnostics.push(StubDiagnostic::new(
                "ambiguous_alias",
                format!("type alias '{name}' has conflicting definitions; the first binding was retained"),
                Some(path.to_owned()),
                Some(line),
                Some(column),
            ));
        }
    } else {
        aliases.insert(name.to_owned(), target.to_owned());
    }
}

struct ImportContext<'a> {
    module: &'a str,
    package: bool,
    profile: &'a StubTargetProfile,
}

fn collect_module_import_bindings(
    root: Node<'_>,
    source: &str,
    profile: &StubTargetProfile,
) -> BTreeSet<String> {
    let mut bindings = BTreeSet::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "if_statement" => {
                if let Some(body) = selected_branch(node, source, profile) {
                    pending.push(body);
                }
            }
            "module" | "block" => {
                pending.extend(syntax::named_children(node));
            }
            "import_from_statement" | "import_statement" => {
                bindings.extend(imported_binding_names(node, source));
            }
            "decorated_definition" | "class_definition" | "function_definition" => {}
            _ => {}
        }
    }
    bindings
}

fn imported_binding_names(node: Node<'_>, source: &str) -> BTreeSet<String> {
    let module_name = syntax::field(node, "module_name");
    let module_range = module_name.map(|module| module.byte_range());
    let mut bindings = BTreeSet::new();
    for child in syntax::named_children(node) {
        if module_range == Some(child.byte_range()) || child.kind() == "relative_import" {
            continue;
        }
        match child.kind() {
            "wildcard_import" => {
                bindings.insert("*".to_owned());
            }
            "aliased_import" => {
                let name = syntax::field(child, "alias")
                    .or_else(|| syntax::field(child, "name"))
                    .map(|name| syntax::text(name, source))
                    .unwrap_or("");
                if !name.is_empty() {
                    let binding = if node.kind() == "import_statement"
                        && syntax::field(child, "alias").is_none()
                    {
                        name.split('.').next().unwrap_or(name)
                    } else {
                        name
                    };
                    bindings.insert(binding.to_owned());
                }
            }
            "dotted_name" => {
                let name = syntax::text(child, source);
                let binding = if node.kind() == "import_statement" {
                    name.split('.').next().unwrap_or(name)
                } else {
                    name.rsplit('.').next().unwrap_or(name)
                };
                if !binding.is_empty() {
                    bindings.insert(binding.to_owned());
                }
            }
            "identifier" if node.kind() == "import_from_statement" => {
                bindings.insert(syntax::text(child, source).to_owned());
            }
            _ => {}
        }
    }
    bindings
}

fn collect_imports(
    root: Node<'_>,
    source: &str,
    context: ImportContext<'_>,
    imports: &mut BTreeMap<String, String>,
    module_aliases: &mut BTreeSet<String>,
    diagnostics: &mut StubDiagnostics,
    path: &str,
) {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if matches!(node.kind(), "class_definition" | "decorated_definition") {
            continue;
        }
        if node.kind() == "if_statement" {
            if let Some(body) = selected_branch(node, source, context.profile) {
                pending.push(body);
            }
            continue;
        }
        if node.kind() == "import_from_statement" {
            let module_node = syntax::field(node, "module_name");
            let imported_names = import_items(node, module_node);
            if let Some(wildcard) = imported_names
                .iter()
                .copied()
                .find(|child| child.kind() == "wildcard_import")
            {
                let (line, column) = syntax::location(wildcard);
                diagnostics.push(StubDiagnostic::new(
                    "unsupported_star_import",
                    "star imports are not represented by static stub acquisition",
                    Some(path.to_owned()),
                    Some(line),
                    Some(column),
                ));
            }
            let from = module_node
                .map(|node| syntax::text(node, source).trim())
                .unwrap_or("");
            if matches!(
                from,
                "typing"
                    | "typing_extensions"
                    | "collections.abc"
                    | "collections"
                    | "enum"
                    | "sys"
                    | "os"
            ) {
                for child in imported_names.iter().copied() {
                    if child.kind() == "aliased_import" {
                        let name = syntax::field(child, "name")
                            .map(|name| syntax::text(name, source))
                            .unwrap_or("");
                        let alias = syntax::field(child, "alias")
                            .map(|alias| syntax::text(alias, source))
                            .unwrap_or(name);
                        if is_identifier(name) && is_identifier(alias) {
                            insert_import_alias(imports, alias, name, diagnostics, path, child);
                        }
                    } else if child.kind() == "dotted_name" {
                        let name = syntax::text(child, source);
                        insert_import_alias(imports, name, name, diagnostics, path, child);
                    }
                }
            } else if !from.is_empty() && !from.starts_with('.') {
                for child in imported_names.iter().copied() {
                    if child.kind() == "aliased_import" {
                        let name = syntax::field(child, "name")
                            .map(|name| syntax::text(name, source))
                            .unwrap_or("");
                        let alias = syntax::field(child, "alias")
                            .map(|alias| syntax::text(alias, source))
                            .unwrap_or(name);
                        insert_import_alias(
                            imports,
                            alias,
                            &format!("{from}.{name}"),
                            diagnostics,
                            path,
                            child,
                        );
                    } else if child.kind() == "dotted_name" {
                        let name = syntax::text(child, source);
                        insert_import_alias(
                            imports,
                            name,
                            &format!("{from}.{name}"),
                            diagnostics,
                            path,
                            child,
                        );
                    }
                }
            } else if let Some(base) =
                super::acquire::resolve_relative_import(context.module, context.package, from)
            {
                for child in imported_names.iter().copied() {
                    if child.kind() == "aliased_import" {
                        let name = syntax::field(child, "name")
                            .map(|name| syntax::text(name, source))
                            .unwrap_or("");
                        let alias = syntax::field(child, "alias")
                            .map(|alias| syntax::text(alias, source))
                            .unwrap_or(name);
                        insert_import_alias(
                            imports,
                            alias,
                            &format!("{base}.{name}"),
                            diagnostics,
                            path,
                            child,
                        );
                    } else if child.kind() == "dotted_name" {
                        let name = syntax::text(child, source);
                        insert_import_alias(
                            imports,
                            name,
                            &format!("{base}.{name}"),
                            diagnostics,
                            path,
                            child,
                        );
                    }
                }
            } else {
                diagnostics.push(StubDiagnostic::new(
                    "unresolved_import",
                    format!(
                        "cannot resolve import {from:?} from module {}",
                        context.module
                    ),
                    Some(path.to_owned()),
                    Some(syntax::location(node).0),
                    Some(syntax::location(node).1),
                ));
            }
        } else if node.kind() == "import_statement" {
            for child in syntax::named_children(node) {
                if child.kind() == "aliased_import" {
                    let name = syntax::field(child, "name")
                        .map(|name| syntax::text(name, source))
                        .unwrap_or("");
                    let alias = syntax::field(child, "alias")
                        .map(|alias| syntax::text(alias, source))
                        .unwrap_or_else(|| name.split('.').next().unwrap_or(name));
                    insert_import_alias(imports, alias, name, diagnostics, path, child);
                    module_aliases.insert(alias.to_owned());
                } else if child.kind() == "dotted_name" {
                    let name = syntax::text(child, source);
                    let alias = name.split('.').next().unwrap_or(name);
                    insert_import_alias(imports, alias, alias, diagnostics, path, child);
                    module_aliases.insert(alias.to_owned());
                }
            }
        }
        if node.kind() == "function_definition" {
            continue;
        }
        for child in syntax::named_children(node).into_iter().rev() {
            pending.push(child);
        }
    }
}

fn import_items<'tree>(node: Node<'tree>, module_name: Option<Node<'tree>>) -> Vec<Node<'tree>> {
    let module_range = module_name.map(|node| node.byte_range());
    syntax::named_children(node)
        .into_iter()
        .filter(|child| {
            module_range != Some(child.byte_range()) && child.kind() != "relative_import"
        })
        .collect()
}

fn insert_import_alias(
    imports: &mut BTreeMap<String, String>,
    alias: &str,
    origin: &str,
    diagnostics: &mut StubDiagnostics,
    path: &str,
    node: Node<'_>,
) {
    if !is_identifier(alias) {
        let (line, column) = syntax::location(node);
        diagnostics.push(StubDiagnostic::new(
            "unsupported_alias_name",
            format!("import alias '{alias}' is outside the supported identifier subset"),
            Some(path.to_owned()),
            Some(line),
            Some(column),
        ));
        return;
    }
    if let Some(previous) = imports.get(alias) {
        if previous != origin {
            let (line, column) = syntax::location(node);
            diagnostics.push(StubDiagnostic::new(
                "ambiguous_alias",
                format!("alias '{alias}' names both '{previous}' and '{origin}'; the first binding was retained"),
                Some(path.to_owned()),
                Some(line),
                Some(column),
            ));
        }
    } else {
        imports.insert(alias.to_owned(), origin.to_owned());
    }
}

fn alias_cycles(graph: &BTreeMap<String, Vec<String>>) -> Vec<Vec<String>> {
    let mut cycles = Vec::new();
    let mut colors = BTreeMap::<String, u8>::new();
    for start in graph.keys() {
        if colors.get(start).copied().unwrap_or_default() != 0 {
            continue;
        }
        colors.insert(start.clone(), 1);
        let mut stack = vec![(start.clone(), 0usize)];
        while let Some((current, edge_index)) = stack.last().cloned() {
            let edges = graph.get(&current).map(Vec::as_slice).unwrap_or(&[]);
            if edge_index >= edges.len() {
                colors.insert(current, 2);
                stack.pop();
                continue;
            }
            let next = edges[edge_index].clone();
            if let Some((_, next_edge_index)) = stack.last_mut() {
                *next_edge_index += 1;
            }
            match colors.get(&next).copied().unwrap_or_default() {
                0 if graph.contains_key(&next) => {
                    colors.insert(next.clone(), 1);
                    stack.push((next, 0));
                }
                1 => {
                    let cycle_start = stack
                        .iter()
                        .position(|(name, _)| name == &next)
                        .unwrap_or(0);
                    let mut cycle = stack[cycle_start..]
                        .iter()
                        .map(|(name, _)| name.clone())
                        .collect::<Vec<_>>();
                    cycle.push(next);
                    cycles.push(cycle);
                }
                _ => {}
            }
        }
    }
    cycles.sort();
    cycles.dedup();
    cycles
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
            if keyword_only {
                ParameterKindIr::KeywordOnly
            } else if positional_only {
                ParameterKindIr::PositionalOnly
            } else {
                ParameterKindIr::PositionalOrKeyword
            },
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

fn is_supported_base(name: &str) -> bool {
    matches!(
        name,
        "object" | "typing.Generic" | "Generic" | "enum.Enum" | "Enum"
    )
}

fn canonical_name(name: &str, imports: &BTreeMap<String, String>) -> String {
    imports
        .iter()
        .find_map(|(alias, target)| {
            name.strip_prefix(alias)
                .filter(|suffix| suffix.is_empty() || suffix.starts_with('.'))
                .map(|suffix| format!("{target}{suffix}"))
        })
        .unwrap_or_else(|| name.to_owned())
}

fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        })
}

fn replace_identifier_bounded(
    source: &str,
    identifier: &str,
    replacement: &str,
    max_output_bytes: usize,
) -> Option<String> {
    if identifier.is_empty() {
        return Some(source.to_owned());
    }
    let mut output_len = source.len();
    for (start, _) in source.match_indices(identifier) {
        let end = start.checked_add(identifier.len())?;
        let before = source[..start].chars().next_back();
        let after = source[end..].chars().next();
        let boundary = !before.is_some_and(is_identifier_continue)
            && !after.is_some_and(is_identifier_continue);
        if boundary {
            output_len = output_len
                .checked_sub(identifier.len())?
                .checked_add(replacement.len())?;
            if output_len > max_output_bytes {
                return None;
            }
        }
    }
    let mut result = String::with_capacity(output_len);
    let mut cursor = 0;
    for (start, _) in source.match_indices(identifier) {
        let end = start + identifier.len();
        let before = source[..start].chars().next_back();
        let after = source[end..].chars().next();
        let boundary = !before.is_some_and(is_identifier_continue)
            && !after.is_some_and(is_identifier_continue);
        if boundary {
            result.push_str(&source[cursor..start]);
            result.push_str(replacement);
            cursor = end;
        }
    }
    result.push_str(&source[cursor..]);
    debug_assert_eq!(result.len(), output_len);
    Some(result)
}

fn is_identifier_continue(character: char) -> bool {
    character == '_' || character.is_alphanumeric() || !character.is_ascii()
}

pub(super) fn selected_branch<'tree>(
    statement: Node<'tree>,
    source: &str,
    profile: &StubTargetProfile,
) -> Option<Node<'tree>> {
    if evaluate_guard(syntax::field(statement, "condition")?, source, profile)? {
        syntax::field(statement, "consequence")
    } else {
        for alternative in syntax::named_children(statement) {
            match alternative.kind() {
                "elif_clause" => {
                    let condition = syntax::field(alternative, "condition")?;
                    if evaluate_guard(condition, source, profile)? {
                        return syntax::field(alternative, "consequence");
                    }
                }
                "else_clause" => return syntax::field(alternative, "body"),
                _ => {}
            }
        }
        None
    }
}

fn evaluate_guard(node: Node<'_>, source: &str, profile: &StubTargetProfile) -> Option<bool> {
    let spelling = syntax::text(node, source).trim();
    match node.kind() {
        "true" => Some(true),
        "false" => Some(false),
        "identifier" => match spelling {
            "TYPE_CHECKING" | "typing.TYPE_CHECKING" => Some(true),
            _ => None,
        },
        "attribute" | "primary_expression" => match spelling {
            "TYPE_CHECKING" | "typing.TYPE_CHECKING" => Some(true),
            _ => None,
        },
        "not_operator" => {
            evaluate_guard(syntax::field(node, "argument")?, source, profile).map(|value| !value)
        }
        "boolean_operator" => {
            let left = evaluate_guard(syntax::field(node, "left")?, source, profile)?;
            let right = evaluate_guard(syntax::field(node, "right")?, source, profile)?;
            let operator = syntax::field(node, "operator")
                .map(|node| syntax::text(node, source))
                .unwrap_or("");
            match operator {
                "and" => Some(left && right),
                "or" => Some(left || right),
                _ => None,
            }
        }
        "comparison_operator" => compare_guard(node, source, profile),
        "parenthesized_expression" => syntax::named_children(node)
            .first()
            .copied()
            .and_then(|inner| evaluate_guard(inner, source, profile)),
        _ => match spelling {
            "True" => Some(true),
            "False" => Some(false),
            _ => None,
        },
    }
}

fn compare_guard(node: Node<'_>, source: &str, profile: &StubTargetProfile) -> Option<bool> {
    let children = syntax::named_children(node);
    if children.len() != 2 {
        return None;
    }
    let left = syntax::text(children[0], source).trim();
    let right = syntax::text(children[1], source).trim();
    let operator = (0..node.child_count())
        .filter_map(|index| {
            u32::try_from(index)
                .ok()
                .and_then(|index| node.child(index))
        })
        .find(|child| !child.is_named())
        .map(|child| syntax::text(child, source).trim())?;
    if left == "sys.platform" {
        let expected = parse_string_value(children[1], source)?;
        return compare_order(left, operator, &profile.platform, &expected);
    }
    if left == "sys.version_info" {
        let expected = parse_version(right)?;
        let actual = (profile.python_major, profile.python_minor);
        return compare_order(left, operator, &actual, &expected);
    }
    None
}

fn compare_order<T: Ord>(_: &str, operator: &str, left: &T, right: &T) -> Option<bool> {
    match operator {
        "==" => Some(left == right),
        "!=" | "<>" => Some(left != right),
        "<" => Some(left < right),
        "<=" => Some(left <= right),
        ">" => Some(left > right),
        ">=" => Some(left >= right),
        _ => None,
    }
}

fn parse_version(raw: &str) -> Option<(u8, u8)> {
    let inner = raw.strip_prefix('(')?.strip_suffix(')')?;
    let mut parts = inner
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty());
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor))
}

fn parse_string_value(node: Node<'_>, source: &str) -> Option<String> {
    matches!(node.kind(), "string" | "concatenated_string")
        .then(|| syntax::decode_annotation_checked(node, source))
        .flatten()
}
