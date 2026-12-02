//! Audited Swift depth/AST tests, shared callable identity (type and argument-label
//! overload identity), lexical-target tests, OOP/MRO, correctness-matrix facts,
//! metamorphic, stable-key, and writeback suites. Existing coverage includes basic
//! protocols/associated types, inheritance, ordinary shadowing, overload literals,
//! CFG/operands and source spans. These contracts add generic source identity,
//! exact protocol topology, label-directed dispatch, optional binding scope,
//! cross-file extensions, explicit super dispatch, defer/async ownership, and
//! executable interpolation versus raw text. Unknown existential dispatch and
//! compiler-generated specialization bodies are outside these syntax contracts.
//! Generic inference controls include generic callers, static owner collisions,
//! and type parameters determined entirely by the result context.
use super::*;
use std::collections::BTreeSet;

fn function<'a>(nodes: &'a [Node], qualified: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.qualified_name.as_deref() == Some(qualified)
        })
        .collect();
    assert_eq!(found.len(), 1, "expected unique {qualified}: {nodes:#?}");
    found[0]
}

fn type_named<'a>(nodes: &'a [Node], name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            matches!(
                node.node_type,
                NodeType::Class | NodeType::Interface | NodeType::Struct
            ) && node.name.as_str() == name
        })
        .collect();
    assert_eq!(found.len(), 1, "expected one Swift type {name}: {nodes:#?}");
    found[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &Node, expected: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = expected.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "wrong Swift callees for {caller:?}; nodes={nodes:#?}; edges={edges:#?}"
    );
}

#[test]
fn inferred_generic_instantiations_share_one_source_declaration() {
    let source = r#"
func identity<T>(_ value: T) -> T { return value }
func integer() -> Int { return identity(1) }
func string() -> String { return identity("one") }
func forward<U>(_ value: U) -> U { return identity(value) }
"#;
    let built = graph_with_facts(&[("Generic.swift", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let identity = function(nodes, "identity");
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "identity")
            .count(),
        1
    );
    for (caller, spelling) in [
        ("integer", "identity(1)"),
        ("string", "identity(\"one\")"),
        ("forward", "identity(value)"),
    ] {
        let facts = call_facts_at(&built, "Generic.swift", source.find(spelling).unwrap());
        assert_eq!(facts.len(), 1, "missing inferred generic call: {facts:#?}");
        assert_eq!(
            facts[0].explicit_generic_arity, None,
            "Swift infers function generic arguments"
        );
        prove_site(
            &built,
            "Generic.swift",
            source,
            (spelling, spelling, false),
            (function(nodes, caller), &[identity]),
        );
    }
    exact_calls(nodes, edges, function(nodes, "integer"), &[identity]);
    exact_calls(nodes, edges, function(nodes, "string"), &[identity]);
    exact_calls(nodes, edges, function(nodes, "forward"), &[identity]);
    exact_calls(nodes, edges, identity, &[]);
}

#[test]
fn protocol_diamond_keeps_protocol_inheritance_separate_from_conformance() {
    let (nodes, edges) = graph(&[(
        "Protocols.swift",
        r#"
protocol Root { func finish() }
protocol Left: Root {}
protocol Right: Root {}
protocol Combined: Left, Right {}
struct Worker: Combined { func finish() {} }
"#,
    )]);
    let expected: BTreeSet<_> = [
        ("Left", "Root", "Extends"),
        ("Right", "Root", "Extends"),
        ("Combined", "Left", "Extends"),
        ("Combined", "Right", "Extends"),
        ("Worker", "Combined", "Implements"),
    ]
    .into_iter()
    .map(|(from, to, kind)| {
        (
            type_named(&nodes, from).id,
            type_named(&nodes, to).id,
            kind.to_owned(),
        )
    })
    .collect();
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    assert_eq!(
        actual, expected,
        "wrong direct protocol topology: {nodes:#?}"
    );
}

#[test]
fn external_argument_labels_select_the_correct_same_typed_overload() {
    let source = r#"
func select(left value: Int) -> Int { return value }
func select(right value: Int) -> Int { return value }
func useLeft() -> Int { return select(left: 1) }
func useRight() -> Int { return select(right: 1) }
"#;
    let (nodes, edges) = graph(&[("Labels.swift", source)]);
    let variants: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name == "select")
        .collect();
    assert_eq!(
        variants.len(),
        2,
        "external label overloads collapsed: {nodes:#?}"
    );
    assert_ne!(variants[0].id, variants[1].id);
    for (caller, declaration) in [
        ("useLeft", "func select(left"),
        ("useRight", "func select(right"),
    ] {
        let targets: Vec<_> = variants
            .iter()
            .copied()
            .filter(|node| {
                node.start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.contains(declaration))
                    })
            })
            .collect();
        assert_eq!(targets.len(), 1, "missing declaration {declaration}");
        exact_calls(&nodes, &edges, function(&nodes, caller), &targets);
    }
}

#[test]
fn if_let_callback_shadows_the_global_only_inside_the_success_branch() {
    let source = r#"
func helper() -> Int { return 1 }
func shadowed(_ callback: (() -> Int)?) -> Int {
    if let helper = callback { return helper() }
    return 0
}
func restored(_ callback: (() -> Int)?) -> Int {
    if let helper = callback { _ = helper }
    return helper()
}
"#;
    let built = graph_with_facts(&[("Bindings.swift", source)]);
    let (nodes, edges) = (built.nodes.clone(), built.edges.clone());
    let helper = function(&nodes, "helper");
    let shadowed = function(&nodes, "shadowed");
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == shadowed.id
            && edge.to == helper.id),
        "optional-binding closure is not the global helper"
    );
    exact_calls(&nodes, &edges, function(&nodes, "restored"), &[helper]);
    prove_site(
        &built,
        "Bindings.swift",
        source,
        (
            "if let helper = callback { return helper() }",
            "helper()",
            true,
        ),
        (shadowed, &[]),
    );
    prove_site(
        &built,
        "Bindings.swift",
        source,
        ("    return helper()", "helper()", false),
        (function(&nodes, "restored"), &[helper]),
    );
}

#[test]
fn extension_method_resolves_a_sibling_extension_across_files() {
    let (nodes, edges) = graph(&[
        ("Ledger.swift", "struct Ledger {}\n"),
        (
            "Ledger+Normalize.swift",
            "extension Ledger { func normalize() -> Int { return 1 } }\n",
        ),
        (
            "Ledger+Submit.swift",
            "extension Ledger { func submit() -> Int { return normalize() } }\n",
        ),
        (
            "Other.swift",
            "struct Other { func normalize() -> Int { return 2 } }\n",
        ),
    ]);
    let selected = function(&nodes, "Ledger.normalize");
    let decoy = function(&nodes, "Other.normalize");
    assert_ne!(selected.id, decoy.id);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "Ledger.submit"),
        &[selected],
    );
}

#[test]
fn explicit_super_dispatch_bypasses_the_final_subclass_override() {
    let source = r#"
class Base { func finish() -> Int { return 1 } }
final class Child: Base {
    override func finish() -> Int { return 2 }
    func inherited() -> Int { return super.finish() }
    func current() -> Int { return self.finish() }
    func both() -> Int { return super.finish() + self.finish() }
}
"#;
    let built = graph_with_facts(&[("Dispatch.swift", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let base = function(nodes, "Base.finish");
    let child = function(nodes, "Child.finish");
    assert_ne!(base.id, child.id);
    for (marker, invocation, caller, target) in [
        (
            "func inherited() -> Int { return super.finish()",
            "super.finish()",
            "Child.inherited",
            base,
        ),
        (
            "func current() -> Int { return self.finish()",
            "self.finish()",
            "Child.current",
            child,
        ),
        (
            "func both() -> Int { return super.finish() + self.finish()",
            "super.finish()",
            "Child.both",
            base,
        ),
        (
            "super.finish() + self.finish()",
            "self.finish()",
            "Child.both",
            child,
        ),
    ] {
        prove_inheritance_site(
            &built,
            "Dispatch.swift",
            source,
            (marker, invocation, false),
            (function(nodes, caller), &[target]),
        );
    }
    exact_calls(nodes, edges, function(nodes, "Child.inherited"), &[base]);
    exact_calls(nodes, edges, function(nodes, "Child.current"), &[child]);
    exact_calls(nodes, edges, function(nodes, "Child.both"), &[base, child]);
}

#[test]
fn try_await_and_defer_reach_exact_source_callees() {
    let (nodes, edges) = graph(&[(
        "Async.swift",
        r#"
func fetch() async throws -> Int { return 1 }
func cleanup() {}
func run() async throws -> Int {
    defer { cleanup() }
    return try await fetch()
}
func neighbor() {}
"#,
    )]);
    let run = function(&nodes, "run");
    let (owner_start, owner_end) = run
        .start_byte
        .zip(run.end_byte)
        .expect("run declaration span");
    // A defer body may be represented inline or as an executable lambda thunk.
    // Follow actual Calls into lambda nodes inside run, without prescribing their
    // generated names. Containment alone does not execute a lambda: a disconnected
    // defer thunk must fail. Stop at source functions instead of following bodies.
    let lambdas: BTreeSet<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.get_property("kind") == Some("lambda")
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| owner_start <= start && end <= owner_end)
        })
        .map(|node| node.id)
        .collect();
    let mut pending = vec![run.id];
    let mut visited = BTreeSet::new();
    let mut source_callees = BTreeSet::new();
    while let Some(caller) = pending.pop() {
        if !visited.insert(caller) {
            continue;
        }
        for edge in edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller)
        {
            if lambdas.contains(&edge.to) {
                pending.push(edge.to);
            } else {
                source_callees.insert(edge.to);
            }
        }
    }
    assert_eq!(
        source_callees,
        BTreeSet::from([function(&nodes, "fetch").id, function(&nodes, "cleanup").id]),
        "defer and await must execute exactly fetch and cleanup; nodes={nodes:#?}; edges={edges:#?}"
    );
    for empty in ["fetch", "cleanup", "neighbor"] {
        exact_calls(&nodes, &edges, function(&nodes, empty), &[]);
    }
}

#[test]
fn interpolation_executes_but_raw_string_text_and_comments_do_not() {
    let source = r####"// café 🐈
func live() -> Int { return 1 }
func phantom() -> Int { return 2 }
func render() -> String {
    let inert = #"\(phantom()) func fabricated() {}"#
    // phantom()
    return "\(live()) \(inert)"
}
"####;
    let (nodes, edges) = graph(&[("Strings.swift", source)]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "render"),
        &[function(&nodes, "live")],
    );
    assert!(
        !nodes.iter().any(|node| node.name == "fabricated"),
        "raw text fabricated a declaration"
    );
    let live = function(&nodes, "live");
    let (start, end) = live
        .start_byte
        .zip(live.end_byte)
        .expect("Swift declaration span");
    assert_eq!(
        &source[start as usize..end as usize],
        "func live() -> Int { return 1 }"
    );
}

// Keep native call provenance and materialized endpoints tied to one invocation.
fn prove_site(
    g: &AcceptanceGraph,
    file: &str,
    source: &str,
    (marker, invocation, indirect): (&str, &str, bool),
    (caller, targets): (&Node, &[&Node]),
) {
    assert_eq!(
        source.matches(marker).count(),
        1,
        "ambiguous source marker {marker}"
    );
    let at = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    let facts = call_facts_at(g, file, at);
    assert_eq!(
        facts.len(),
        1,
        "missing or duplicate call fact at {marker}: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller.qualified_name.as_deref().unwrap(),
        "native caller at {marker}"
    );
    assert_eq!(
        facts[0].indirect_call, indirect,
        "wrong binding at {marker}"
    );
    let (_, edges) = graph_from_call_sites(g, file, &[at]);
    let actual: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Calls && e.from == caller.id)
        .map(|e| e.to)
        .collect();
    assert_eq!(
        actual,
        targets.iter().map(|n| n.id).collect(),
        "wrong site targets at {marker}"
    );
}

#[test]
fn optional_binding_initializer_conditions_and_else_have_distinct_visibility() {
    let source = r#"
func helper() -> Int { return 1 }
func audit() {}
func factory() -> (() -> Int)? { return nil }
func branches(_ callback: (() -> Int)?) -> Int {
    if let helper = callback, helper() > 0 {
        audit()
        return helper()
    } else {
        audit()
        return helper()
    }
}
func initialized() -> Int {
    if let factory = factory() { return factory() }
    return helper()
}
"#;
    let built = graph_with_facts(&[("ConditionalOrder.swift", source)]);
    let nodes = &built.nodes;
    let branches = function(nodes, "branches");
    let initialized = function(nodes, "initialized");
    let helper = function(nodes, "helper");
    let audit = function(nodes, "audit");
    let factory = function(nodes, "factory");
    exact_calls(nodes, &built.edges, branches, &[helper, audit]);
    exact_calls(nodes, &built.edges, initialized, &[factory, helper]);
    prove_site(
        &built,
        "ConditionalOrder.swift",
        source,
        ("callback, helper() > 0", "helper()", true),
        (branches, &[]),
    );
    prove_site(
        &built,
        "ConditionalOrder.swift",
        source,
        (
            "audit()\n        return helper()\n    } else",
            "helper()",
            true,
        ),
        (branches, &[]),
    );
    prove_site(
        &built,
        "ConditionalOrder.swift",
        source,
        (
            "} else {\n        audit()\n        return helper()",
            "helper()",
            false,
        ),
        (branches, &[helper]),
    );
    prove_site(
        &built,
        "ConditionalOrder.swift",
        source,
        (
            "        audit()\n        return helper()\n    } else",
            "audit()",
            false,
        ),
        (branches, &[audit]),
    );
    prove_site(
        &built,
        "ConditionalOrder.swift",
        source,
        ("} else {\n        audit()", "audit()", false),
        (branches, &[audit]),
    );
    prove_site(
        &built,
        "ConditionalOrder.swift",
        source,
        ("let factory = factory()", "factory()", false),
        (initialized, &[factory]),
    );
    prove_site(
        &built,
        "ConditionalOrder.swift",
        source,
        ("return factory()", "factory()", true),
        (initialized, &[]),
    );
    prove_site(
        &built,
        "ConditionalOrder.swift",
        source,
        ("    return helper()\n}\n", "helper()", false),
        (initialized, &[helper]),
    );
}

#[test]
fn guard_and_while_optional_callbacks_preserve_failure_and_after_loop_lookup() {
    let source = r#"
func helper() -> Int { return 1 }
func audit() {}
func guarded(_ callback: (() -> Int)?) -> Int {
    guard let helper = callback else { audit(); return helper() }
    audit(); return helper()
}
func looped(_ callback: (() -> Int)?) -> Int {
    while let helper = callback { audit(); _ = helper(); break }
    return helper()
}
"#;
    let built = graph_with_facts(&[("GuardWhile.swift", source)]);
    let nodes = &built.nodes;
    let guarded = function(nodes, "guarded");
    let looped = function(nodes, "looped");
    let helper = function(nodes, "helper");
    let audit = function(nodes, "audit");
    exact_calls(nodes, &built.edges, guarded, &[helper, audit]);
    exact_calls(nodes, &built.edges, looped, &[helper, audit]);
    prove_site(
        &built,
        "GuardWhile.swift",
        source,
        ("else { audit(); return helper() }", "helper()", false),
        (guarded, &[helper]),
    );
    prove_site(
        &built,
        "GuardWhile.swift",
        source,
        ("    audit(); return helper()", "helper()", true),
        (guarded, &[]),
    );
    prove_site(
        &built,
        "GuardWhile.swift",
        source,
        ("_ = helper(); break", "helper()", true),
        (looped, &[]),
    );
    prove_site(
        &built,
        "GuardWhile.swift",
        source,
        ("    return helper()", "helper()", false),
        (looped, &[helper]),
    );
    prove_site(
        &built,
        "GuardWhile.swift",
        source,
        ("else { audit();", "audit()", false),
        (guarded, &[audit]),
    );
    prove_site(
        &built,
        "GuardWhile.swift",
        source,
        ("    audit(); return", "audit()", false),
        (guarded, &[audit]),
    );
    prove_site(
        &built,
        "GuardWhile.swift",
        source,
        ("callback { audit();", "audit()", false),
        (looped, &[audit]),
    );
}

#[test]
fn inferred_generic_static_calls_keep_distinct_source_type_owners() {
    let source = r#"
struct Primary {
    static func identity<T>(_ value: T) -> T { return value }
}
struct Other {
    static func identity<T>(_ value: T) -> T { return value }
}
func first() -> Int { return Primary.identity(1) }
func second() -> String { return Other.identity("two") }
func mixed() -> String {
    _ = Primary.identity(3)
    return Other.identity("four")
}
"#;
    let graph = graph_with_facts(&[("Owners.swift", source)]);
    let nodes = &graph.nodes;
    let primary = function(nodes, "Primary.identity");
    let other = function(nodes, "Other.identity");
    assert_ne!(primary.id, other.id);
    assert_eq!(
        nodes
            .iter()
            .filter(|n| n.node_type == NodeType::Function && n.name.as_str() == "identity")
            .count(),
        2
    );
    for (caller, marker, invocation, target) in [
        (
            "first",
            "return Primary.identity(1)",
            "Primary.identity(1)",
            primary,
        ),
        (
            "second",
            "return Other.identity(\"two\")",
            "Other.identity(\"two\")",
            other,
        ),
        (
            "mixed",
            "_ = Primary.identity(3)",
            "Primary.identity(3)",
            primary,
        ),
        (
            "mixed",
            "return Other.identity(\"four\")",
            "Other.identity(\"four\")",
            other,
        ),
    ] {
        let site = source.find(marker).unwrap() + marker.find(invocation).unwrap();
        let facts = call_facts_at(&graph, "Owners.swift", site);
        assert_eq!(
            facts.len(),
            1,
            "missing owner-qualified generic call: {facts:#?}"
        );
        assert_eq!(facts[0].explicit_generic_arity, None);
        prove_site(
            &graph,
            "Owners.swift",
            source,
            (marker, invocation, false),
            (function(nodes, caller), &[target]),
        );
    }
    exact_calls(nodes, &graph.edges, function(nodes, "first"), &[primary]);
    exact_calls(nodes, &graph.edges, function(nodes, "second"), &[other]);
    exact_calls(
        nodes,
        &graph.edges,
        function(nodes, "mixed"),
        &[primary, other],
    );
    exact_calls(nodes, &graph.edges, primary, &[]);
    exact_calls(nodes, &graph.edges, other, &[]);
}

#[test]
fn generic_type_inferred_only_from_result_context_reuses_one_declaration() {
    let source = r#"
func empty<T>() -> T? { return nil }
func integer() -> Int? { return empty() }
func string() -> String? { return empty() }
"#;
    let graph = graph_with_facts(&[("Context.swift", source)]);
    let nodes = &graph.nodes;
    let empty = function(nodes, "empty");
    assert_eq!(
        nodes
            .iter()
            .filter(|n| n.node_type == NodeType::Function && n.name.as_str() == "empty")
            .count(),
        1
    );
    for marker in [
        "func integer() -> Int? { return empty() }",
        "func string() -> String? { return empty() }",
    ] {
        let site = source.find(marker).unwrap() + marker.find("empty()").unwrap();
        let facts = call_facts_at(&graph, "Context.swift", site);
        assert_eq!(
            facts.len(),
            1,
            "missing result-context generic call: {facts:#?}"
        );
        assert_eq!(facts[0].explicit_generic_arity, None);
        let caller = if marker.contains("integer") {
            "integer"
        } else {
            "string"
        };
        prove_site(
            &graph,
            "Context.swift",
            source,
            (marker, "empty()", false),
            (function(nodes, caller), &[empty]),
        );
        exact_calls(nodes, &graph.edges, function(nodes, caller), &[empty]);
    }
    exact_calls(nodes, &graph.edges, empty, &[]);
}

const LEXICAL_SUPER_CHAIN: &str = r#"
enum Live {
    class Grand {
        func finish() -> Int { return 1 }
    }
    class Parent: Grand {
        override func finish() -> Int { return 2 }
        func inherited() -> Int { return super.finish() }
    }
    final class Child: Parent {
        override func finish() -> Int { return 3 }
        func both() -> Int { return super.finish() + self.finish() }
    }
}
"#;

fn super_chain_graph() -> AcceptanceGraph {
    graph_with_facts(&[
        ("Live.swift", LEXICAL_SUPER_CHAIN),
        (
            "Other.swift",
            r#"enum Other {
    class Grand { func finish() -> Int { return 91 } }
    class Parent: Grand { override func finish() -> Int { return 92 } }
    final class Child: Parent { override func finish() -> Int { return 93 } }
}"#,
        ),
    ])
}

#[test]
fn lexical_super_uses_the_immediate_parent_body_with_nested_owner_decoys() {
    let built = super_chain_graph();
    let nodes = &built.nodes;
    let finishes: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == "finish"
                && node.start_byte.is_some()
        })
        .collect();
    assert_eq!(finishes.len(), 6, "every nested source owner survives");
    assert_eq!(
        finishes
            .iter()
            .map(|node| node.id)
            .collect::<BTreeSet<_>>()
            .len(),
        6
    );
    let grand = function(nodes, "Live.Grand.finish");
    let parent = function(nodes, "Live.Parent.finish");
    let child = function(nodes, "Live.Child.finish");
    for (marker, invocation, caller, target) in [
        (
            "func inherited() -> Int { return super.finish()",
            "super.finish()",
            "Live.Parent.inherited",
            grand,
        ),
        (
            "func both() -> Int { return super.finish() + self.finish()",
            "super.finish()",
            "Live.Child.both",
            parent,
        ),
        (
            "super.finish() + self.finish()",
            "self.finish()",
            "Live.Child.both",
            child,
        ),
    ] {
        prove_inheritance_site(
            &built,
            "Live.swift",
            LEXICAL_SUPER_CHAIN,
            (marker, invocation, false),
            (function(nodes, caller), &[target]),
        );
    }
    exact_calls(
        nodes,
        &built.edges,
        function(nodes, "Live.Parent.inherited"),
        &[grand],
    );
    exact_calls(
        nodes,
        &built.edges,
        function(nodes, "Live.Child.both"),
        &[parent, child],
    );
}

#[test]
fn nearest_override_and_direct_class_topology_do_not_follow_super_call_targets() {
    let built = super_chain_graph();
    for namespace in ["Live", "Other"] {
        for (child, parent) in [("Parent", "Grand"), ("Child", "Parent")] {
            let method = function(&built.nodes, &format!("{namespace}.{child}.finish"));
            let target = function(&built.nodes, &format!("{namespace}.{parent}.finish"));
            let actual: BTreeSet<_> = built
                .edges
                .iter()
                .filter(|edge| edge.edge_type == EdgeType::Overrides && edge.from == method.id)
                .map(|edge| edge.to)
                .collect();
            assert_eq!(
                actual,
                BTreeSet::from([target.id]),
                "nearest override for {namespace}.{child}.finish"
            );
            exact_calls(&built.nodes, &built.edges, method, &[]);
        }
    }
    let ty = |qualified: &str| {
        let found: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Class
                    && node.qualified_name.as_deref() == Some(qualified)
            })
            .collect();
        assert_eq!(found.len(), 1, "one source type {qualified}");
        found[0].id
    };
    let actual: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    let expected: BTreeSet<_> = ["Live", "Other"]
        .into_iter()
        .flat_map(|namespace| {
            [("Parent", "Grand"), ("Child", "Parent")]
                .into_iter()
                .map(move |(child, parent)| {
                    (
                        ty(&format!("{namespace}.{child}")),
                        ty(&format!("{namespace}.{parent}")),
                        "Extends".to_owned(),
                    )
                })
        })
        .collect();
    assert_eq!(
        actual, expected,
        "ancestry contains direct source clauses, without Child->Grand shortcuts"
    );
}

// Inheritance selectors must retain the actual invocation, not a shorter
// reference node sharing the same initial receiver token.
fn prove_inheritance_site(
    graph: &AcceptanceGraph,
    file: &str,
    source: &str,
    site: (&str, &str, bool),
    expected: (&Node, &[&Node]),
) {
    let (marker, invocation, _) = site;
    let at = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    assert_eq!(
        call_facts_for_span(graph, file, at, at + invocation.len()).len(),
        1,
        "retain the complete native inheritance invocation at {marker}"
    );
    prove_site(graph, file, source, site, expected);
}

mod receiver_binding_contract {
    use super::*;

    fn inventory(built: &AcceptanceGraph, expected: &[&str]) {
        let functions: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| {
                node.qualified_name
                    .as_deref()
                    .expect("source callable identity")
            })
            .collect();
        assert_eq!(
            functions.len(),
            expected.len(),
            "no missing or phantom callable: {functions:?}"
        );
        assert_eq!(
            functions.into_iter().collect::<BTreeSet<_>>(),
            expected.iter().copied().collect()
        );
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        caller: &str,
        targets: &[&str],
    ) {
        let caller = function(&built.nodes, caller);
        let (start, end) = caller
            .start_byte
            .zip(caller.end_byte)
            .expect("source caller span");
        let body = &source[start as usize..end as usize];
        assert_eq!(body.matches(invocation).count(), 1);
        let at = start as usize + body.find(invocation).unwrap();
        let facts = call_facts_for_span(built, file, at, at + invocation.len());
        assert_eq!(
            facts.len(),
            1,
            "retain native invocation {invocation}: {facts:#?}"
        );
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        let (nodes, edges) = graph_from_call_sites(built, file, &[at]);
        let targets: Vec<_> = targets
            .iter()
            .map(|target| function(&nodes, target))
            .collect();
        exact_calls(
            &nodes,
            &edges,
            function(&nodes, caller.qualified_name.as_deref().unwrap()),
            &targets,
        );
    }

    #[test]
    fn standard_receiver_does_not_bind_the_only_same_file_free_function() {
        let source = r#"
func lowercased() -> String { return "decoy" }
func render(_ text: String) -> String { return text.lowercased() }
"#;
        let built = graph_with_facts(&[("Standard.swift", source)]);
        inventory(&built, &["lowercased", "render"]);
        site(
            &built,
            "Standard.swift",
            source,
            "text.lowercased()",
            "render",
            &[],
        );
        for caller in ["render", "lowercased"] {
            exact_calls(
                &built.nodes,
                &built.edges,
                function(&built.nodes, caller),
                &[],
            );
        }
    }

    #[test]
    fn external_receiver_does_not_bind_the_only_cross_file_free_function() {
        // TransportKit supplies RemoteChannel.flush(); its declarations are absent.
        let source = r#"
import TransportKit
func send(_ channel: RemoteChannel) { channel.flush() }
"#;
        let built =
            graph_with_facts(&[("Send.swift", source), ("Decoy.swift", "func flush() {}\n")]);
        inventory(&built, &["send", "flush"]);
        site(&built, "Send.swift", source, "channel.flush()", "send", &[]);
        for caller in ["send", "flush"] {
            exact_calls(
                &built.nodes,
                &built.edges,
                function(&built.nodes, caller),
                &[],
            );
        }
    }

    #[test]
    fn standard_receiver_does_not_bind_the_only_foreign_callable() {
        let source = "func render(_ text: String) -> String { return text.lowercased() }\n";
        let built = graph_with_facts(&[
            ("Standard.swift", source),
            ("decoy.py", "def lowercased():\n    return 'decoy'\n"),
        ]);
        inventory(&built, &["render", "decoy.lowercased"]);
        site(
            &built,
            "Standard.swift",
            source,
            "text.lowercased()",
            "render",
            &[],
        );
        for caller in ["render", "decoy.lowercased"] {
            exact_calls(
                &built.nodes,
                &built.edges,
                function(&built.nodes, caller),
                &[],
            );
        }
    }

    #[test]
    fn external_receiver_does_not_bind_an_unrelated_type_method() {
        let source = r#"
import TransportKit
struct Unrelated { func flush() {} }
func send(_ channel: RemoteChannel) {
    let selected = channel
    selected.flush()
}
"#;
        let built = graph_with_facts(&[("External.swift", source)]);
        inventory(&built, &["Unrelated.flush", "send"]);
        site(
            &built,
            "External.swift",
            source,
            "selected.flush()",
            "send",
            &[],
        );
        for caller in ["send", "Unrelated.flush"] {
            exact_calls(
                &built.nodes,
                &built.edges,
                function(&built.nodes, caller),
                &[],
            );
        }
    }

    #[test]
    fn concrete_receiver_and_actual_free_and_static_calls_keep_exact_targets() {
        let source = r#"
struct Worker { func finish() -> Int { return 1 } }
struct Unrelated { func finish() -> Int { return 2 } }
func finish() -> Int { return 3 }
struct Utility { static func finish() -> Int { return 4 } }
func concrete(_ worker: Worker) -> Int { return worker.finish() }
func free() -> Int { return finish() }
func qualified() -> Int { return Utility.finish() }
"#;
        let built = graph_with_facts(&[("Concrete.swift", source)]);
        inventory(
            &built,
            &[
                "Worker.finish",
                "Unrelated.finish",
                "finish",
                "Utility.finish",
                "concrete",
                "free",
                "qualified",
            ],
        );
        for (caller, invocation, target) in [
            ("concrete", "worker.finish()", "Worker.finish"),
            ("free", "finish()", "finish"),
            ("qualified", "Utility.finish()", "Utility.finish"),
        ] {
            site(
                &built,
                "Concrete.swift",
                source,
                invocation,
                caller,
                &[target],
            );
            exact_calls(
                &built.nodes,
                &built.edges,
                function(&built.nodes, caller),
                &[function(&built.nodes, target)],
            );
        }
        for caller in [
            "Worker.finish",
            "Unrelated.finish",
            "finish",
            "Utility.finish",
        ] {
            exact_calls(
                &built.nodes,
                &built.edges,
                function(&built.nodes, caller),
                &[],
            );
        }
    }

    #[test]
    fn protocol_and_generic_receivers_use_source_contract_without_runtime_fanout() {
        // run is a requirement: keep its declaration, not all conformer bodies.
        // stamp is extension-only: the protocol's extension is the static contract.
        let source = r#"
protocol Runner { func run() -> Int }
extension Runner { func stamp() -> Int { return 7 } }
struct Worker: Runner { func run() -> Int { return 1 } }
struct Alternate: Runner { func run() -> Int { return 2 } }
struct Unrelated {
    func run() -> Int { return 3 }
    func stamp() -> Int { return 4 }
}
func existential(_ runner: Runner) -> Int { return runner.run() }
func generic<T: Runner>(_ value: T) -> Int { return value.run() }
func extensionCall(_ runner: Runner) -> Int { return runner.stamp() }
func genericExtension<T: Runner>(_ value: T) -> Int { return value.stamp() }
"#;
        let built = graph_with_facts(&[("Contracts.swift", source)]);
        inventory(
            &built,
            &[
                "Runner.run",
                "Runner.stamp",
                "Worker.run",
                "Alternate.run",
                "Unrelated.run",
                "Unrelated.stamp",
                "existential",
                "generic",
                "extensionCall",
                "genericExtension",
            ],
        );
        for (caller, invocation, target) in [
            ("existential", "runner.run()", "Runner.run"),
            ("generic", "value.run()", "Runner.run"),
            ("extensionCall", "runner.stamp()", "Runner.stamp"),
            ("genericExtension", "value.stamp()", "Runner.stamp"),
        ] {
            site(
                &built,
                "Contracts.swift",
                source,
                invocation,
                caller,
                &[target],
            );
            exact_calls(
                &built.nodes,
                &built.edges,
                function(&built.nodes, caller),
                &[function(&built.nodes, target)],
            );
        }
        for caller in [
            "Runner.run",
            "Runner.stamp",
            "Worker.run",
            "Alternate.run",
            "Unrelated.run",
            "Unrelated.stamp",
        ] {
            exact_calls(
                &built.nodes,
                &built.edges,
                function(&built.nodes, caller),
                &[],
            );
        }
    }
}
