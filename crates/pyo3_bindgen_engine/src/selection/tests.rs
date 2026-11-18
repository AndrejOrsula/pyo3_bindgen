use super::*;
use std::collections::BTreeSet;

use EdgeKind::{Alias, Ancestor, InheritedMember, Owner, ScopeMember, TypeReference};
use Extent::{Structure, Surface};

fn node(symbol: &str, edges: &[(EdgeKind, &str)]) -> Node {
    Node {
        symbol: symbol.to_owned(),
        enabled: true,
        edges: edges
            .iter()
            .map(|(kind, target)| Edge {
                kind: *kind,
                target: (*target).to_owned(),
            })
            .collect(),
    }
}

fn disabled(symbol: &str) -> Node {
    Node {
        enabled: false,
        ..node(symbol, &[])
    }
}

fn choose(graph: &Graph, roots: &[&str], policy: ReferencedTypes) -> Selection {
    graph
        .select(
            roots.iter().map(|name| (*name).to_owned()).collect(),
            policy,
        )
        .unwrap()
}

fn retained(selection: &Selection) -> Vec<(&str, Extent)> {
    selection
        .retained
        .iter()
        .map(|(symbol, extent)| (symbol.as_str(), *extent))
        .collect()
}

fn chain(selection: &Selection, symbol: &str) -> Vec<(String, Extent, &'static str)> {
    selection
        .reason_chain(symbol)
        .unwrap()
        .into_iter()
        .map(|(visit, cause)| {
            (
                visit.symbol,
                visit.extent,
                match cause {
                    Cause::Root => "root",
                    Cause::Dependency { kind, .. } => kind.code(),
                },
            )
        })
        .collect()
}

fn diamond() -> Vec<Node> {
    vec![
        node(
            "pkg",
            &[
                (ScopeMember, "pkg.A"),
                (ScopeMember, "pkg.B"),
                (ScopeMember, "pkg.C"),
                (ScopeMember, "pkg.D"),
            ],
        ),
        node(
            "pkg.A",
            &[
                (Owner, "pkg"),
                (ScopeMember, "pkg.A.call"),
                (ScopeMember, "pkg.A.other"),
            ],
        ),
        node("pkg.A.call", &[(Owner, "pkg.A")]),
        node("pkg.A.other", &[(Owner, "pkg.A")]),
        node(
            "pkg.B",
            &[
                (Owner, "pkg"),
                (Ancestor, "pkg.A"),
                (ScopeMember, "pkg.B.call"),
                (ScopeMember, "pkg.B.other"),
            ],
        ),
        node(
            "pkg.B.call",
            &[(Owner, "pkg.B"), (InheritedMember, "pkg.A.call")],
        ),
        node(
            "pkg.B.other",
            &[(Owner, "pkg.B"), (InheritedMember, "pkg.A.other")],
        ),
        node(
            "pkg.C",
            &[
                (Owner, "pkg"),
                (Ancestor, "pkg.A"),
                (ScopeMember, "pkg.C.call"),
                (ScopeMember, "pkg.C.other"),
            ],
        ),
        node(
            "pkg.C.call",
            &[(Owner, "pkg.C"), (InheritedMember, "pkg.A.call")],
        ),
        node(
            "pkg.C.other",
            &[(Owner, "pkg.C"), (InheritedMember, "pkg.A.other")],
        ),
        node(
            "pkg.D",
            &[
                (Owner, "pkg"),
                (Ancestor, "pkg.B"),
                (Ancestor, "pkg.C"),
                (ScopeMember, "pkg.D.call"),
                (ScopeMember, "pkg.D.other"),
                (ScopeMember, "pkg.D.own"),
            ],
        ),
        node(
            "pkg.D.call",
            &[(Owner, "pkg.D"), (InheritedMember, "pkg.A.call")],
        ),
        node(
            "pkg.D.other",
            &[(Owner, "pkg.D"), (InheritedMember, "pkg.A.other")],
        ),
        node("pkg.D.own", &[(Owner, "pkg.D")]),
    ]
}

#[test]
fn empty_roots_do_not_silently_select_everything() {
    let graph = Graph::try_new(Vec::new()).unwrap();
    assert_eq!(
        graph.select(Vec::new(), ReferencedTypes::Include),
        Err(SelectionError::NoRoots)
    );
}

#[test]
fn one_member_retains_owners_diamond_ancestors_and_the_inherited_winner_only() {
    let graph = Graph::try_new(diamond()).unwrap();
    let selection = choose(&graph, &["pkg.D.call"], ReferencedTypes::Include);
    assert_eq!(
        retained(&selection),
        vec![
            ("pkg", Structure),
            ("pkg.A", Structure),
            ("pkg.A.call", Surface),
            ("pkg.B", Structure),
            ("pkg.C", Structure),
            ("pkg.D", Structure),
            ("pkg.D.call", Surface),
        ]
    );
    assert_eq!(
        chain(&selection, "pkg.C"),
        vec![
            ("pkg.D.call".to_owned(), Surface, "root"),
            ("pkg.D".to_owned(), Structure, "owner"),
            ("pkg.C".to_owned(), Structure, "ancestor"),
        ]
    );
    assert_eq!(
        chain(&selection, "pkg.A.call"),
        vec![
            ("pkg.D.call".to_owned(), Surface, "root"),
            ("pkg.A.call".to_owned(), Surface, "inherited_member"),
        ]
    );
    assert!(selection.reason_chain("pkg.A.other").is_none());
    assert!(selection.fallbacks.is_empty());
}

#[test]
fn class_and_module_roots_expand_their_available_surfaces() {
    let mut nodes = diamond();
    nodes.push(disabled("pkg.disabled"));
    nodes[0].edges.push(Edge {
        kind: ScopeMember,
        target: "pkg.disabled".to_owned(),
    });
    let graph = Graph::try_new(nodes).unwrap();
    let class = choose(&graph, &["pkg.D"], ReferencedTypes::Include);
    assert_eq!(
        retained(&class),
        vec![
            ("pkg", Structure),
            ("pkg.A", Structure),
            ("pkg.A.call", Surface),
            ("pkg.A.other", Surface),
            ("pkg.B", Structure),
            ("pkg.C", Structure),
            ("pkg.D", Surface),
            ("pkg.D.call", Surface),
            ("pkg.D.other", Surface),
            ("pkg.D.own", Surface),
        ]
    );
    let module = choose(&graph, &["pkg"], ReferencedTypes::Include);
    assert_eq!(
        retained(&module),
        vec![
            ("pkg", Surface),
            ("pkg.A", Surface),
            ("pkg.A.call", Surface),
            ("pkg.A.other", Surface),
            ("pkg.B", Surface),
            ("pkg.B.call", Surface),
            ("pkg.B.other", Surface),
            ("pkg.C", Surface),
            ("pkg.C.call", Surface),
            ("pkg.C.other", Surface),
            ("pkg.D", Surface),
            ("pkg.D.call", Surface),
            ("pkg.D.other", Surface),
            ("pkg.D.own", Surface),
        ]
    );
    assert!(!module.retained.contains_key("pkg.disabled"));
}

#[test]
fn aliases_propagate_extent_across_modules_without_expanding_structural_owners() {
    let graph = Graph::try_new(vec![
        node(
            "api",
            &[(ScopeMember, "api.public"), (ScopeMember, "api.unrelated")],
        ),
        node("api.public", &[(Owner, "api"), (Alias, "middle.exposed")]),
        node("api.unrelated", &[(Owner, "api")]),
        node("middle", &[(ScopeMember, "middle.exposed")]),
        node(
            "middle.exposed",
            &[(Owner, "middle"), (Alias, "backend.Widget")],
        ),
        node(
            "backend",
            &[
                (ScopeMember, "backend.Widget"),
                (ScopeMember, "backend.unrelated"),
            ],
        ),
        node(
            "backend.Widget",
            &[(Owner, "backend"), (ScopeMember, "backend.Widget.call")],
        ),
        node("backend.Widget.call", &[(Owner, "backend.Widget")]),
        node("backend.unrelated", &[(Owner, "backend")]),
    ])
    .unwrap();
    let selection = choose(&graph, &["api.public"], ReferencedTypes::Include);
    assert_eq!(
        retained(&selection),
        vec![
            ("api", Structure),
            ("api.public", Surface),
            ("backend", Structure),
            ("backend.Widget", Surface),
            ("backend.Widget.call", Surface),
            ("middle", Structure),
            ("middle.exposed", Surface),
        ]
    );
    assert_eq!(
        chain(&selection, "backend.Widget.call"),
        vec![
            ("api.public".to_owned(), Surface, "root"),
            ("middle.exposed".to_owned(), Surface, "alias"),
            ("backend.Widget".to_owned(), Surface, "alias"),
            ("backend.Widget.call".to_owned(), Surface, "scope_member"),
        ]
    );
}

#[test]
fn referenced_alias_keeps_the_target_structural_without_expanding_its_methods() {
    let graph = Graph::try_new(vec![
        node("api", &[]),
        node("api.run", &[(Owner, "api"), (TypeReference, "api.Widget")]),
        node("api.Widget", &[(Owner, "api"), (Alias, "backend.Widget")]),
        node("backend", &[(ScopeMember, "backend.Widget")]),
        node(
            "backend.Widget",
            &[
                (Owner, "backend"),
                (ScopeMember, "backend.Widget.unrelated"),
            ],
        ),
        node("backend.Widget.unrelated", &[(Owner, "backend.Widget")]),
    ])
    .unwrap();
    let selection = choose(&graph, &["api.run"], ReferencedTypes::Include);
    assert_eq!(
        retained(&selection),
        vec![
            ("api", Structure),
            ("api.Widget", Structure),
            ("api.run", Surface),
            ("backend", Structure),
            ("backend.Widget", Structure),
        ]
    );
    assert_eq!(
        chain(&selection, "backend.Widget"),
        vec![
            ("api.run".to_owned(), Surface, "root"),
            ("api.Widget".to_owned(), Structure, "type_reference"),
            ("backend.Widget".to_owned(), Structure, "alias"),
        ]
    );
}

#[test]
fn a_later_surface_request_upgrades_structure_and_has_its_own_finite_witness() {
    let graph = Graph::try_new(vec![
        node("pkg", &[]),
        node(
            "pkg.C",
            &[
                (Owner, "pkg"),
                (ScopeMember, "pkg.C.call"),
                (ScopeMember, "pkg.C.other"),
            ],
        ),
        node("pkg.C.call", &[(Owner, "pkg.C")]),
        node("pkg.C.other", &[(Owner, "pkg.C")]),
        node("pkg.alias", &[(Alias, "pkg.C"), (Owner, "pkg")]),
        node("pkg.expose", &[(Alias, "pkg.alias"), (Owner, "pkg")]),
    ])
    .unwrap();
    let selection = choose(
        &graph,
        &["pkg.C.call", "pkg.expose"],
        ReferencedTypes::Include,
    );
    assert_eq!(selection.retained["pkg.C"], Surface);
    assert!(selection.causes.contains_key(&Visit {
        symbol: "pkg.C".to_owned(),
        extent: Structure
    }));
    assert!(selection.causes.contains_key(&Visit {
        symbol: "pkg.C".to_owned(),
        extent: Surface
    }));
    assert_eq!(
        chain(&selection, "pkg.C.other"),
        vec![
            ("pkg.expose".to_owned(), Surface, "root"),
            ("pkg.alias".to_owned(), Surface, "alias"),
            ("pkg.C".to_owned(), Surface, "alias"),
            ("pkg.C.other".to_owned(), Surface, "scope_member"),
        ]
    );
    assert_eq!(
        chain(&selection, "pkg.C.call"),
        vec![("pkg.C.call".to_owned(), Surface, "root")]
    );
}

fn references() -> Vec<Node> {
    vec![
        node("pkg", &[]),
        node(
            "pkg.run",
            &[
                (Owner, "pkg"),
                (TypeReference, "pkg.Widget"),
                (TypeReference, "pkg.Hidden"),
            ],
        ),
        node(
            "pkg.Widget",
            &[(Owner, "pkg"), (ScopeMember, "pkg.Widget.call")],
        ),
        node("pkg.Widget.call", &[(Owner, "pkg.Widget")]),
        node(
            "pkg.Derived",
            &[
                (Owner, "pkg"),
                (Ancestor, "pkg.Widget"),
                (ScopeMember, "pkg.Derived.call"),
            ],
        ),
        node("pkg.Derived.call", &[(Owner, "pkg.Derived")]),
        disabled("pkg.Hidden"),
    ]
}

#[test]
fn type_inclusion_retains_structure_and_never_overrides_disabled_configuration() {
    let graph = Graph::try_new(references()).unwrap();
    assert_eq!(
        graph.select(vec!["pkg.run".to_owned()], ReferencedTypes::Include),
        Err(SelectionError::DisabledDependency {
            source: "pkg.run".to_owned(),
            target: "pkg.Hidden".to_owned(),
            kind: TypeReference,
        })
    );
    let mut nodes = references();
    nodes.last_mut().unwrap().enabled = true;
    let graph = Graph::try_new(nodes).unwrap();
    let selection = choose(&graph, &["pkg.run"], ReferencedTypes::Include);
    assert_eq!(
        retained(&selection),
        vec![
            ("pkg", Structure),
            ("pkg.Hidden", Structure),
            ("pkg.Widget", Structure),
            ("pkg.run", Surface)
        ]
    );
    assert_eq!(
        chain(&selection, "pkg.Widget"),
        vec![
            ("pkg.run".to_owned(), Surface, "root"),
            ("pkg.Widget".to_owned(), Structure, "type_reference"),
        ]
    );
    assert!(selection.fallbacks.is_empty());
}

#[test]
fn dynamic_fallbacks_are_reconciled_after_other_roots_and_mandatory_edges() {
    let graph = Graph::try_new(references()).unwrap();
    let alone = choose(&graph, &["pkg.run"], ReferencedTypes::Dynamic);
    assert_eq!(
        retained(&alone),
        vec![("pkg", Structure), ("pkg.run", Surface)]
    );
    assert_eq!(
        alone.fallbacks,
        BTreeSet::from([
            Fallback {
                source: "pkg.run".to_owned(),
                target: "pkg.Hidden".to_owned(),
                reason: FallbackReason::Disabled
            },
            Fallback {
                source: "pkg.run".to_owned(),
                target: "pkg.Widget".to_owned(),
                reason: FallbackReason::NotSelected
            },
        ])
    );
    for extra in ["pkg.Widget", "pkg.Derived.call"] {
        let selection = choose(&graph, &["pkg.run", extra], ReferencedTypes::Dynamic);
        assert_eq!(
            selection.fallbacks,
            BTreeSet::from([Fallback {
                source: "pkg.run".to_owned(),
                target: "pkg.Hidden".to_owned(),
                reason: FallbackReason::Disabled
            },])
        );
        assert_eq!(
            selection.retained["pkg.Widget"],
            if extra == "pkg.Widget" {
                Surface
            } else {
                Structure
            }
        );
    }
}

#[test]
fn cycles_terminate_without_cyclic_reason_chains_or_alias_resolvability_claims() {
    // This is an abstract dependency graph. Actual alias resolvability remains the adapter's job.
    let graph = Graph::try_new(vec![
        node("cycle.A", &[(Alias, "cycle.B")]),
        node("cycle.B", &[(Alias, "cycle.C")]),
        node("cycle.C", &[(Alias, "cycle.A"), (TypeReference, "cycle.T")]),
        node("cycle.T", &[(TypeReference, "cycle.A")]),
    ])
    .unwrap();
    let selection = choose(&graph, &["cycle.A"], ReferencedTypes::Include);
    assert_eq!(
        retained(&selection),
        vec![
            ("cycle.A", Surface),
            ("cycle.B", Surface),
            ("cycle.C", Surface),
            ("cycle.T", Structure)
        ]
    );
    assert!(selection.causes.len() <= 2 * graph.nodes.len());
    assert_eq!(
        chain(&selection, "cycle.C"),
        vec![
            ("cycle.A".to_owned(), Surface, "root"),
            ("cycle.B".to_owned(), Surface, "alias"),
            ("cycle.C".to_owned(), Surface, "alias"),
        ]
    );
    for symbol in selection.retained.keys() {
        let witness = selection.reason_chain(symbol).unwrap();
        let states: BTreeSet<_> = witness.iter().map(|(visit, _)| visit).collect();
        assert_eq!(states.len(), witness.len());
        assert!(matches!(witness[0].1, Cause::Root));
    }
}

#[test]
fn root_errors_and_disabled_mandatory_edges_have_deterministic_precedence() {
    let graph = Graph::try_new(vec![node("enabled", &[]), disabled("disabled")]).unwrap();
    for roots in [vec!["enabled", "missing"], vec!["missing", "enabled"]] {
        assert_eq!(
            graph.select(
                roots.into_iter().map(str::to_owned).collect(),
                ReferencedTypes::Dynamic
            ),
            Err(SelectionError::MissingRoot("missing".to_owned()))
        );
    }
    for roots in [vec!["missing", "disabled"], vec!["disabled", "missing"]] {
        assert_eq!(
            graph.select(
                roots.into_iter().map(str::to_owned).collect(),
                ReferencedTypes::Include
            ),
            Err(SelectionError::DisabledRoot("disabled".to_owned()))
        );
    }
    for kind in [Alias, Ancestor, InheritedMember, Owner] {
        let graph = Graph::try_new(vec![
            node("source", &[(kind, "disabled")]),
            disabled("disabled"),
        ])
        .unwrap();
        for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
            assert_eq!(
                graph.select(vec!["source".to_owned()], policy),
                Err(SelectionError::DisabledDependency {
                    source: "source".to_owned(),
                    target: "disabled".to_owned(),
                    kind
                })
            );
        }
    }
}

#[test]
fn malformed_duplicate_and_dangling_inventories_are_rejected_before_traversal() {
    for symbol in [
        "",
        ".leading",
        "trailing.",
        "empty..segment",
        "rust::path",
        "nul\0byte",
    ] {
        assert_eq!(
            Graph::try_new(vec![node(symbol, &[])]).unwrap_err(),
            SelectionError::InvalidSymbol(symbol.to_owned())
        );
    }
    let duplicate = vec![
        node("z", &[]),
        node("a", &[]),
        node("z", &[]),
        node("a", &[]),
    ];
    for nodes in [duplicate.clone(), duplicate.into_iter().rev().collect()] {
        assert_eq!(
            Graph::try_new(nodes).unwrap_err(),
            SelectionError::DuplicateSymbol("a".to_owned())
        );
    }
    let dangling = vec![
        node("z", &[(Owner, "absent_z")]),
        node("a", &[(TypeReference, "absent_a")]),
    ];
    for nodes in [dangling.clone(), dangling.into_iter().rev().collect()] {
        assert_eq!(
            Graph::try_new(nodes).unwrap_err(),
            SelectionError::DanglingEdge {
                source: "a".to_owned(),
                target: "absent_a".to_owned(),
                kind: TypeReference
            }
        );
    }
}

#[test]
fn exact_python_spellings_do_not_collapse_through_rust_identifier_sanitization() {
    let graph = Graph::try_new(vec![
        node("pkg.type", &[]),
        node("pkg.r#type", &[]),
        node("pkg.λ", &[]),
        node("pkg.some-name", &[]),
        node("pkg.some_name", &[]),
    ])
    .unwrap();
    for key in graph.nodes.keys() {
        let selection = choose(&graph, &[key], ReferencedTypes::Include);
        assert_eq!(retained(&selection), vec![(key.as_str(), Surface)]);
    }
}

#[test]
fn input_root_edge_and_duplicate_edge_orders_preserve_complete_results() {
    let base = diamond();
    let graph = Graph::try_new(base.clone()).unwrap();
    for policy in [ReferencedTypes::Include, ReferencedTypes::Dynamic] {
        let expected = choose(&graph, &["pkg.D.call", "pkg.A.other"], policy);
        for offset in 0..base.len() {
            let mut nodes = base.clone();
            nodes.rotate_left(offset);
            if offset % 2 == 0 {
                nodes.reverse();
            }
            for node in &mut nodes {
                node.edges.reverse();
                node.edges.extend(node.edges.clone());
            }
            let graph = Graph::try_new(nodes).unwrap();
            let roots = if offset % 2 == 0 {
                vec!["pkg.A.other", "pkg.D.call", "pkg.D.call"]
            } else {
                vec!["pkg.D.call", "pkg.A.other"]
            };
            assert_eq!(choose(&graph, &roots, policy), expected);
        }
    }
}

#[test]
fn deep_cycle_uses_iterative_traversal_and_on_demand_explanations() {
    const COUNT: usize = 4096;
    let mut nodes = vec![node("chain", &[])];
    for index in 0..COUNT {
        nodes.push(node(
            &format!("chain.n{index:04}"),
            &[
                (Owner, "chain"),
                (TypeReference, &format!("chain.n{:04}", (index + 1) % COUNT)),
            ],
        ));
    }
    let graph = Graph::try_new(nodes).unwrap();
    let selection = choose(&graph, &["chain.n0000"], ReferencedTypes::Include);
    assert_eq!(selection.retained.len(), COUNT + 1);
    assert!(selection.causes.len() <= 2 * graph.nodes.len());
    let chain = selection.reason_chain("chain.n4095").unwrap();
    assert_eq!(chain.len(), COUNT);
    assert_eq!(chain[0].0.symbol, "chain.n0000");
    assert_eq!(chain[COUNT - 1].0.symbol, "chain.n4095");
    assert!(matches!(chain[0].1, Cause::Root));
    assert!(chain[1..].iter().all(|(_, cause)| matches!(
        cause,
        Cause::Dependency {
            kind: TypeReference,
            ..
        }
    )));
}
