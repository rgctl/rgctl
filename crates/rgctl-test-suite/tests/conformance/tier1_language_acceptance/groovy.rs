//! Audited Groovy plugin units, depth/AST dispatch tests, langfeatures count floors,
//! callable signature identity, closure ordinal stability, and shared class MRO.
//! Existing coverage checks basic same-class calls, annotation/import presence,
//! interface implementation, overloads, inherited dispatch, and closure symbols.
//! Gaps below pin import aliases, complete interface topology, generic calls,
//! closure bindings, GString evaluation, method-pointer creation, explicit super,
//! and rightmost-trait precedence. No unknown dynamic receiver is guessed.
//! The original fixture audit used Groovy 5.0.2; the signature controls also
//! compile/run with cached Groovy 4.0.28. Parser failures for traits/method
//! pointers remain acceptance failures, not invalid Groovy snippets.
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
    assert_eq!(found.len(), 1, "expected one {qualified}: {nodes:#?}");
    found[0]
}

fn declaration<'a>(nodes: &'a [Node], qualified: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type != NodeType::Function
                && node.qualified_name.as_deref() == Some(qualified)
        })
        .collect();
    assert_eq!(found.len(), 1, "expected one type {qualified}: {nodes:#?}");
    found[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &str, expected: &[&str]) {
    let caller = function(nodes, caller);
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = expected
        .iter()
        .map(|qualified| function(nodes, qualified).id)
        .collect();
    assert_eq!(
        actual, expected,
        "wrong Groovy targets for {:?}; nodes={nodes:#?}; edges={edges:#?}",
        caller.qualified_name
    );
}

// Binding identity comes from the actual source declaration, accepting either a
// whole directive span or its grammar's individual binding/specifier span.
fn import_binding_in_source<'a>(
    nodes: &'a [Node],
    file: &str,
    source: &str,
    text: &str,
    kind: NodeType,
) -> &'a Node {
    assert_eq!(
        source.matches(text).count(),
        1,
        "unique logical import declaration"
    );
    let start = source.find(text).unwrap();
    let end = start + text.len();
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == kind
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node.start_byte.zip(node.end_byte).is_some_and(|(s, e)| {
                    let (s, e) = (s as usize, e as usize);
                    (start <= s && s < e && e <= end)
                        || (s <= start
                            && end <= e
                            && source
                                .get(s..start)
                                .is_some_and(|part| part.trim().is_empty())
                            && source
                                .get(end..e)
                                .is_some_and(|part| part.trim().is_empty()))
                })
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected actual source import binding {text:?}: {nodes:#?}"
    );
    matches[0]
}

fn import_source_function<'a>(nodes: &'a [Node], file: &str, name: &str) -> &'a Node {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == name
                && node.start_byte.is_some()
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected source function {file}:{name}: {nodes:#?}"
    );
    matches[0]
}

fn import_call_site(graph: &AcceptanceGraph, file: &str, source: &str, text: &str) -> usize {
    assert_eq!(
        source.matches(text).count(),
        1,
        "unique source import usage"
    );
    let start = source.find(text).unwrap();
    let facts = call_facts_in_span(graph, file, start, start + text.len());
    assert_eq!(
        facts.len(),
        1,
        "imported call must preserve its native source fact: {facts:#?}"
    );
    assert!(
        !facts[0].indirect_call,
        "a named import call is not an unknown callback"
    );
    let extraction = graph
        .extractions
        .iter()
        .find(|file_graph| file_graph.path.ends_with(file))
        .unwrap();
    native_call_span(extraction, facts[0]).unwrap().0
}

#[test]
fn class_import_alias_selects_its_package_among_same_named_classes() {
    let source = "package app\nimport left.Tools as Selected\nclass Runner { int run() { return Selected.finish(); } }\n";
    let result = graph_with_facts(&[
        (
            "left/Tools.groovy",
            "package left\nclass Tools { static int finish() { return 1; } }\n",
        ),
        (
            "right/Tools.groovy",
            "package right\nclass Tools { static int finish() { return 2; } }\n",
        ),
        ("app/Runner.groovy", source),
    ]);

    let (nodes, edges) = (&result.nodes, &result.edges);
    assert_ne!(
        function(nodes, "left.Tools.finish").id,
        function(nodes, "right.Tools.finish").id
    );
    exact_calls(nodes, edges, "app.Runner.run", &["left.Tools.finish"]);

    let site = import_call_site(&result, "app/Runner.groovy", source, "Selected.finish()");
    let (site_nodes, site_edges) = graph_from_call_sites(&result, "app/Runner.groovy", &[site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        "app.Runner.run",
        &["left.Tools.finish"],
    );
    let binding = import_binding_in_source(
        nodes,
        "app/Runner.groovy",
        source,
        "import left.Tools as Selected",
        NodeType::Import,
    );
    assert_import_binding_use(
        edges,
        import_source_function(nodes, "app/Runner.groovy", "run"),
        binding,
    );
    assert_import_binding_search(nodes, edges, binding, "Selected", "left.Tools");
}

#[test]
fn multiple_interface_inheritance_preserves_every_direct_typed_edge() {
    let (nodes, edges) = graph(&[(
        "contracts.groovy",
        r#"
interface Readable { int read(); }
interface Writable { void write(int value); }
interface Store extends Readable, Writable {}
class Base {}
class Memory extends Base implements Store, Runnable {
    int read() { return 1; }
    void write(int value) {}
    void run() {}
}
interface Runnable { void run(); }
"#,
    )]);
    let expected: BTreeSet<_> = [
        ("Store", "Readable", EdgeType::Extends),
        ("Store", "Writable", EdgeType::Extends),
        ("Memory", "Base", EdgeType::Extends),
        ("Memory", "Store", EdgeType::Implements),
        ("Memory", "Runnable", EdgeType::Implements),
    ]
    .into_iter()
    .map(|(from, to, kind)| {
        (
            declaration(&nodes, from).id,
            declaration(&nodes, to).id,
            format!("{kind:?}"),
        )
    })
    .collect();
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    assert_eq!(actual, expected, "incorrect Groovy direct type topology");
}

#[test]
fn inferred_generic_calls_share_one_source_declaration() {
    let source = r#"
class Generic {
    static <T> T identity(T value) { return value; }
    String text() { return identity("one"); }
    Integer number() { return identity(2); }
}
"#;
    let built = graph_with_facts(&[("Generic.groovy", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let target = signature_source(
        nodes,
        "Generic.groovy",
        source,
        "static <T> T identity(T value)",
    );
    signature_site(
        &built,
        "Generic.groovy",
        source,
        ("identity(\"one\")", "identity(\"one\")"),
        (function(nodes, "Generic.text"), &[target]),
    );
    signature_site(
        &built,
        "Generic.groovy",
        source,
        ("identity(2)", "identity(2)"),
        (function(nodes, "Generic.number"), &[target]),
    );
    function(nodes, "Generic.identity");
    exact_calls(nodes, edges, "Generic.text", &["Generic.identity"]);
    exact_calls(nodes, edges, "Generic.number", &["Generic.identity"]);
    exact_calls(nodes, edges, "Generic.identity", &[]);
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "identity")
            .count(),
        1,
        "generic use sites must not duplicate source declarations"
    );
}

#[test]
fn closure_parameter_shadows_the_method_without_leaking_into_its_owner() {
    let (nodes, edges) = graph(&[(
        "Bindings.groovy",
        r#"
class Bindings {
    int helper() { return 1; }
    def run() {
        def callback = { helper -> helper() }
        helper()
        return callback
    }
}
"#,
    )]);
    let helper = function(&nodes, "Bindings.helper");
    let closure = function(&nodes, "Bindings.run.$closure$1");
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == closure.id
            && edge.to == helper.id),
        "unknown closure argument must not bind to the same-named owner method"
    );
    exact_calls(&nodes, &edges, "Bindings.run", &["Bindings.helper"]);
}

#[test]
fn gstring_interpolation_executes_calls_while_plain_strings_and_comments_do_not() {
    let (nodes, edges) = graph(&[(
        "Messages.groovy",
        r#"
class Messages {
    String live() { return "live"; }
    String phantom() { return "unused"; }
    String render() {
        def active = "value: ${live()}"
        def inert = '${phantom()}; class Fake { def invented() {} }'
        // phantom()
        return active + inert
    }
}
"#,
    )]);
    function(&nodes, "Messages.phantom");
    exact_calls(&nodes, &edges, "Messages.render", &["Messages.live"]);
    assert!(
        !nodes
            .iter()
            .any(|node| matches!(node.name.as_str(), "Fake" | "invented")),
        "plain string content invented declarations"
    );
}

#[test]
fn taking_a_method_pointer_does_not_execute_the_referenced_method() {
    let (nodes, edges) = graph(&[(
        "Pointers.groovy",
        r#"
class Pointers {
    int target() { return 1; }
    def capture() { return this.&target; }
    int invoke() { return target(); }
}
"#,
    )]);
    exact_calls(&nodes, &edges, "Pointers.capture", &[]);
    exact_calls(&nodes, &edges, "Pointers.invoke", &["Pointers.target"]);
}

#[test]
fn explicit_super_dispatch_selects_the_parent_despite_override_and_decoy() {
    let source = r#"
class Parent { int value() { return 1; } }
class Decoy { int value() { return 2; } }
class Child extends Parent {
    int value() { return super.value(); }
}
"#;
    let built = graph_with_facts(&[("Inheritance.groovy", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    function(nodes, "Decoy.value");
    exact_calls(nodes, edges, "Child.value", &["Parent.value"]);
    inheritance_site(
        &built,
        "Inheritance.groovy",
        source,
        "super.value()",
        function(nodes, "Child.value"),
        &[function(nodes, "Parent.value")],
    );
}
#[test]
fn last_implemented_trait_wins_same_signature_method_conflicts() {
    let (nodes, edges) = graph(&[(
        "Traits.groovy",
        r#"
trait First { int value() { return 1; } }
trait Last { int value() { return 2; } }
class Choice implements First, Last {
    int run() { return value(); }
}
"#,
    )]);
    // Groovy resolves conflicting concrete trait methods in favor of the last
    // trait in the implements clause. Both declarations must retain identity.
    assert_ne!(
        function(&nodes, "First.value").id,
        function(&nodes, "Last.value").id
    );
    exact_calls(&nodes, &edges, "Choice.run", &["Last.value"]);
}

// Semicolons above isolate semantic contracts from this independent grammar gap.
// A newline separates declarations; only the inline method bodies omit semicolons.
#[test]
fn semicolon_free_inline_method_bodies_keep_their_calls() {
    let (nodes, edges) = graph(&[(
        "Inline.groovy",
        "class Inline {\n    int helper() { return 1 }\n    int run() { return helper() }\n}\n",
    )]);
    exact_calls(&nodes, &edges, "Inline.run", &["Inline.helper"]);
}

// The vendor dependency is intentionally absent from this partial source graph.
// Its import remains a real source binding; unrelated local declarations exist.
fn missing_class_alias_graph() -> (&'static str, AcceptanceGraph) {
    let source = "package app\nimport vendor.Tools as Selected\nclass Missing { int run() { return Selected.finish(); } }\n";
    let result = graph_with_facts(&[
        ("app/Missing.groovy", source),
        (
            "decoy/Tools.groovy",
            "package decoy\nclass Tools { static int finish() { return 1; } }\n",
        ),
        (
            "other/Selected.groovy",
            "package other\nclass Selected { static int finish() { return 2; } }\nclass Local { int outside() { return Selected.finish(); } }\n",
        ),
    ]);
    (source, result)
}

#[test]
fn missing_class_alias_uses_actual_binding_without_decoy_or_cross_file_capture() {
    let (source, result) = missing_class_alias_graph();
    let nodes = &result.nodes;
    let caller = import_source_function(nodes, "app/Missing.groovy", "run");
    let original_name_decoy = import_source_function(nodes, "decoy/Tools.groovy", "finish");
    let alias_decoy = import_source_function(nodes, "other/Selected.groovy", "finish");
    assert_ne!(original_name_decoy.id, alias_decoy.id);
    let site = import_call_site(&result, "app/Missing.groovy", source, "Selected.finish()");
    let (_, site_edges) = graph_from_call_sites(&result, "app/Missing.groovy", &[site]);
    assert!(
        !site_edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls
                && [original_name_decoy.id, alias_decoy.id].contains(&edge.to)),
        "missing imported declaration captured an unrelated original-name/alias decoy: {site_edges:#?}"
    );
    // The alias is absent from this other file. Its own source declaration must
    // win even while another importer has a binding with the same local spelling.
    let outside = import_source_function(nodes, "other/Selected.groovy", "outside");
    let outside_targets: BTreeSet<_> = result
        .edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == outside.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        outside_targets,
        BTreeSet::from([alias_decoy.id]),
        "import alias leaked into another file"
    );
    let binding = import_binding_in_source(
        nodes,
        "app/Missing.groovy",
        source,
        "import vendor.Tools as Selected",
        NodeType::Import,
    );
    assert!(
        !result
            .edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Uses
                && edge.from == outside.id
                && edge.to == binding.id),
        "foreign caller acquired import binding"
    );
    assert_import_binding_use(&result.edges, caller, binding);
}

#[test]
fn missing_class_alias_binding_is_findable_by_alias_and_original_name() {
    let (source, result) = missing_class_alias_graph();
    let binding = import_binding_in_source(
        &result.nodes,
        "app/Missing.groovy",
        source,
        "import vendor.Tools as Selected",
        NodeType::Import,
    );
    assert_import_binding_search(
        &result.nodes,
        &result.edges,
        binding,
        "Selected",
        "vendor.Tools",
    );
}

// Source spans select declarations independently of display signature spelling.
fn signature_source<'a>(nodes: &'a [Node], file: &str, source: &str, prefix: &str) -> &'a Node {
    assert_eq!(
        source.matches(prefix).count(),
        1,
        "unique declaration marker"
    );
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .and_then(|(start, end)| source.get(start as usize..end as usize))
                    .is_some_and(|body| body.trim_start().starts_with(prefix))
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected source declaration {prefix}: {nodes:#?}"
    );
    matches[0]
}

fn signature_site(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    (marker, invocation): (&str, &str),
    (caller, expected): (&Node, &[&Node]),
) {
    assert_eq!(
        source.matches(marker).count(),
        1,
        "unique invocation marker"
    );
    assert_eq!(
        marker.matches(invocation).count(),
        1,
        "unique invocation in marker"
    );
    let at = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    let facts = call_facts_at(built, file, at);
    assert_eq!(
        facts.len(),
        1,
        "retain one original native call at {marker}: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller
            .qualified_name
            .as_deref()
            .unwrap_or(caller.name.as_str()),
        "native call owner"
    );
    assert!(
        !facts[0].indirect_call,
        "known declaration call became an unknown value"
    );
    let (_, edges) = graph_from_call_sites(built, file, &[at]);
    let actual: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(|target| target.id).collect(),
        "wrong isolated source call at {marker}: {edges:#?}"
    );
}

#[test]
fn generic_inference_uses_the_source_owner_and_arity_without_specializing_declarations() {
    let file = "GenericScope.groovy";
    let source = r#"
@groovy.transform.CompileStatic
class GenericScope {
    static <T> T identity(T value) { return value; }
    static <T> T identity(T first, T second) { return first; }
    String text() { return identity("one"); }
    Integer number() { return identity(2); }
    Object unknownValue(Object value) { return identity(value); }
    Integer other() { return OtherScope.identity(3); }
}
@groovy.transform.CompileStatic
class OtherScope {
    static <T> T identity(T other) { return other; }
}
"#;
    let built = graph_with_facts(&[(file, source)]);
    let target = signature_source(&built.nodes, file, source, "static <T> T identity(T value)");
    let wrong_arity = signature_source(
        &built.nodes,
        file,
        source,
        "static <T> T identity(T first, T second)",
    );
    let other = signature_source(&built.nodes, file, source, "static <T> T identity(T other)");
    let inventory: BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name == "identity")
        .map(|node| node.id)
        .collect();
    assert_eq!(
        inventory,
        [target.id, wrong_arity.id, other.id].into_iter().collect()
    );
    assert_eq!(inventory.len(), 3);
    for (owner, invocation, expected) in [
        ("GenericScope.text", "identity(\"one\")", target),
        ("GenericScope.number", "identity(2)", target),
        ("GenericScope.unknownValue", "identity(value)", target),
        ("GenericScope.other", "OtherScope.identity(3)", other),
    ] {
        signature_site(
            &built,
            file,
            source,
            (invocation, invocation),
            (function(&built.nodes, owner), &[expected]),
        );
        let actual: BTreeSet<_> = built
            .edges
            .iter()
            .filter(|edge| {
                edge.edge_type == EdgeType::Calls && edge.from == function(&built.nodes, owner).id
            })
            .map(|edge| edge.to)
            .collect();
        assert_eq!(actual, [expected.id].into_iter().collect());
    }
    let expanded = source.replacen(
        "    String text()",
        "    Boolean flag() { return identity(true); }\n    String text()",
        1,
    );
    let (expanded_nodes, _) = graph(&[(file, expanded.as_str())]);
    for (prefix, original) in [
        ("static <T> T identity(T value)", target),
        ("static <T> T identity(T first, T second)", wrong_arity),
        ("static <T> T identity(T other)", other),
    ] {
        assert_eq!(
            signature_source(&expanded_nodes, file, &expanded, prefix).id,
            original.id
        );
    }
    assert_eq!(
        expanded_nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "identity")
            .count(),
        3
    );
}

#[test]
fn unknown_receiver_retains_the_call_without_claiming_a_known_generic_owner() {
    let file = "UnknownReceiver.groovy";
    let source = r#"
class KnownGeneric {
    static <T> T identity(T value) { return value; }
}
class OtherGeneric {
    static <T> T identity(T other) { return other; }
}
class DynamicCaller {
    Object run(Object target) { return target.identity(1); }
}
"#;
    let single = source.replace(
        "class OtherGeneric {\n    static <T> T identity(T other) { return other; }\n}\n",
        "",
    );
    assert_ne!(single, source);
    // Even a sole same-named generic declaration elsewhere cannot establish
    // the runtime class of this receiver.
    for (source, count) in [(source, 2usize), (single.as_str(), 1usize)] {
        let built = graph_with_facts(&[(file, source)]);
        let mut declarations = vec![signature_source(
            &built.nodes,
            file,
            source,
            "static <T> T identity(T value)",
        )];
        if count == 2 {
            declarations.push(signature_source(
                &built.nodes,
                file,
                source,
                "static <T> T identity(T other)",
            ));
        }
        let candidates: BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Function
                    && node.name == "identity"
                    && node
                        .file_path
                        .as_deref()
                        .is_some_and(|path| path.ends_with(file))
            })
            .map(|node| node.id)
            .collect();
        assert_eq!(
            candidates,
            declarations.iter().map(|node| node.id).collect()
        );
        assert_eq!(candidates.len(), count);
        let caller = function(&built.nodes, "DynamicCaller.run");
        let at = source.find("target.identity(1)").unwrap();
        let facts = call_facts_at(&built, file, at);
        assert_eq!(
            facts.len(),
            1,
            "the unknown receiver call must remain a native source fact"
        );
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        let (nodes, edges) = graph_from_call_sites(&built, file, &[at]);
        for edge in edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        {
            assert!(
                !candidates.contains(&edge.to),
                "unknown receiver captured one of {count} known generic declarations"
            );
            let target = nodes.iter().find(|node| node.id == edge.to).unwrap();
            assert_eq!(
                target
                    .properties
                    .get("is_external_stub")
                    .map(String::as_str),
                Some("true"),
                "unknown endpoint must be marked unresolved"
            );
            assert_eq!(target.file_path.as_deref(), Some("<external>"));
            for owner in declarations
                .iter()
                .copied()
                .chain(std::iter::once(caller))
                .filter_map(|node| {
                    node.qualified_name
                        .as_deref()
                        .and_then(|qualified| qualified.rsplit_once('.').map(|(owner, _)| owner))
                })
            {
                assert!(
                    !target
                        .qualified_name
                        .as_deref()
                        .is_some_and(|qualified| qualified.starts_with(&format!("{owner}."))),
                    "unresolved placeholder claims concrete owner {owner}: {target:#?}"
                );
            }
        }
    }
}

// Inheritance contracts select real source declarations by file and span. Names
// alone are deliberately insufficient in fixtures with unrelated same-name types.
fn inheritance_type<'a>(nodes: &'a [Node], file: &str, name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            matches!(node.node_type, NodeType::Class | NodeType::Interface)
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node.name.as_str() == name
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "unique source type {file}:{name}: {nodes:#?}"
    );
    found[0]
}
fn inheritance_method<'a>(nodes: &'a [Node], file: &str, source: &str, header: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node.start_byte.zip(node.end_byte).is_some_and(|(a, b)| {
                    source
                        .get(a as usize..b as usize)
                        .is_some_and(|text| text.trim_start().starts_with(header))
                })
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "unique source method {file}:{header}: {nodes:#?}"
    );
    found[0]
}
fn inheritance_topology(edges: &[Edge], expected: &[(&Node, &Node, EdgeType)]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    let expected: BTreeSet<_> = expected
        .iter()
        .map(|(from, to, kind)| (from.id, to.id, format!("{kind:?}")))
        .collect();
    assert_eq!(
        actual, expected,
        "exact direct source topology; no transitive, wrong-kind or decoy edges: {edges:#?}"
    );
}
fn inheritance_site(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    invocation: &str,
    caller: &Node,
    expected: &[&Node],
) {
    assert_eq!(
        source.matches(invocation).count(),
        1,
        "unique source invocation {invocation}"
    );
    let start = source.find(invocation).unwrap();
    let end = start + invocation.len();
    let facts = call_facts_for_span(built, file, start, end);
    assert_eq!(
        facts.len(),
        1,
        "retain one original native source call {invocation}: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller.qualified_name.as_deref().unwrap(),
        "actual native call owner"
    );
    assert!(
        !facts[0].indirect_call,
        "explicit declaration receiver must not become unknown callback"
    );
    let (_, edges) = graph_from_call_spans(built, file, &[(start, end)]);
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(|node| node.id).collect(),
        "resolved source declaration at {invocation}; concrete runtime targets cannot be guessed: {edges:#?}"
    );
}
fn inheritance_overrides(edges: &[Edge], method: &Node, expected: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Overrides && edge.from == method.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        expected.iter().map(|node| node.id).collect(),
        "Overrides records declaration relationships independently of Calls: {edges:#?}"
    );
}

#[test]
fn namespaced_diamond_topology_excludes_transitive_edges_and_other_file_namesakes() {
    let types = r#"
package contracts
interface Root { int read(); }
interface Left extends Root {}
interface Right extends Root {}
interface Both extends Left, Right {}
interface Extra { void close(); }
class BaseOwner {}
"#;
    let worker = r#"
package app
class Worker extends contracts.BaseOwner implements contracts.Both, contracts.Extra {
    int read() { return 1; }
    void close() {}
}
"#;
    let decoy = r#"
package decoy
interface Root {}
interface Left {}
interface Right {}
interface Both {}
interface Extra {}
class BaseOwner {}
class Worker {}
"#;
    let built = graph_with_facts(&[
        ("contracts/Types.groovy", types),
        ("app/Worker.groovy", worker),
        ("decoy/Types.groovy", decoy),
    ]);
    let nodes = &built.nodes;
    for name in ["Root", "Left", "Right", "Both", "Extra", "BaseOwner"] {
        let real = inheritance_type(nodes, "contracts/Types.groovy", name);
        let unrelated = inheritance_type(nodes, "decoy/Types.groovy", name);
        assert_ne!(
            real.id, unrelated.id,
            "different source namespaces must retain distinct declarations"
        );
    }
    assert_ne!(
        inheritance_type(nodes, "app/Worker.groovy", "Worker").id,
        inheritance_type(nodes, "decoy/Types.groovy", "Worker").id
    );
    let ty = |name| inheritance_type(nodes, "contracts/Types.groovy", name);
    let actual_worker = inheritance_type(nodes, "app/Worker.groovy", "Worker");
    inheritance_topology(
        &built.edges,
        &[
            (ty("Left"), ty("Root"), EdgeType::Extends),
            (ty("Right"), ty("Root"), EdgeType::Extends),
            (ty("Both"), ty("Left"), EdgeType::Extends),
            (ty("Both"), ty("Right"), EdgeType::Extends),
            (actual_worker, ty("BaseOwner"), EdgeType::Extends),
            (actual_worker, ty("Both"), EdgeType::Implements),
            (actual_worker, ty("Extra"), EdgeType::Implements),
        ],
    );
}

#[test]
fn interface_receiver_calls_the_contract_declaration_without_guessing_a_concrete_implementation() {
    let source = r#"
interface Contract { int value(); }
class First implements Contract { int value() { return 1; } }
class Second implements Contract { int value() { return 2; } }
class Decoy { int value() { return 3; } }
class Invoke { static int run(Contract target) { return target.value(); } }
"#;
    let built = graph_with_facts(&[("InterfaceDispatch.groovy", source)]);
    let nodes = &built.nodes;
    let contract = inheritance_method(nodes, "InterfaceDispatch.groovy", source, "int value();");
    let first = inheritance_method(
        nodes,
        "InterfaceDispatch.groovy",
        source,
        "int value() { return 1; }",
    );
    let second = inheritance_method(
        nodes,
        "InterfaceDispatch.groovy",
        source,
        "int value() { return 2; }",
    );
    let decoy = inheritance_method(
        nodes,
        "InterfaceDispatch.groovy",
        source,
        "int value() { return 3; }",
    );
    let caller = inheritance_method(
        nodes,
        "InterfaceDispatch.groovy",
        source,
        "static int run(Contract target)",
    );
    assert_eq!(
        [contract.id, first.id, second.id, decoy.id]
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len(),
        4,
        "all four source methods must really exist"
    );
    inheritance_site(
        &built,
        "InterfaceDispatch.groovy",
        source,
        "target.value()",
        caller,
        &[contract],
    );
    let actual: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(
        actual,
        [contract.id].into_iter().collect(),
        "runtime concrete implementations are not proven callees"
    );
    // Graph Overrides models implementation of a declared contract as well as
    // source overrides; it does not depend on an `override` keyword being legal.
    inheritance_overrides(&built.edges, first, &[contract]);
    inheritance_overrides(&built.edges, second, &[contract]);
    inheritance_overrides(&built.edges, decoy, &[]);
}

#[test]
fn explicit_parent_chain_targets_the_inherited_source_declaration_and_self_stays_lexical() {
    let source = r#"
package ancestry
class Grand { int value() { return 1; } }
class Middle extends Grand {}
class Child extends Middle {
    int value() { return super.value(); }
    int ordinary() { return value(); }
}
"#;
    let decoy = r#"
package decoy
class Grand { int value() { return 8; } }
class Child extends Grand { int value() { return 9; } }
"#;
    let built = graph_with_facts(&[
        ("parent_chain.groovy", source),
        ("parent_decoy.groovy", decoy),
    ]);
    let nodes = &built.nodes;
    let grand = inheritance_method(
        nodes,
        "parent_chain.groovy",
        source,
        "int value() { return 1; }",
    );
    let child = inheritance_method(
        nodes,
        "parent_chain.groovy",
        source,
        "int value() { return super.value(); }",
    );
    let parent_caller = inheritance_method(
        nodes,
        "parent_chain.groovy",
        source,
        "int value() { return super.value(); }",
    );
    let local_caller = inheritance_method(nodes, "parent_chain.groovy", source, "int ordinary()");
    let decoy_grand = inheritance_type(nodes, "parent_decoy.groovy", "Grand");
    assert_ne!(
        decoy_grand.id,
        inheritance_type(nodes, "parent_chain.groovy", "Grand").id
    );
    assert!(
        !nodes.iter().any(|node| node.node_type == NodeType::Function
            && node
                .file_path
                .as_deref()
                .is_some_and(|path| path.ends_with("parent_chain.groovy"))
            && node.name.as_str() == "value"
            && node
                .qualified_name
                .as_deref()
                .is_some_and(|name| name.contains("Middle."))),
        "an inherited method is the original source declaration, not a fabricated Middle member"
    );
    inheritance_site(
        &built,
        "parent_chain.groovy",
        source,
        "super.value()",
        parent_caller,
        &[grand],
    );
    let marker = "return value();";
    assert_eq!(source.matches(marker).count(), 1);
    let at = source.find(marker).unwrap() + "return ".len();
    let facts = call_facts_for_span(&built, "parent_chain.groovy", at, at + "value()".len());
    assert_eq!(facts.len(), 1, "retain ordinary source call");
    assert_eq!(
        facts[0].from,
        local_caller.qualified_name.as_deref().unwrap()
    );
    let (_, site_edges) =
        graph_from_call_spans(&built, "parent_chain.groovy", &[(at, at + "value()".len())]);
    let actual: BTreeSet<_> = site_edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == local_caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(actual, [child.id].into_iter().collect());
    inheritance_overrides(&built.edges, child, &[grand]);
}

#[path = "groovy_execution.rs"]
mod execution;

mod receiver_binding_contract {
    use super::*;

    fn inventory(built: &AcceptanceGraph, functions: &[&str]) {
        let actual: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| {
                node.qualified_name
                    .as_deref()
                    .expect("source callable name")
            })
            .collect();
        assert_eq!(
            actual.len(),
            functions.len(),
            "no phantom callable declarations: {actual:#?}"
        );
        assert_eq!(
            actual.into_iter().collect::<BTreeSet<_>>(),
            functions.iter().copied().collect()
        );
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        caller: &str,
        expected: &[&str],
    ) {
        assert_eq!(
            source.matches(invocation).count(),
            1,
            "unique exact native invocation"
        );
        let start = source.find(invocation).unwrap();
        let facts = call_facts_for_span(built, file, start, start + invocation.len());
        assert_eq!(
            facts.len(),
            1,
            "preserve native receiver call evidence at {invocation}: {facts:#?}"
        );
        assert_eq!(facts[0].from, caller, "native callable owner");
        let (nodes, edges) =
            graph_from_call_spans(built, file, &[(start, start + invocation.len())]);
        exact_calls(&nodes, &edges, caller, expected);
    }

    #[test]
    fn dynamic_receiver_does_not_capture_a_single_same_file_script_or_class_callable() {
        // Each fixture has exactly one eligible selector decoy. A script method
        // and the caller's own method are separate collision environments.
        for (source, caller, declarations) in [
            (
                r#"
def deliver() { return 1; }
def invoke(def target) { return target.deliver(); }
"#,
                "invoke",
                vec!["deliver", "invoke"],
            ),
            (
                r#"
class LocalCaller {
    int deliver() { return 1; }
    Object invoke(def target) { return target.deliver(); }
}
"#,
                "LocalCaller.invoke",
                vec!["LocalCaller.deliver", "LocalCaller.invoke"],
            ),
        ] {
            let file = "DynamicLocal.groovy";
            let built = graph_with_facts(&[(file, source)]);
            site(&built, file, source, "target.deliver()", caller, &[]);
            inventory(&built, &declarations);
            exact_calls(&built.nodes, &built.edges, caller, &[]);
        }
    }

    #[test]
    fn external_receiver_does_not_capture_a_single_cross_file_method() {
        // java.io.Writer.flush is a valid JDK API; its source is deliberately
        // absent. This does not make the unrelated local method its declaration.
        let file = "ExternalCaller.groovy";
        let source = r#"
class ExternalCaller {
    void invoke(java.io.Writer target) { target.flush(); }
}
"#;
        let built = graph_with_facts(&[
            (file, source),
            (
                "other/Unrelated.groovy",
                "package other;\nclass Unrelated { void flush() {} }\n",
            ),
        ]);
        site(
            &built,
            file,
            source,
            "target.flush()",
            "ExternalCaller.invoke",
            &[],
        );
        inventory(&built, &["ExternalCaller.invoke", "other.Unrelated.flush"]);
        exact_calls(&built.nodes, &built.edges, "ExternalCaller.invoke", &[]);
    }

    #[test]
    fn dynamic_receiver_does_not_capture_a_single_foreign_language_function() {
        let file = "ForeignCollision.groovy";
        let source =
            "class ForeignCaller { Object invoke(def target) { return target.deliver(); } }\n";
        let built = graph_with_facts(&[
            (file, source),
            ("decoy.c", "int deliver(void) { return 1; }\n"),
        ]);
        site(
            &built,
            file,
            source,
            "target.deliver()",
            "ForeignCaller.invoke",
            &[],
        );
        inventory(&built, &["ForeignCaller.invoke", "decoy::deliver"]);
        exact_calls(&built.nodes, &built.edges, "ForeignCaller.invoke", &[]);
    }

    #[test]
    fn concrete_and_explicit_self_receivers_keep_their_source_targets_among_decoys() {
        let file = "ConcreteProof.groovy";
        let source = r#"
@groovy.transform.CompileStatic
class Concrete {
    int deliver() { return 1; }
    int invoke(Concrete target) { return target.deliver(); }
    int own() { return this.deliver(); }
}
class Unrelated { int deliver() { return 2; } }
"#;
        let built = graph_with_facts(&[(file, source)]);
        site(
            &built,
            file,
            source,
            "target.deliver()",
            "Concrete.invoke",
            &["Concrete.deliver"],
        );
        site(
            &built,
            file,
            source,
            "this.deliver()",
            "Concrete.own",
            &["Concrete.deliver"],
        );
        inventory(
            &built,
            &[
                "Concrete.deliver",
                "Concrete.invoke",
                "Concrete.own",
                "Unrelated.deliver",
            ],
        );
        for caller in ["Concrete.invoke", "Concrete.own"] {
            exact_calls(&built.nodes, &built.edges, caller, &["Concrete.deliver"]);
        }
    }

    #[test]
    fn interface_and_generic_owner_receivers_keep_exact_declaration_contracts() {
        let file = "SourceContracts.groovy";
        let source = r#"
interface Delivery { int deliver(); }
class DeliveryImpl implements Delivery { int deliver() { return 1; } }
class DeliveryDecoy { int deliver() { return 2; } }
class GenericBox<T> { T echo(T value) { return value; } }
class EchoDecoy { String echo(String value) { return value; } }
@groovy.transform.CompileStatic
class ContractCaller {
    int contract(Delivery target) { return target.deliver(); }
    String generic(GenericBox<String> target) { return target.echo("ok"); }
}
"#;
        let built = graph_with_facts(&[(file, source)]);
        site(
            &built,
            file,
            source,
            "target.deliver()",
            "ContractCaller.contract",
            &["Delivery.deliver"],
        );
        site(
            &built,
            file,
            source,
            "target.echo(\"ok\")",
            "ContractCaller.generic",
            &["GenericBox.echo"],
        );
        inventory(
            &built,
            &[
                "Delivery.deliver",
                "DeliveryImpl.deliver",
                "DeliveryDecoy.deliver",
                "GenericBox.echo",
                "EchoDecoy.echo",
                "ContractCaller.contract",
                "ContractCaller.generic",
            ],
        );
        exact_calls(
            &built.nodes,
            &built.edges,
            "ContractCaller.contract",
            &["Delivery.deliver"],
        );
        exact_calls(
            &built.nodes,
            &built.edges,
            "ContractCaller.generic",
            &["GenericBox.echo"],
        );
    }

    #[test]
    fn script_methods_and_explicit_static_calls_still_resolve() {
        let file = "ScriptCalls.groovy";
        let source = r#"
def finish() { return 1; }
def invoke() { return finish(); }
def qualified() { return StaticOwner.finish(); }
class StaticOwner { static int finish() { return 2; } }
class Decoy { static int finish() { return 3; } }
"#;
        let built = graph_with_facts(&[(file, source)]);
        // The unqualified invocation is selected by its full source context so
        // the suffix of StaticOwner.finish() cannot satisfy the evidence check.
        let marker = "return finish();";
        let start = source.find(marker).unwrap() + "return ".len();
        let facts = call_facts_for_span(&built, file, start, start + "finish()".len());
        assert_eq!(facts.len(), 1, "retain genuine script method invocation");
        assert_eq!(facts[0].from, "invoke");
        let (nodes, edges) =
            graph_from_call_spans(&built, file, &[(start, start + "finish()".len())]);
        exact_calls(&nodes, &edges, "invoke", &["finish"]);
        site(
            &built,
            file,
            source,
            "StaticOwner.finish()",
            "qualified",
            &["StaticOwner.finish"],
        );
        inventory(
            &built,
            &[
                "finish",
                "invoke",
                "qualified",
                "StaticOwner.finish",
                "Decoy.finish",
            ],
        );
        exact_calls(&built.nodes, &built.edges, "invoke", &["finish"]);
        exact_calls(
            &built.nodes,
            &built.edges,
            "qualified",
            &["StaticOwner.finish"],
        );
    }
}
