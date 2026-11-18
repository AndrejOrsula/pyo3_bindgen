use super::super::super::diagnostics::StubDiagnostics;
use super::super::{AliasExpansionBudget, ModuleContext};
use super::{BTreeMap, BTreeSet, syntax};
use crate::stub::{StubTargetProfile, types};

#[test]
fn missing_class_name_diagnoses_without_mutating_class_state() {
    let parsed = syntax::ParsedStub::parse(
        "sample.pyi",
        "pass\nclass C(metaclass=Meta): ...\n".to_owned(),
        100,
        10,
    )
    .expect("valid statements");
    let node = syntax::named_children(parsed.root())[0];
    let mut module = types::empty_module("sample".to_owned(), false);
    let profile = StubTargetProfile::try_new(3, 12, "linux").expect("valid target");
    let mut diagnostics = StubDiagnostics::new(10_000);
    let mut overloads = Vec::new();
    let mut class_facts = BTreeMap::new();
    let mut alias_expansion = AliasExpansionBudget {
        remaining: 10_000,
        work_remaining: 10_000,
        exceeded: false,
    };
    let aliases = BTreeMap::from([("Value".to_owned(), "int".to_owned())]);
    let mut context = ModuleContext {
        module: &mut module,
        module_name: "sample",
        source: &parsed.source,
        path: "sample.pyi",
        profile: &profile,
        aliases: aliases.clone(),
        imports: BTreeMap::new(),
        module_aliases: BTreeSet::new(),
        shadowed_bindings: BTreeSet::new(),
        diagnostics: &mut diagnostics,
        overloads: &mut overloads,
        alias_expansion: &mut alias_expansion,
        top_overloads: BTreeMap::new(),
        class_facts: &mut class_facts,
        class_slots: BTreeMap::new(),
        function_slots: BTreeMap::new(),
    };
    context.lower_class(node, node);
    assert_eq!(context.module.classes, Vec::<crate::ClassIr>::new());
    assert!(context.class_facts.is_empty());
    assert!(context.class_slots.is_empty());
    assert_eq!(context.aliases, aliases);
    // Valid class syntax always has a body. A keyword argument supplies a named node
    // without a body to pin the lowerer's defensive behavior independently of parsing.
    let declaration = syntax::named_children(parsed.root())[1];
    let superclasses = syntax::field(declaration, "superclasses").expect("class header");
    let named_without_body = syntax::named_children(superclasses)[0];
    context.lower_class(named_without_body, named_without_body);
    assert_eq!(
        context.module.classes,
        [crate::ClassIr {
            name: "sample.metaclass".to_owned(),
            base_classes: Vec::new(),
            docstring: None,
            methods: Vec::new(),
            properties: Vec::new(),
        }]
    );
    assert_eq!(context.aliases, aliases);
    assert_eq!(overloads, Vec::<crate::StubOverload>::new());
    let diagnostics = diagnostics.into_vec();
    assert_eq!(diagnostics.len(), 1);
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.code(), "invalid_class");
    assert_eq!(diagnostic.message(), "class name is missing");
    assert_eq!(diagnostic.path(), Some("sample.pyi"));
    assert_eq!(diagnostic.line(), Some(1));
    assert_eq!(diagnostic.column(), Some(1));
}
