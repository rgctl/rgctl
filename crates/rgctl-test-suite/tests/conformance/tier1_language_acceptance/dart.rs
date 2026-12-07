//! Audited Dart plugin/depth/AST-dispatch tests, correctness-matrix exact call
//! chains and CFG operands, Tier 1 callable/lexical identity, and shared MRO.
//! Existing coverage checks basic class ownership, generic symbol presence,
//! inheritance/mixins, ordinary callbacks and generic analysis invariants.
//! New contracts pin generic source identity, prefixed imports, direct interface
//! topology, rightmost mixin dispatch, nullable cascades, tear-offs, collection-for
//! shadowing and interpolation. Unknown dynamic receivers remain unresolved.
//! Heritage controls retain outer generic parents through nested arguments and
//! undiscovered prefixed interfaces, without treating argument types as parents.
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
    assert_eq!(
        found.len(),
        1,
        "expected unique Dart function {qualified}: {nodes:#?}"
    );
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
        "incorrect Dart callees of {caller:?}; nodes={nodes:#?}; edges={edges:#?}"
    );
}

#[test]
fn generic_instantiations_share_one_source_declaration() {
    let (nodes, edges) = graph(&[(
        "lib/generics.dart",
        r#"
T identity<T>(T value) => value;
int useInt() => identity<int>(1);
String useString() => identity<String>('x');
"#,
    )]);
    let identity = function(&nodes, "identity");
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "identity")
            .count(),
        1
    );
    for caller in ["useInt", "useString"] {
        exact_calls(&nodes, &edges, function(&nodes, caller), &[identity]);
    }
    exact_calls(&nodes, &edges, identity, &[]);
}

#[test]
fn import_prefix_and_show_select_the_declaring_library_without_decoy_fanout() {
    let source = "import 'left.dart' as selected show finish; int run() => selected.finish();";
    let built = graph_with_facts(&[
        ("lib/left.dart", "int finish() => 1;"),
        ("lib/right.dart", "int finish() => 2;"),
        ("lib/client.dart", source),
    ]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let site = source.find("selected.finish()").unwrap();
    let facts = call_facts_at(&built, "lib/client.dart", site);
    assert_eq!(
        facts.len(),
        1,
        "missing or duplicated prefixed import call: {facts:#?}"
    );
    assert!(
        !facts[0].indirect_call,
        "an explicit library prefix is not an unknown callback"
    );
    let finishes: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "finish")
        .collect();
    assert_eq!(
        finishes.len(),
        2,
        "different library declarations collapsed: {nodes:#?}"
    );
    assert_ne!(finishes[0].id, finishes[1].id);
    let left = finishes
        .iter()
        .find(|node| {
            node.file_path
                .as_deref()
                .is_some_and(|path| path.ends_with("/left.dart"))
        })
        .expect("left library definition");
    exact_calls(nodes, edges, function(nodes, "run"), &[*left]);
    prove_site(
        &built,
        "lib/client.dart",
        source,
        (
            "int run() => selected.finish();",
            "selected.finish()",
            false,
        ),
        (function(nodes, "run"), &[*left]),
    );
    let binding = source_import(
        nodes,
        "lib/client.dart",
        source,
        "import 'left.dart' as selected show finish;",
    );
    assert_import_binding_use(edges, function(nodes, "run"), binding);
    assert_import_binding_search(nodes, edges, binding, "selected", "left.dart");
}

#[test]
fn generic_interfaces_keep_exact_direct_edges_without_type_argument_targets() {
    let source = r#"
abstract interface class Reader<T> { T read(); }
abstract interface class Writer<T> { void write(T value); }
abstract interface class Store<T> implements Reader<T>, Writer<T> {}
class Base {}
class Memory extends Base implements Store<int> {
    int read() => 1;
    void write(int value) {}
}
"#;
    let built = graph_with_facts(&[("lib/contracts.dart", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let type_id = |name: &str| {
        let found: Vec<_> = nodes
            .iter()
            .filter(|node| {
                matches!(node.node_type, NodeType::Class | NodeType::Interface)
                    && node.name.as_str() == name
            })
            .collect();
        assert_eq!(found.len(), 1, "expected unique type {name}: {nodes:#?}");
        found[0].id
    };
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    let expected: BTreeSet<_> = [
        ("Store", "Reader", EdgeType::Implements),
        ("Store", "Writer", EdgeType::Implements),
        ("Memory", "Base", EdgeType::Extends),
        ("Memory", "Store", EdgeType::Implements),
    ]
    .into_iter()
    .map(|(from, to, kind)| (type_id(from), type_id(to), format!("{kind:?}")))
    .collect();
    assert_eq!(
        actual, expected,
        "incorrect direct generic interface topology"
    );
    // Generic arguments are types, not additional direct parents.
    assert_eq!(
        native_heritage(&built, declared_type(nodes, "Store")).len(),
        2
    );
    assert_eq!(
        native_heritage(&built, declared_type(nodes, "Memory")).len(),
        2
    );
}

#[test]
fn rightmost_mixin_supplies_the_inherited_method() {
    let source = r#"
mixin First { int finish() => 1; }
mixin Second { int finish() => 2; }
class Combined with First, Second { int run() => finish(); }
class Reversed with Second, First { int run() => finish(); }
"#;
    let built = graph_with_facts(&[("lib/mixins.dart", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let first = function(nodes, "First.finish");
    let second = function(nodes, "Second.finish");
    assert_ne!(
        first.id, second.id,
        "mixin source methods must remain distinct"
    );
    for (owner, target) in [("Combined", second), ("Reversed", first)] {
        let caller = function(nodes, &format!("{owner}.run"));
        let marker = format!("class {owner} with");
        let start = source.find(&marker).unwrap();
        let invocation = source[start..].find("finish()").unwrap() + start;
        assert_eq!(
            call_facts_for_span(
                &built,
                "lib/mixins.dart",
                invocation,
                invocation + "finish()".len()
            )
            .len(),
            1,
            "native fact spans the complete invocation"
        );
        let facts = call_facts_at(&built, "lib/mixins.dart", invocation);
        assert_eq!(
            facts.len(),
            1,
            "one native inherited invocation: {facts:#?}"
        );
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        assert!(!facts[0].indirect_call);
        let (_, site_edges) = graph_from_call_sites(&built, "lib/mixins.dart", &[invocation]);
        exact_calls(nodes, &site_edges, caller, &[target]);
        exact_calls(nodes, edges, caller, &[target]);
    }
    exact_type_edges(
        &built,
        &[
            ("Combined", "First", EdgeType::Implements),
            ("Combined", "Second", EdgeType::Implements),
            ("Reversed", "Second", EdgeType::Implements),
            ("Reversed", "First", EdgeType::Implements),
        ],
    );
}

#[test]
fn nullable_cascade_sections_retain_the_original_typed_receiver() {
    let (nodes, edges) = graph(&[(
        "lib/cascade.dart",
        r#"
class Selected { void finish() {} void flush() {} }
class Decoy { void finish() {} void flush() {} }
void run(Selected? target) { target?..finish()..flush(); }
"#,
    )]);
    function(&nodes, "Decoy.finish");
    function(&nodes, "Decoy.flush");
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "run"),
        &[
            function(&nodes, "Selected.finish"),
            function(&nodes, "Selected.flush"),
        ],
    );
}

#[test]
fn function_tearoff_is_not_an_eager_call() {
    let (nodes, edges) = graph(&[(
        "lib/tearoffs.dart",
        r#"
int finish() => 1;
int Function() reference() => finish;
int actual() => finish();
"#,
    )]);
    exact_calls(&nodes, &edges, function(&nodes, "reference"), &[]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "actual"),
        &[function(&nodes, "finish")],
    );
}

#[test]
fn collection_for_binding_shadows_only_inside_the_collection_element() {
    let source = r#"
int helper() => 1;
List<int> shadowed(List<int Function()> callbacks) => [
    for (final helper in callbacks) helper(),
];
int restored(List<int Function()> callbacks) {
    final values = [for (final helper in callbacks) helper()];
    return helper();
}
"#;
    let built = graph_with_facts(&[("lib/collection_scope.dart", source)]);
    let (nodes, edges) = (built.nodes.clone(), built.edges.clone());
    let helper = function(&nodes, "helper");
    let shadowed = function(&nodes, "shadowed");
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == shadowed.id
            && edge.to == helper.id),
        "unknown collection callback resolved to shadowed top-level helper"
    );
    exact_calls(&nodes, &edges, function(&nodes, "restored"), &[helper]);
    prove_site(
        &built,
        "lib/collection_scope.dart",
        source,
        (
            "for (final helper in callbacks) helper(),",
            "helper()",
            true,
        ),
        (shadowed, &[]),
    );
    prove_site(
        &built,
        "lib/collection_scope.dart",
        source,
        (
            "final values = [for (final helper in callbacks) helper()];",
            "helper()",
            true,
        ),
        (function(&nodes, "restored"), &[]),
    );
    prove_site(
        &built,
        "lib/collection_scope.dart",
        source,
        ("return helper();", "helper()", false),
        (function(&nodes, "restored"), &[helper]),
    );
}

#[test]
fn interpolation_calls_execute_but_raw_strings_and_literal_text_do_not() {
    let (nodes, edges) = graph(&[(
        "lib/strings.dart",
        r#"
int live() => 1;
int phantom() => 2;
String render() {
    final raw = r'${phantom()}; int fabricated() => 0;';
    final text = 'phantom()';
    // phantom();
    return '${live()} $raw $text';
}
"#,
    )]);
    function(&nodes, "phantom");
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "render"),
        &[function(&nodes, "live")],
    );
    assert!(
        !nodes.iter().any(|node| node.name.as_str() == "fabricated"),
        "raw string invented a source declaration"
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
fn collection_for_iterable_uses_outer_binding_and_retains_known_element_call() {
    let source = r#"
List<int Function()> helper() => [];
int audit() => 1;
List<int> run() => [
    for (final helper in helper()) audit() + helper(),
];
"#;
    let built = graph_with_facts(&[("lib/collection_order.dart", source)]);
    let nodes = &built.nodes;
    let caller = function(nodes, "run");
    let outer = function(nodes, "helper");
    let audit = function(nodes, "audit");
    exact_calls(nodes, &built.edges, caller, &[outer, audit]);
    prove_site(
        &built,
        "lib/collection_order.dart",
        source,
        ("in helper())", "helper()", false),
        (caller, &[outer]),
    );
    prove_site(
        &built,
        "lib/collection_order.dart",
        source,
        ("audit() + helper(),", "audit()", false),
        (caller, &[audit]),
    );
    prove_site(
        &built,
        "lib/collection_order.dart",
        source,
        ("+ helper(),", "helper()", true),
        (caller, &[]),
    );
}

// Select the source import independently of its searchable name representation.
fn source_import<'a>(nodes: &'a [Node], file: &str, source: &str, statement: &str) -> &'a Node {
    assert_eq!(
        source.matches(statement).count(),
        1,
        "ambiguous import source"
    );
    let start = source.find(statement).unwrap();
    let end = start + statement.len();
    let bindings: Vec<_> = nodes
        .iter()
        .filter(|n| {
            n.node_type == NodeType::Import
                && n.file_path.as_deref().is_some_and(|p| p.ends_with(file))
                && n.start_byte
                    .zip(n.end_byte)
                    .is_some_and(|(a, b)| (a as usize) < end && start < b as usize)
        })
        .collect();
    assert_eq!(
        bindings.len(),
        1,
        "expected one source import at {statement}: {bindings:#?}"
    );
    bindings[0]
}

fn missing_prefixed_import() -> AcceptanceGraph {
    // Dependency source is intentionally absent; the import declaration still exists.
    graph_with_facts(&[("lib/client.dart", MISSING_PREFIXED_SOURCE)])
}

const MISSING_PREFIXED_SOURCE: &str = r#"import '../vendor/missing.dart' as selected show finish;
int finish() => 99;
int run() => selected.finish();
"#;

#[test]
fn missing_prefixed_library_keeps_binding_usage_without_guessing_local_function() {
    let built = missing_prefixed_import();
    let source = MISSING_PREFIXED_SOURCE;
    let caller = function(&built.nodes, "run");
    let decoy = function(&built.nodes, "finish");
    let site = source.find("selected.finish()").unwrap();
    let facts = call_facts_at(&built, "lib/client.dart", site);
    assert_eq!(facts.len(), 1, "missing explicit prefix call: {facts:#?}");
    assert!(!facts[0].indirect_call);
    assert!(
        !built
            .edges
            .iter()
            .any(|e| e.edge_type == EdgeType::Calls && e.from == caller.id && e.to == decoy.id),
        "unavailable library guessed a local declaration"
    );
    let binding = source_import(
        &built.nodes,
        "lib/client.dart",
        source,
        "import '../vendor/missing.dart' as selected show finish;",
    );
    assert_import_binding_use(&built.edges, caller, binding);
}

#[test]
fn missing_prefixed_library_binding_is_findable_by_prefix_and_original_uri() {
    let built = missing_prefixed_import();
    let binding = source_import(
        &built.nodes,
        "lib/client.dart",
        MISSING_PREFIXED_SOURCE,
        "import '../vendor/missing.dart' as selected show finish;",
    );
    assert_import_binding_search(
        &built.nodes,
        &built.edges,
        binding,
        "selected",
        "../vendor/missing.dart",
    );
}

#[test]
fn filtered_library_prefixes_remain_distinct_and_callback_parameter_shadows_only_its_scope() {
    let source = r#"import 'left.dart' as selected show finish;
import 'left.dart' as other show audit;
int shadowed(int Function() selected) => selected();
int direct() => selected.finish() + other.audit();
"#;
    let built = graph_with_facts(&[
        ("lib/left.dart", "int finish() => 1; int audit() => 2;"),
        ("lib/client.dart", source),
    ]);
    let nodes = &built.nodes;
    let shadowed = function(nodes, "shadowed");
    let direct = function(nodes, "direct");
    let finish = function(nodes, "finish");
    let audit = function(nodes, "audit");
    exact_calls(nodes, &built.edges, shadowed, &[]);
    exact_calls(nodes, &built.edges, direct, &[finish, audit]);
    prove_site(
        &built,
        "lib/client.dart",
        source,
        ("=> selected();", "selected()", true),
        (shadowed, &[]),
    );
    prove_site(
        &built,
        "lib/client.dart",
        source,
        ("=> selected.finish()", "selected.finish()", false),
        (direct, &[finish]),
    );
    prove_site(
        &built,
        "lib/client.dart",
        source,
        ("+ other.audit();", "other.audit()", false),
        (direct, &[audit]),
    );
    // Each valid prefix is a separate binding even when both import one URI.
    let native_imports: Vec<_> = built
        .extractions
        .iter()
        .filter(|e| e.path.ends_with("lib/client.dart"))
        .flat_map(|e| e.symbols.iter())
        .filter(|s| s.symbol_type == rgctl_plugin_api::SymbolType::Import)
        .collect();
    assert_eq!(
        native_imports.len(),
        2,
        "both prefix declarations must survive native extraction: {native_imports:#?}"
    );
    let materialized_imports: Vec<_> = nodes
        .iter()
        .filter(|n| {
            n.node_type == NodeType::Import
                && n.file_path
                    .as_deref()
                    .is_some_and(|p| p.ends_with("lib/client.dart"))
        })
        .collect();
    assert_eq!(
        materialized_imports.len(),
        2,
        "two source prefix bindings collapsed during graph construction: {materialized_imports:#?}"
    );
    let selected = source_import(
        nodes,
        "lib/client.dart",
        source,
        "import 'left.dart' as selected show finish;",
    );
    let other = source_import(
        nodes,
        "lib/client.dart",
        source,
        "import 'left.dart' as other show audit;",
    );
    assert_ne!(
        selected.id, other.id,
        "two filtered prefix bindings collapsed"
    );
    for (binding, alias) in [(selected, "selected"), (other, "other")] {
        assert_import_binding_use(&built.edges, direct, binding);
        assert!(
            !built.edges.iter().any(|e| e.edge_type == EdgeType::Uses
                && e.from == shadowed.id
                && e.to == binding.id),
            "callback parameter used an import binding"
        );
        assert_import_binding_search(nodes, &built.edges, binding, alias, "left.dart");
    }
}

fn declared_type<'a>(nodes: &'a [Node], name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            matches!(node.node_type, NodeType::Class | NodeType::Interface)
                && node.name.as_str() == name
                && node.start_byte.is_some()
        })
        .collect();
    assert_eq!(found.len(), 1, "expected source type {name}: {found:#?}");
    found[0]
}

fn native_heritage<'a>(
    graph: &'a AcceptanceGraph,
    owner: &Node,
) -> Vec<&'a rgctl_plugin_api::Relation> {
    let name = owner
        .qualified_name
        .as_deref()
        .unwrap_or(owner.name.as_str());
    graph
        .extractions
        .iter()
        .flat_map(|file| &file.relations)
        .filter(|relation| {
            matches!(
                relation.relation_type,
                rgctl_plugin_api::RelationType::Extends
                    | rgctl_plugin_api::RelationType::Implements
            ) && relation.from == name
        })
        .collect()
}

fn exact_type_edges(graph: &AcceptanceGraph, expected: &[(&str, &str, EdgeType)]) {
    let actual: BTreeSet<_> = graph
        .edges
        .iter()
        .filter(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    let expected: BTreeSet<_> = expected
        .iter()
        .map(|(from, to, kind)| {
            (
                declared_type(&graph.nodes, from).id,
                declared_type(&graph.nodes, to).id,
                format!("{kind:?}"),
            )
        })
        .collect();
    assert_eq!(
        actual, expected,
        "generic argument or transitive edge became a direct type parent"
    );
}

#[test]
fn one_generic_interface_application_has_one_native_parent_and_one_source_definition() {
    let source = r#"
abstract interface class Handler<T> { void handle(T value); }
class Memory implements Handler<int> { void handle(int value) {} }
"#;
    let graph = graph_with_facts(&[("lib/handler.dart", source)]);
    let handler = declared_type(&graph.nodes, "Handler");
    let memory = declared_type(&graph.nodes, "Memory");
    assert_ne!(handler.id, memory.id);
    let source_types: BTreeSet<_> = graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(node.node_type, NodeType::Class | NodeType::Interface)
                && node.start_byte.is_some()
        })
        .map(|node| node.name.as_str())
        .collect();
    assert_eq!(
        source_types,
        BTreeSet::from(["Handler", "Memory"]),
        "type arguments must not manufacture source declarations"
    );
    let facts = native_heritage(&graph, memory);
    assert_eq!(
        facts.len(),
        1,
        "Handler<int> has one declared interface, not an int parent: {facts:#?}"
    );
    assert_eq!(
        facts[0].relation_type,
        rgctl_plugin_api::RelationType::Implements
    );
    assert_eq!(
        facts[0]
            .to_qualified_hint
            .as_deref()
            .unwrap_or(&facts[0].to),
        "Handler"
    );
    assert!(native_heritage(&graph, handler).is_empty());
    exact_type_edges(&graph, &[("Memory", "Handler", EdgeType::Implements)]);
}

#[test]
fn nested_generic_arguments_and_interface_chains_preserve_only_explicit_direct_parents() {
    let source = r#"
abstract interface class Root<T> {}
abstract interface class Handler<T> implements Root<List<T>> {}
class Memory implements Handler<Map<String, List<int>>> {}
"#;
    let graph = graph_with_facts(&[("lib/nested_interfaces.dart", source)]);
    for (owner, target) in [("Handler", "Root"), ("Memory", "Handler")] {
        let facts = native_heritage(&graph, declared_type(&graph.nodes, owner));
        assert_eq!(
            facts.len(),
            1,
            "nested type arguments are not inherited interfaces: {facts:#?}"
        );
        assert_eq!(
            facts[0].relation_type,
            rgctl_plugin_api::RelationType::Implements
        );
        assert_eq!(
            facts[0]
                .to_qualified_hint
                .as_deref()
                .unwrap_or(&facts[0].to),
            target
        );
    }
    assert!(native_heritage(&graph, declared_type(&graph.nodes, "Root")).is_empty());
    exact_type_edges(
        &graph,
        &[
            ("Handler", "Root", EdgeType::Implements),
            ("Memory", "Handler", EdgeType::Implements),
        ],
    );
}

#[test]
fn unavailable_prefixed_generic_interface_keeps_native_parent_without_local_decoy_capture() {
    // vendor.dart is intentionally undiscovered. Supplying an empty abstract
    // interface Handler<T> there makes this a complete valid Dart program.
    let source = r#"
import 'vendor.dart' as dep;
class Handler {}
class Memory implements dep.Handler<int> {}
"#;
    let graph = graph_with_facts(&[("lib/external_interface.dart", source)]);
    let memory = declared_type(&graph.nodes, "Memory");
    let local = declared_type(&graph.nodes, "Handler");
    let local_decoy_edge = graph.edges.iter().any(|edge| {
        matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements)
            && edge.from == memory.id
            && edge.to == local.id
    });
    let facts = native_heritage(&graph, memory);
    assert_eq!(
        facts.len(),
        1,
        "unavailable parent facts must survive without int/dep fragment parents: {facts:#?}; local decoy edge present: {local_decoy_edge}"
    );
    assert_eq!(
        facts[0].relation_type,
        rgctl_plugin_api::RelationType::Implements
    );
    assert_eq!(
        facts[0]
            .to_qualified_hint
            .as_deref()
            .unwrap_or(&facts[0].to),
        "dep.Handler",
        "the explicit prefix is semantic evidence"
    );
    assert!(
        !local_decoy_edge,
        "an undiscovered external interface cannot select a local same-name decoy"
    );
}

const MIXIN_SUPER_SOURCE: &str = r#"
mixin First { int finish() => 1; }
mixin Second { int finish() => 2; }
class Combined with First, Second {
  int finish() => 3;
  int both() => super.finish() + this.finish();
}
class Reversed with Second, First {
  int finish() => 4;
  int both() => super.finish() + this.finish();
}
"#;

fn mixin_dispatch_graph() -> AcceptanceGraph {
    graph_with_facts(&[
        ("lib/live_mixins.dart", MIXIN_SUPER_SOURCE),
        (
            "lib/unimported_mixins.dart",
            "mixin First { int finish() => 91; } mixin Second { int finish() => 92; }",
        ),
    ])
}

fn mixin_source_method<'a>(nodes: &'a [Node], owner: &str) -> &'a Node {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.qualified_name.as_deref() == Some(owner)
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|file| file.ends_with("lib/live_mixins.dart"))
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "one actual source method {owner}: {nodes:#?}"
    );
    matches[0]
}

#[test]
fn explicit_super_follows_mixin_order_while_this_keeps_the_class_override() {
    let built = mixin_dispatch_graph();
    let nodes = &built.nodes;
    // A second library can legally declare the same mixin names. Its bodies
    // must neither collapse with live declarations nor become call targets.
    let finishes: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == "finish"
                && node.start_byte.is_some()
        })
        .collect();
    assert_eq!(
        finishes.len(),
        6,
        "all source declarations survive library collisions"
    );
    let ids: BTreeSet<_> = finishes.iter().map(|node| node.id).collect();
    assert_eq!(ids.len(), 6);
    for (owner, inherited) in [("Combined", "Second.finish"), ("Reversed", "First.finish")] {
        let caller = mixin_source_method(nodes, &format!("{owner}.both"));
        let own = mixin_source_method(nodes, &format!("{owner}.finish"));
        let parent = mixin_source_method(nodes, inherited);
        let owner_start = MIXIN_SUPER_SOURCE
            .find(&format!("class {owner} with"))
            .unwrap();
        let local = &MIXIN_SUPER_SOURCE[owner_start..];
        for (invocation, target) in [("super.finish()", parent), ("this.finish()", own)] {
            let at = owner_start + local.find(invocation).unwrap();
            assert_eq!(
                call_facts_for_span(&built, "lib/live_mixins.dart", at, at + invocation.len())
                    .len(),
                1,
                "native fact spans the complete {owner} {invocation}"
            );
            let facts = call_facts_at(&built, "lib/live_mixins.dart", at);
            assert_eq!(facts.len(), 1, "retain {owner} {invocation}: {facts:#?}");
            assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
            assert!(!facts[0].indirect_call);
            let (_, site_edges) = graph_from_call_sites(&built, "lib/live_mixins.dart", &[at]);
            exact_calls(nodes, &site_edges, caller, &[target]);
        }
        exact_calls(nodes, &built.edges, caller, &[parent, own]);
    }
}

#[test]
fn mixin_override_edges_are_independent_of_explicit_super_calls() {
    let built = mixin_dispatch_graph();
    for (owner, inherited) in [
        ("Combined.finish", "Second.finish"),
        ("Reversed.finish", "First.finish"),
    ] {
        let child = mixin_source_method(&built.nodes, owner);
        let parent = mixin_source_method(&built.nodes, inherited);
        let actual: BTreeSet<_> = built
            .edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Overrides && edge.from == child.id)
            .map(|edge| edge.to)
            .collect();
        assert_eq!(
            actual,
            BTreeSet::from([parent.id]),
            "nearest applied mixin override for {owner}"
        );
        exact_calls(&built.nodes, &built.edges, child, &[]);
    }
    // Calls never justify fabricating ancestry between the two source mixins.
    let live_types: BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Class
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|file| file.ends_with("lib/live_mixins.dart"))
        })
        .map(|node| node.id)
        .collect();
    let actual: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| {
            matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements)
                && live_types.contains(&edge.from)
        })
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    let ty = |name: &str| {
        let found: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Class
                    && node.name.as_str() == name
                    && node
                        .file_path
                        .as_deref()
                        .is_some_and(|file| file.ends_with("lib/live_mixins.dart"))
            })
            .collect();
        assert_eq!(found.len(), 1);
        found[0].id
    };
    let expected: BTreeSet<_> = [
        ("Combined", "First"),
        ("Combined", "Second"),
        ("Reversed", "Second"),
        ("Reversed", "First"),
    ]
    .into_iter()
    .map(|(from, to)| (ty(from), ty(to), "Implements".to_owned()))
    .collect();
    assert_eq!(
        actual, expected,
        "only explicitly written mixin application edges"
    );
}

mod receiver_binding_contract {
    use super::*;

    fn inventory(built: &AcceptanceGraph, expected: &[(&str, &str)]) {
        let actual: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| {
                assert!(
                    node.start_byte.is_some() && node.end_byte.is_some(),
                    "a missing receiver declaration must not manufacture a callable: {node:#?}"
                );
                let file = node.file_path.as_deref().expect("source callable path");
                let qualified = node
                    .qualified_name
                    .as_deref()
                    .expect("source callable identity");
                (file.strip_prefix("/repo/").unwrap_or(file), qualified)
            })
            .collect();
        let actual_set: BTreeSet<_> = actual.iter().copied().collect();
        assert_eq!(
            actual.len(),
            actual_set.len(),
            "duplicate callable declarations"
        );
        assert_eq!(
            actual_set,
            expected.iter().copied().collect(),
            "preserve precisely the actual callable source inventory"
        );
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        caller: &Node,
        targets: &[&Node],
    ) {
        assert_eq!(source.matches(invocation).count(), 1, "unique invocation");
        let at = source.find(invocation).unwrap();
        let facts = call_facts_for_span(built, file, at, at + invocation.len());
        assert_eq!(
            facts.len(),
            1,
            "retain the complete native invocation {invocation}: {facts:#?}"
        );
        assert_eq!(
            call_facts_at(built, file, at).len(),
            1,
            "one native fact at the original source start"
        );
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        let (nodes, edges) = graph_from_call_sites(built, file, &[at]);
        exact_calls(&nodes, &edges, caller, targets);
    }

    #[test]
    fn dynamic_member_does_not_capture_same_file_free_function() {
        let file = "lib/dynamic_same.dart";
        let source = "int finish() => 99;\nint run(dynamic target) => target.finish();\n";
        let built = graph_with_facts(&[(file, source)]);
        inventory(&built, &[(file, "finish"), (file, "run")]);
        let caller = function(&built.nodes, "run");
        site(&built, file, source, "target.finish()", caller, &[]);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn dynamic_member_does_not_capture_unimported_library_function() {
        let file = "lib/dynamic_cross.dart";
        let source = "int run(dynamic target) => target.finish();\n";
        let built = graph_with_facts(&[
            (file, source),
            ("lib/unrelated.dart", "int finish() => 99;\n"),
        ]);
        inventory(&built, &[(file, "run"), ("lib/unrelated.dart", "finish")]);
        let caller = function(&built.nodes, "run");
        site(&built, file, source, "target.finish()", caller, &[]);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn dynamic_member_does_not_capture_foreign_language_function() {
        let file = "lib/dynamic_foreign.dart";
        let source = "int run(dynamic target) => target.finish();\n";
        let built = graph_with_facts(&[
            (file, source),
            ("native/decoy.c", "int finish(void) { return 99; }\n"),
        ]);
        inventory(
            &built,
            &[(file, "run"), ("native/decoy.c", "decoy::finish")],
        );
        let caller = function(&built.nodes, "run");
        site(&built, file, source, "target.finish()", caller, &[]);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn external_receiver_does_not_capture_unrelated_type_method() {
        // The dependency declares External.finish; its source is undiscovered.
        // No extension is present that could make Other.finish applicable.
        let file = "lib/external_receiver.dart";
        let source = r#"import 'package:vendor/api.dart' as vendor;
class Other { int finish() => 99; }
int run(vendor.External target) => target.finish();
"#;
        let built = graph_with_facts(&[(file, source)]);
        inventory(&built, &[(file, "Other.finish"), (file, "run")]);
        let caller = function(&built.nodes, "run");
        site(&built, file, source, "target.finish()", caller, &[]);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn proven_concrete_receiver_keeps_method_free_and_static_calls() {
        let file = "lib/concrete_receiver.dart";
        let source = r#"class Selected {
  int finish() => 1;
  static int make() => 2;
}
class Other { int finish() => 99; }
int finish() => 3;
int run(Selected target) => target.finish() + finish() + Selected.make();
"#;
        let built = graph_with_facts(&[(file, source)]);
        inventory(
            &built,
            &[
                (file, "Selected.finish"),
                (file, "Selected.make"),
                (file, "Other.finish"),
                (file, "finish"),
                (file, "run"),
            ],
        );
        let caller = function(&built.nodes, "run");
        let method = function(&built.nodes, "Selected.finish");
        let free = function(&built.nodes, "finish");
        let static_method = function(&built.nodes, "Selected.make");
        site(&built, file, source, "target.finish()", caller, &[method]);
        // Restrict the search to the unique free-call expression, since the
        // selector spelling also occurs in member calls and declarations.
        let free_at = source.find("+ finish()").unwrap() + 2;
        assert_eq!(
            call_facts_for_span(&built, file, free_at, free_at + "finish()".len()).len(),
            1
        );
        let (nodes, edges) = graph_from_call_sites(&built, file, &[free_at]);
        exact_calls(&nodes, &edges, caller, &[free]);
        site(
            &built,
            file,
            source,
            "Selected.make()",
            caller,
            &[static_method],
        );
        exact_calls(
            &built.nodes,
            &built.edges,
            caller,
            &[method, free, static_method],
        );
    }

    #[test]
    fn interface_and_generic_bound_calls_keep_only_declared_contract_target() {
        let file = "lib/contract_receiver.dart";
        let source = r#"abstract interface class Reader<T> { T read(); }
class Memory implements Reader<int> { int read() => 1; }
class Other { int read() => 99; }
int viaInterface(Reader<int> target) => target.read();
int viaBound<T extends Reader<int>>(T target) => target.read();
"#;
        let built = graph_with_facts(&[(file, source)]);
        inventory(
            &built,
            &[
                (file, "Reader.read"),
                (file, "Memory.read"),
                (file, "Other.read"),
                (file, "viaInterface"),
                (file, "viaBound"),
            ],
        );
        let contract = function(&built.nodes, "Reader.read");
        for (name, marker) in [
            ("viaInterface", "int viaInterface"),
            ("viaBound", "int viaBound"),
        ] {
            let caller = function(&built.nodes, name);
            let start = source.find(marker).unwrap();
            let at = start + source[start..].find("target.read()").unwrap();
            assert_eq!(
                call_facts_for_span(&built, file, at, at + "target.read()".len()).len(),
                1
            );
            let facts = call_facts_at(&built, file, at);
            assert_eq!(facts.len(), 1);
            assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
            let (nodes, edges) = graph_from_call_sites(&built, file, &[at]);
            exact_calls(&nodes, &edges, caller, &[contract]);
            exact_calls(&built.nodes, &built.edges, caller, &[contract]);
        }
    }
}
