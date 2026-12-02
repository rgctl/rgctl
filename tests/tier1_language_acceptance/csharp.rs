//! Audited C# plugin units, `csharp_depth_extraction`, `csharp_langfeatures`,
//! Tier 1 callable identity, and shared MRO tests. Existing contracts cover
//! fields/records/events, namespace FQNs, literal overloads, generic arity identity,
//! basic inheritance and receiver hints, mostly presence/count assertions.
//! New contracts pin alias collisions, interface topology, explicit implementation
//! identity, generic call selection, shadowing, local-function ownership,
//! reopened partial classes, and executable interpolation versus literal syntax.
use super::*;
use std::collections::BTreeSet;

fn method<'a>(nodes: &'a [Node], qualified: &str) -> &'a Node {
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
        "expected unique method {qualified}: {nodes:#?}"
    );
    found[0]
}

fn type_named<'a>(nodes: &'a [Node], name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            matches!(node.node_type, NodeType::Class | NodeType::Interface)
                && node.name.as_str() == name
        })
        .collect();
    assert_eq!(found.len(), 1, "expected unique type {name}: {nodes:#?}");
    found[0]
}

fn declaration_containing<'a>(nodes: &'a [Node], source: &str, text: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.contains(text))
                    })
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected one declaration containing {text:?}: {nodes:#?}"
    );
    found[0]
}

fn declaration_in_file<'a>(nodes: &'a [Node], file: &str, source: &str, text: &str) -> &'a Node {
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
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.contains(text))
                    })
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected actual source declaration {file}:{text}"
    );
    matches[0]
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
        "wrong callees for {caller:?}; nodes={nodes:#?}; edges={edges:#?}"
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

// Project only an actual native call from its unique written source site. This
// catches erased/mis-owned calls that a caller-level set could otherwise hide.
#[allow(clippy::too_many_arguments)]
fn signature_site_graph(
    graph: &AcceptanceGraph,
    file: &str,
    source: &str,
    marker: &str,
    call: &str,
    caller: &Node,
    explicit_arity: Option<usize>,
    indirect: bool,
) -> (Vec<Node>, Vec<Edge>) {
    assert_eq!(source.matches(marker).count(), 1, "unique caller marker");
    assert_eq!(marker.matches(call).count(), 1, "unique call within marker");
    let start = source.find(marker).unwrap() + marker.find(call).unwrap();
    let facts = call_facts_in_span(graph, file, start, start + call.len());
    assert_eq!(
        facts.len(),
        1,
        "source call must retain exactly one native fact: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller
            .qualified_name
            .as_deref()
            .unwrap_or(caller.name.as_str()),
        "native call has wrong source owner"
    );
    assert_eq!(
        facts[0].indirect_call, indirect,
        "named versus callback call provenance"
    );
    assert_eq!(
        facts[0].explicit_generic_arity_val(),
        explicit_arity,
        "explicit source type argument count"
    );
    let extraction = graph
        .extractions
        .iter()
        .find(|extraction| extraction.path.ends_with(file))
        .unwrap();
    let (site, _) = native_call_span(extraction, facts[0]).unwrap();
    assert_eq!(
        site, start,
        "call-site span must start at callee, not a type argument or value argument"
    );
    graph_from_call_sites(graph, file, &[site])
}

#[test]
fn using_type_alias_selects_its_namespace_among_same_named_classes() {
    let source = "using Chosen = Left.Tools; namespace App { public class Runner { public void Run() { Chosen.Finish(); } } }";
    let result = graph_with_facts(&[
        (
            "Left/Tools.cs",
            "namespace Left { public static class Tools { public static void Finish() {} } }",
        ),
        (
            "Right/Tools.cs",
            "namespace Right { public static class Tools { public static void Finish() {} } }",
        ),
        ("App/Runner.cs", source),
    ]);

    let (nodes, edges) = (&result.nodes, &result.edges);
    let selected = method(nodes, "Left.Tools.Finish");
    let decoy = method(nodes, "Right.Tools.Finish");
    assert_ne!(selected.id, decoy.id);
    exact_calls(nodes, edges, method(nodes, "App.Runner.Run"), &[selected]);

    let site = import_call_site(&result, "App/Runner.cs", source, "Chosen.Finish()");
    let (site_nodes, site_edges) = graph_from_call_sites(&result, "App/Runner.cs", &[site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        method(&site_nodes, "App.Runner.Run"),
        &[method(&site_nodes, "Left.Tools.Finish")],
    );
    let binding = import_binding_in_source(
        nodes,
        "App/Runner.cs",
        source,
        "using Chosen = Left.Tools;",
        NodeType::Import,
    );
    assert_import_binding_use(
        edges,
        import_source_function(nodes, "App/Runner.cs", "Run"),
        binding,
    );
    assert_import_binding_search(nodes, edges, binding, "Chosen", "Left.Tools");
}

#[test]
fn interface_bases_and_class_implementation_have_exact_direct_edges() {
    let (nodes, edges) = graph(&[(
        "Hierarchy.cs",
        r#"
interface ILeft { void Left(); }
interface IRight { void Right(); }
interface ICombined : ILeft, IRight {}
class Base {}
class Worker : Base, ICombined {
    public void Left() {}
    public void Right() {}
}
"#,
    )]);
    let combined = type_named(&nodes, "ICombined");
    let worker = type_named(&nodes, "Worker");
    let expected: BTreeSet<_> = [
        (combined.id, type_named(&nodes, "ILeft").id, "Extends"),
        (combined.id, type_named(&nodes, "IRight").id, "Extends"),
        (worker.id, type_named(&nodes, "Base").id, "Extends"),
        (worker.id, combined.id, "Implements"),
    ]
    .into_iter()
    .map(|(from, to, kind)| (from, to, kind.to_owned()))
    .collect();
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| matches!(edge.edge_type, EdgeType::Extends | EdgeType::Implements))
        .map(|edge| (edge.from, edge.to, format!("{:?}", edge.edge_type)))
        .collect();
    assert_eq!(
        actual, expected,
        "incorrect direct C# type hierarchy: {nodes:#?}"
    );
}

#[test]
fn explicit_interface_implementations_and_public_method_do_not_collapse() {
    let source = r#"
interface ILeft { void Finish(); }
interface IRight { void Finish(); }
sealed class Worker : ILeft, IRight {
    void ILeft.Finish() {}
    void IRight.Finish() {}
    public void Finish() {}
}
"#;
    let (nodes, edges) = graph(&[("Explicit.cs", source)]);
    let left = declaration_containing(&nodes, source, "void ILeft.Finish()");
    let right = declaration_containing(&nodes, source, "void IRight.Finish()");
    let public = declaration_containing(&nodes, source, "public void Finish()");
    assert_eq!(
        BTreeSet::from([left.id, right.id, public.id]).len(),
        3,
        "explicit interface qualifiers are part of method identity"
    );
    let owner = type_named(&nodes, "Worker");
    for implementation in [left, right, public] {
        assert!(
            edges.iter().any(|edge| edge.edge_type == EdgeType::Contains
                && edge.from == owner.id
                && edge.to == implementation.id),
            "implementation belongs to Worker, not the interface: {implementation:?}"
        );
        // Restrict semantic type owners; file/module bookkeeping is independent.
        let type_ids: BTreeSet<_> = nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.node_type,
                    NodeType::Class | NodeType::Interface | NodeType::Struct | NodeType::Enum
                )
            })
            .map(|n| n.id)
            .collect();
        let actual: BTreeSet<_> = edges
            .iter()
            .filter(|e| {
                e.edge_type == EdgeType::Contains
                    && e.to == implementation.id
                    && type_ids.contains(&e.from)
            })
            .map(|e| e.from)
            .collect();
        assert_eq!(
            actual,
            BTreeSet::from([owner.id]),
            "incorrect implementation type owner"
        );
    }
    let shifted = format!("// padding\n\n{source}");
    let (shifted_nodes, _) = graph(&[("Explicit.cs", &shifted)]);
    for text in [
        "void ILeft.Finish()",
        "void IRight.Finish()",
        "public void Finish()",
    ] {
        assert_eq!(
            declaration_containing(&nodes, source, text).id,
            declaration_containing(&shifted_nodes, &shifted, text).id,
            "line-only changes must preserve source declaration identity"
        );
    }
}

#[test]
fn generic_type_argument_arity_selects_the_corresponding_source_method() {
    let source = r#"
class Generic {
    public static T Select<T>() { return default(T); }
    public static T Select<T, U>() { return default(T); }
    public static int One() { return Select<int>(); }
    public static int Two() { return Select<int, string>(); }
}
"#;
    let result = graph_with_facts(&[
        ("Generic.cs", source),
        (
            "Other.cs",
            "class Other { public static V Select<V>() { return default(V); } }\n",
        ),
    ]);
    let (nodes, edges) = (&result.nodes, &result.edges);
    let one = declaration_in_file(nodes, "Generic.cs", source, "static T Select<T>()");
    let two = declaration_in_file(nodes, "Generic.cs", source, "static T Select<T, U>()");
    assert_ne!(one.id, two.id);
    let written: BTreeSet<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.start_byte.is_some()
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|file| file.ends_with("Generic.cs"))
        })
        .map(|node| node.id)
        .collect();
    assert_eq!(
        written,
        BTreeSet::from([
            one.id,
            two.id,
            method(nodes, "Generic.One").id,
            method(nodes, "Generic.Two").id
        ]),
        "generic calls must not manufacture extra source declarations"
    );

    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function
                && node.name.as_str() == "Select"
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|file| file.ends_with("Generic.cs")))
            .count(),
        2,
        "constructed generic calls do not create source declarations"
    );
    exact_calls(nodes, edges, method(nodes, "Generic.One"), &[one]);
    exact_calls(nodes, edges, method(nodes, "Generic.Two"), &[two]);

    for (name, call, arity, target) in [
        ("One", "Select<int>()", 1, one),
        ("Two", "Select<int, string>()", 2, two),
    ] {
        let marker = format!("public static int {name}() {{ return {call}; }}");
        let (site_nodes, site_edges) = signature_site_graph(
            &result,
            "Generic.cs",
            source,
            &marker,
            call,
            method(nodes, &format!("Generic.{name}")),
            Some(arity),
            false,
        );
        exact_calls(
            &site_nodes,
            &site_edges,
            method(&site_nodes, &format!("Generic.{name}")),
            &[target],
        );
    }
}

#[test]
fn receiver_parameter_shadows_field_but_explicit_this_selects_field() {
    let (nodes, edges) = graph(&[(
        "Shadow.cs",
        r#"
class FieldTarget { public void Finish() {} }
class ParameterTarget { public void Finish() {} }
class Shadow {
    FieldTarget receiver;
    void Parameter(ParameterTarget receiver) { receiver.Finish(); }
    void Field(ParameterTarget receiver) { this.receiver.Finish(); }
}
"#,
    )]);
    exact_calls(
        &nodes,
        &edges,
        method(&nodes, "Shadow.Parameter"),
        &[method(&nodes, "ParameterTarget.Finish")],
    );
    exact_calls(
        &nodes,
        &edges,
        method(&nodes, "Shadow.Field"),
        &[method(&nodes, "FieldTarget.Finish")],
    );
}

#[test]
fn local_function_shadows_member_without_stealing_its_call_ownership() {
    let source = r#"
class LocalScope {
    static void MemberTarget() {}
    static void LocalTarget() {}
    static void Finish() { MemberTarget(); }
    static void Run() {
        void Finish() { LocalTarget(); }
        Finish();
    }
}
"#;
    let (nodes, edges) = graph(&[("LocalScope.cs", source)]);
    // A declaration span for Run includes its local declaration; select Finish
    // by its own name too so containment cannot accidentally choose the owner.
    let local: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == "Finish"
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.contains("LocalTarget();"))
                    })
        })
        .collect();
    assert_eq!(local.len(), 1, "missing scoped local Finish: {nodes:#?}");
    let members: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == "Finish"
                && node.id != local[0].id
        })
        .collect();
    assert_eq!(
        members.len(),
        1,
        "local function collapsed into member: {nodes:#?}"
    );
    exact_calls(
        &nodes,
        &edges,
        method(&nodes, "LocalScope.Run"),
        &[local[0]],
    );
    exact_calls(
        &nodes,
        &edges,
        local[0],
        &[method(&nodes, "LocalScope.LocalTarget")],
    );
    exact_calls(
        &nodes,
        &edges,
        members[0],
        &[method(&nodes, "LocalScope.MemberTarget")],
    );
    assert!(
        edges.iter().any(|e| e.edge_type == EdgeType::Contains
            && e.from == method(&nodes, "LocalScope.Run").id
            && e.to == local[0].id),
        "local declaration must retain its enclosing callable owner"
    );
    let shifted = format!("// padding\n\n{source}");
    let (shifted_nodes, _) = graph(&[("LocalScope.cs", &shifted)]);
    for original in [local[0], members[0]] {
        assert!(
            shifted_nodes.iter().any(|n| n.id == original.id),
            "line-only change altered local/member identity"
        );
    }
}

#[test]
fn partial_class_binds_a_method_from_another_file_without_same_name_decoy() {
    let (nodes, edges) = graph(&[
        (
            "App/Worker.Part1.cs",
            "namespace App { partial class Worker { void Finish() {} } }",
        ),
        (
            "App/Worker.Part2.cs",
            "namespace App { partial class Worker { void Run() { Finish(); } } }",
        ),
        (
            "App/Other.cs",
            "namespace App { class Other { void Finish() {} } }",
        ),
    ]);
    let selected = method(&nodes, "App.Worker.Finish");
    let decoy = method(&nodes, "App.Other.Finish");
    assert_ne!(selected.id, decoy.id);
    exact_calls(
        &nodes,
        &edges,
        method(&nodes, "App.Worker.Run"),
        &[selected],
    );
}

#[test]
fn interpolation_calls_execute_but_nameof_and_raw_strings_do_not() {
    let (nodes, edges) = graph(&[(
        "Literals.cs",
        r####"
class Literals {
    static int Live() { return 1; }
    static int Phantom() { return 2; }
    static string Run() {
        string name = nameof(Phantom);
        string raw = """Phantom(); class Fake { void Fabricated() {} }""";
        // Phantom();
        return $"{Live()} {name} {raw}";
    }
}
"####,
    )]);
    exact_calls(
        &nodes,
        &edges,
        method(&nodes, "Literals.Run"),
        &[method(&nodes, "Literals.Live")],
    );
    assert!(
        !nodes
            .iter()
            .any(|node| matches!(node.name.as_str(), "Fake" | "Fabricated")),
        "literal contents produced declarations"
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
fn sibling_block_local_functions_keep_distinct_owners_and_call_sites() {
    let source = r#"
class Siblings {
    static void FirstTarget() {}
    static void SecondTarget() {}
    static void Run() {
        { void Finish() { FirstTarget(); } /* first */ Finish(); }
        { void Finish() { SecondTarget(); } /* second */ Finish(); }
    }
}
"#;
    let built = graph_with_facts(&[("Siblings.cs", source)]);
    let nodes = &built.nodes;
    let local = |text: &str| {
        let matches: Vec<_> = nodes
            .iter()
            .filter(|n| {
                n.node_type == NodeType::Function
                    && n.name.as_str() == "Finish"
                    && n.start_byte.zip(n.end_byte).is_some_and(|(a, b)| {
                        source
                            .get(a as usize..b as usize)
                            .is_some_and(|s| s.contains(text))
                    })
            })
            .collect();
        assert_eq!(matches.len(), 1, "missing local {text}");
        matches[0]
    };
    let first = local("FirstTarget();");
    let second = local("SecondTarget();");
    assert_ne!(first.id, second.id);
    let run = method(nodes, "Siblings.Run");
    exact_calls(nodes, &built.edges, run, &[first, second]);
    exact_calls(
        nodes,
        &built.edges,
        first,
        &[method(nodes, "Siblings.FirstTarget")],
    );
    exact_calls(
        nodes,
        &built.edges,
        second,
        &[method(nodes, "Siblings.SecondTarget")],
    );
    prove_site(
        &built,
        "Siblings.cs",
        source,
        ("/* first */ Finish();", "Finish()", false),
        (run, &[first]),
    );
    prove_site(
        &built,
        "Siblings.cs",
        source,
        ("/* second */ Finish();", "Finish()", false),
        (run, &[second]),
    );
}

#[test]
fn local_function_explicit_this_preserves_field_receiver_under_parameter_shadow() {
    let source = r#"
class FieldTarget { public void Finish() {} }
class ParameterTarget { public void Finish() {} }
class LocalField {
    FieldTarget receiver;
    void Run(ParameterTarget receiver) {
        void Local() { this.receiver.Finish(); }
        Local();
    }
}
"#;
    let built = graph_with_facts(&[("LocalField.cs", source)]);
    let nodes = &built.nodes;
    let locals: Vec<_> = nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Function && n.name.as_str() == "Local")
        .collect();
    assert_eq!(locals.len(), 1);
    let local = locals[0];
    exact_calls(
        nodes,
        &built.edges,
        method(nodes, "LocalField.Run"),
        &[local],
    );
    exact_calls(
        nodes,
        &built.edges,
        local,
        &[method(nodes, "FieldTarget.Finish")],
    );
    prove_site(
        &built,
        "LocalField.cs",
        source,
        ("this.receiver.Finish();", "this.receiver.Finish()", false),
        (local, &[method(nodes, "FieldTarget.Finish")]),
    );
}

// The vendor dependency is intentionally absent from this partial source graph.
// Its import remains a real source binding; unrelated local declarations exist.
fn missing_type_alias_graph() -> (&'static str, AcceptanceGraph) {
    let source = "using Chosen = Vendor.Tools;\nnamespace App { public class Client { public void Run() { Chosen.Finish(); } } }\n";
    let result = graph_with_facts(&[
        ("App/Missing.cs", source),
        (
            "Decoy/Tools.cs",
            "namespace Decoy { public static class Tools { public static void Finish() {} } }\n",
        ),
        (
            "Other/Chosen.cs",
            "namespace Other { public static class Chosen { public static void Finish() {} } public class Client { public void Outside() { Chosen.Finish(); } } }\n",
        ),
    ]);
    (source, result)
}

#[test]
fn missing_type_alias_uses_actual_binding_without_decoy_or_cross_file_capture() {
    let (source, result) = missing_type_alias_graph();
    let nodes = &result.nodes;
    let caller = import_source_function(nodes, "App/Missing.cs", "Run");
    let original_name_decoy = import_source_function(nodes, "Decoy/Tools.cs", "Finish");
    let alias_decoy = import_source_function(nodes, "Other/Chosen.cs", "Finish");
    assert_ne!(original_name_decoy.id, alias_decoy.id);
    let site = import_call_site(&result, "App/Missing.cs", source, "Chosen.Finish()");
    let (_, site_edges) = graph_from_call_sites(&result, "App/Missing.cs", &[site]);
    assert!(
        !site_edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls
                && [original_name_decoy.id, alias_decoy.id].contains(&edge.to)),
        "missing imported declaration captured an unrelated original-name/alias decoy: {site_edges:#?}"
    );
    // The alias is absent from this other file. Its own source declaration must
    // win even while another importer has a binding with the same local spelling.
    let outside = import_source_function(nodes, "Other/Chosen.cs", "Outside");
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
        "App/Missing.cs",
        source,
        "using Chosen = Vendor.Tools;",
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
fn missing_type_alias_binding_is_findable_by_alias_and_original_name() {
    let (source, result) = missing_type_alias_graph();
    let binding = import_binding_in_source(
        &result.nodes,
        "App/Missing.cs",
        source,
        "using Chosen = Vendor.Tools;",
        NodeType::Import,
    );
    assert_import_binding_search(
        &result.nodes,
        &result.edges,
        binding,
        "Chosen",
        "Vendor.Tools",
    );
}

#[test]
fn generic_inference_and_explicit_calls_share_source_identity_with_concrete_decoys() {
    let source = r#"
class OtherGeneric {
    public static U Identity<U>(U item) { return item; }
}
class GenericControl {
    public static T Identity<T>(T value) { return value; }
    public static string Identity(string value) { return value; }
    public static int Inferred() { return Identity(1); }
    public static int Explicit() { return Identity<int>(2); }
    public static string Concrete() { return Identity("x"); }
}
"#;
    let result = graph_with_facts(&[("Inference.cs", source)]);
    let (nodes, edges) = (&result.nodes, &result.edges);
    let generic = declaration_containing(nodes, source, "T Identity<T>(T value)");
    let concrete = declaration_containing(nodes, source, "string Identity(string value)");
    let decoy = declaration_containing(nodes, source, "U Identity<U>(U item)");
    assert_eq!(BTreeSet::from([generic.id, concrete.id, decoy.id]).len(), 3);
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "Identity")
            .count(),
        3,
        "constructed/inferred generics must not invent source definitions"
    );
    for (name, ty, call, arity, target) in [
        ("Inferred", "int", "Identity(1)", None, generic),
        ("Explicit", "int", "Identity<int>(2)", Some(1), generic),
        ("Concrete", "string", r#"Identity("x")"#, None, concrete),
    ] {
        let caller = method(nodes, &format!("GenericControl.{name}"));
        exact_calls(nodes, edges, caller, &[target]);
        let marker = format!("public static {ty} {name}() {{ return {call}; }}");
        let (site_nodes, site_edges) = signature_site_graph(
            &result,
            "Inference.cs",
            source,
            &marker,
            call,
            caller,
            arity,
            false,
        );
        exact_calls(&site_nodes, &site_edges, caller, &[target]);
    }
    let edited = format!(
        "// earlier trivia\n{}",
        source.replace("return value;", "return value; /* body changed */")
    );
    let (edited_nodes, _) = graph(&[("Inference.cs", &edited)]);
    for (header, original) in [
        ("T Identity<T>(T value)", generic),
        ("string Identity(string value)", concrete),
        ("U Identity<U>(U item)", decoy),
    ] {
        assert_eq!(
            declaration_containing(&edited_nodes, &edited, header).id,
            original.id,
            "body/trivia changes must preserve declaration identity"
        );
    }
}

#[test]
fn callback_parameter_shadows_generic_and_nongeneric_methods_only_in_its_scope() {
    let source = r#"
class GenericShadow {
    public static int Select() { return 1; }
    public static int Select<T>() { return 2; }
    public static int Invoke(System.Func<int> Select) { return Select(); }
    public static int Known() { return Select<int>(); }
    public static int Ordinary() { return Select(); }
}
"#;
    let result = graph_with_facts(&[("GenericShadow.cs", source)]);
    let nodes = &result.nodes;
    let generic = declaration_containing(nodes, source, "int Select<T>()");
    let nongeneric = declaration_containing(nodes, source, "int Select()");
    assert_ne!(generic.id, nongeneric.id);
    for (name, marker, call, arity, indirect, target) in [
        (
            "Invoke",
            "public static int Invoke(System.Func<int> Select) { return Select(); }",
            "Select()",
            None,
            true,
            None,
        ),
        (
            "Known",
            "public static int Known() { return Select<int>(); }",
            "Select<int>()",
            Some(1),
            false,
            Some(generic),
        ),
        (
            "Ordinary",
            "public static int Ordinary() { return Select(); }",
            "Select()",
            None,
            false,
            Some(nongeneric),
        ),
    ] {
        let caller = method(nodes, &format!("GenericShadow.{name}"));
        let targets: Vec<_> = target.into_iter().collect();
        let (site_nodes, site_edges) = signature_site_graph(
            &result,
            "GenericShadow.cs",
            source,
            marker,
            call,
            caller,
            arity,
            indirect,
        );
        exact_calls(&site_nodes, &site_edges, caller, &targets);
        exact_calls(nodes, &result.edges, caller, &targets);
    }
}

#[test]
fn only_declared_type_parameters_match_generic_arguments_not_concrete_class_t() {
    let source = r#"
class T {}
class GenericParameterControl {
    public static int Pick<X>(X value) { return 1; }
    public static int Pick(T value) { return 2; }
    public static int Inferred() { return Pick("x"); }
    public static int Explicit() { return Pick<string>("x"); }
    public static int Concrete(T value) { return Pick(value); }
    public static int Forward<T>(T value) { return Pick(value); }
}
"#;
    let result = graph_with_facts(&[("DeclaredParameters.cs", source)]);
    let nodes = &result.nodes;
    type_named(nodes, "T");
    let generic = declaration_containing(nodes, source, "int Pick<X>(X value)");
    let concrete = declaration_containing(nodes, source, "int Pick(T value)");
    assert_ne!(generic.id, concrete.id);
    for (name, marker, call, arity, target) in [
        (
            "Inferred",
            r#"public static int Inferred() { return Pick("x"); }"#,
            r#"Pick("x")"#,
            None,
            generic,
        ),
        (
            "Explicit",
            r#"public static int Explicit() { return Pick<string>("x"); }"#,
            r#"Pick<string>("x")"#,
            Some(1),
            generic,
        ),
        (
            "Concrete",
            "public static int Concrete(T value) { return Pick(value); }",
            "Pick(value)",
            None,
            concrete,
        ),
        (
            "Forward",
            "public static int Forward<T>(T value) { return Pick(value); }",
            "Pick(value)",
            None,
            generic,
        ),
    ] {
        let caller = method(nodes, &format!("GenericParameterControl.{name}"));
        exact_calls(nodes, &result.edges, caller, &[target]);
        let (site_nodes, site_edges) = signature_site_graph(
            &result,
            "DeclaredParameters.cs",
            source,
            marker,
            call,
            caller,
            arity,
            false,
        );
        exact_calls(&site_nodes, &site_edges, caller, &[target]);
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
namespace Contracts {
interface Root { int Read(); }
interface Left : Root {}
interface Right : Root {}
interface Both : Left, Right {}
interface Extra { void Close(); }
class BaseOwner {}
}
"#;
    let worker = r#"
namespace App {
class Worker : Contracts.BaseOwner, Contracts.Both, Contracts.Extra {
    public int Read() { return 1; }
    public void Close() {}
}
}
"#;
    let decoy = r#"
namespace Decoy {
interface Root {}
interface Left {}
interface Right {}
interface Both {}
interface Extra {}
class BaseOwner {}
class Worker {}
}
"#;
    let built = graph_with_facts(&[
        ("contracts/Types.cs", types),
        ("app/Worker.cs", worker),
        ("decoy/Types.cs", decoy),
    ]);
    let nodes = &built.nodes;
    for name in ["Root", "Left", "Right", "Both", "Extra", "BaseOwner"] {
        let real = inheritance_type(nodes, "contracts/Types.cs", name);
        let unrelated = inheritance_type(nodes, "decoy/Types.cs", name);
        assert_ne!(
            real.id, unrelated.id,
            "different source namespaces must retain distinct declarations"
        );
    }
    assert_ne!(
        inheritance_type(nodes, "app/Worker.cs", "Worker").id,
        inheritance_type(nodes, "decoy/Types.cs", "Worker").id
    );
    let ty = |name| inheritance_type(nodes, "contracts/Types.cs", name);
    let actual_worker = inheritance_type(nodes, "app/Worker.cs", "Worker");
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
interface Contract { int Value(); }
class First : Contract { public int Value() { return 1; } }
class Second : Contract { public int Value() { return 2; } }
class Decoy { public int Value() { return 3; } }
class Invoke { public static int Run(Contract target) { return target.Value(); } }
"#;
    let built = graph_with_facts(&[("InterfaceDispatch.cs", source)]);
    let nodes = &built.nodes;
    let contract = inheritance_method(nodes, "InterfaceDispatch.cs", source, "int Value();");
    let first = inheritance_method(
        nodes,
        "InterfaceDispatch.cs",
        source,
        "public int Value() { return 1; }",
    );
    let second = inheritance_method(
        nodes,
        "InterfaceDispatch.cs",
        source,
        "public int Value() { return 2; }",
    );
    let decoy = inheritance_method(
        nodes,
        "InterfaceDispatch.cs",
        source,
        "public int Value() { return 3; }",
    );
    let caller = inheritance_method(
        nodes,
        "InterfaceDispatch.cs",
        source,
        "public static int Run(Contract target)",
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
        "InterfaceDispatch.cs",
        source,
        "target.Value()",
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
namespace Ancestry {
class Grand { public virtual int Value() { return 1; } }
class Middle : Grand {}
class Child : Middle {
    public override int Value() { return base.Value(); }
    public int Ordinary() { return Value(); }
}
}
"#;
    let decoy = r#"
namespace Decoy {
class Grand { public virtual int Value() { return 8; } }
class Child : Grand { public override int Value() { return 9; } }
}
"#;
    let built = graph_with_facts(&[("parent_chain.cs", source), ("parent_decoy.cs", decoy)]);
    let nodes = &built.nodes;
    let grand = inheritance_method(
        nodes,
        "parent_chain.cs",
        source,
        "public virtual int Value() { return 1; }",
    );
    let child = inheritance_method(
        nodes,
        "parent_chain.cs",
        source,
        "public override int Value()",
    );
    let parent_caller = inheritance_method(
        nodes,
        "parent_chain.cs",
        source,
        "public override int Value()",
    );
    let local_caller =
        inheritance_method(nodes, "parent_chain.cs", source, "public int Ordinary()");
    let decoy_grand = inheritance_type(nodes, "parent_decoy.cs", "Grand");
    assert_ne!(
        decoy_grand.id,
        inheritance_type(nodes, "parent_chain.cs", "Grand").id
    );
    assert!(
        !nodes.iter().any(|node| node.node_type == NodeType::Function
            && node
                .file_path
                .as_deref()
                .is_some_and(|path| path.ends_with("parent_chain.cs"))
            && node.name.as_str() == "Value"
            && node
                .qualified_name
                .as_deref()
                .is_some_and(|name| name.contains("Middle."))),
        "an inherited method is the original source declaration, not a fabricated Middle member"
    );
    inheritance_site(
        &built,
        "parent_chain.cs",
        source,
        "base.Value()",
        parent_caller,
        &[grand],
    );
    let marker = "return Value();";
    assert_eq!(source.matches(marker).count(), 1);
    let at = source.find(marker).unwrap() + "return ".len();
    let facts = call_facts_for_span(&built, "parent_chain.cs", at, at + "Value()".len());
    assert_eq!(facts.len(), 1, "retain ordinary source call");
    assert_eq!(
        facts[0].from,
        local_caller.qualified_name.as_deref().unwrap()
    );
    let (_, site_edges) =
        graph_from_call_spans(&built, "parent_chain.cs", &[(at, at + "Value()".len())]);
    let actual: BTreeSet<_> = site_edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == local_caller.id)
        .map(|edge| edge.to)
        .collect();
    assert_eq!(actual, [child.id].into_iter().collect());
    inheritance_overrides(&built.edges, child, &[grand]);
}

#[test]
fn new_member_hides_the_class_method_but_still_implements_the_interface_contract() {
    let source = r#"
interface Contract { int Value(); }
class Parent { public virtual int Value() { return 1; } }
class Child : Parent, Contract { public new int Value() { return 2; } }
class Invoke {
    public static int Run(Parent parent, Child child, Contract contract) {
        return parent.Value() + child.Value() + contract.Value();
    }
}
"#;
    let built = graph_with_facts(&[("NewHiding.cs", source)]);
    let nodes = &built.nodes;
    let contract = inheritance_method(nodes, "NewHiding.cs", source, "int Value();");
    let parent = inheritance_method(nodes, "NewHiding.cs", source, "public virtual int Value()");
    let child = inheritance_method(nodes, "NewHiding.cs", source, "public new int Value()");
    let caller = inheritance_method(nodes, "NewHiding.cs", source, "public static int Run(");
    assert_eq!(
        [contract.id, parent.id, child.id]
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len(),
        3,
        "the interface, hidden member and hiding member are distinct source declarations"
    );
    // The same source method implements the interface contract but does not
    // override the inherited class member: C# requires override for that.
    inheritance_overrides(&built.edges, child, &[contract]);
    inheritance_overrides(&built.edges, parent, &[]);
    for (invocation, target) in [
        ("parent.Value()", parent),
        ("child.Value()", child),
        ("contract.Value()", contract),
    ] {
        inheritance_site(
            &built,
            "NewHiding.cs",
            source,
            invocation,
            caller,
            &[target],
        );
    }
    exact_calls(nodes, &built.edges, caller, &[parent, child, contract]);
}

mod receiver_binding_contract {
    use super::*;

    fn inventory(nodes: &[Node], expected: &[&Node]) {
        let actual: BTreeSet<_> = nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.id)
            .collect();
        let expected: BTreeSet<_> = expected.iter().map(|node| node.id).collect();
        assert_eq!(actual, expected, "retain only actual callable declarations");
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        call: &str,
        caller: &Node,
        expected: &[&Node],
    ) {
        assert_eq!(source.matches(call).count(), 1, "unique written invocation");
        let start = source.find(call).unwrap();
        let facts = call_facts_at(built, file, start);
        assert_eq!(facts.len(), 1, "retain original native receiver call");
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        let extraction = built
            .extractions
            .iter()
            .find(|extraction| extraction.path.ends_with(file))
            .unwrap();
        assert_eq!(
            native_call_span(extraction, facts[0]),
            Some((start, start + call.len())),
            "preserve exact original invocation span"
        );
        let (nodes, edges) = graph_from_call_sites(built, file, &[start]);
        let original: BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.id)
            .collect();
        let selected: BTreeSet<_> = nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.id)
            .collect();
        assert_eq!(
            selected, original,
            "source-site projection retains declarations"
        );
        exact_calls(&nodes, &edges, caller, expected);
    }

    #[test]
    fn standard_receiver_does_not_capture_same_file_static_method() {
        // StringBuilder.Clear is a valid standard-library method. Its source is
        // outside this graph; the enclosing class's homonym is unrelated.
        let source = r#"
class Runner {
    static void Clear() {}
    static void Run(System.Text.StringBuilder receiver) { receiver.Clear(); }
}
"#;
        let built = graph_with_facts(&[("SameFile.cs", source)]);
        let caller = method(&built.nodes, "Runner.Run");
        inventory(
            &built.nodes,
            &[caller, method(&built.nodes, "Runner.Clear")],
        );
        site(
            &built,
            "SameFile.cs",
            source,
            "receiver.Clear()",
            caller,
            &[],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn standard_receiver_does_not_capture_cross_file_method() {
        let source = r#"
class Runner {
    static void Run(System.Text.StringBuilder receiver) { receiver.Clear(); }
}
"#;
        let built = graph_with_facts(&[
            ("External.cs", source),
            ("Decoy.cs", "class Decoy { public void Clear() {} }"),
        ]);
        let caller = method(&built.nodes, "Runner.Run");
        inventory(&built.nodes, &[caller, method(&built.nodes, "Decoy.Clear")]);
        site(
            &built,
            "External.cs",
            source,
            "receiver.Clear()",
            caller,
            &[],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn standard_receiver_does_not_capture_foreign_function() {
        let source = r#"
class Runner {
    static void Run(System.Text.StringBuilder receiver) { receiver.Clear(); }
}
"#;
        let built =
            graph_with_facts(&[("Foreign.cs", source), ("decoy.c", "void Clear(void) {}\n")]);
        let caller = method(&built.nodes, "Runner.Run");
        let decoy = import_source_function(&built.nodes, "decoy.c", "Clear");
        inventory(&built.nodes, &[caller, decoy]);
        site(
            &built,
            "Foreign.cs",
            source,
            "receiver.Clear()",
            caller,
            &[],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn proven_concrete_receiver_and_explicit_static_call_keep_distinct_targets() {
        let source = r#"
sealed class Worker { public void Finish() {} }
static class Tools { public static void Finish() {} }
class Runner {
    static void Run(Worker receiver) { receiver.Finish(); Tools.Finish(); }
}
"#;
        let built = graph_with_facts(&[("Concrete.cs", source)]);
        let caller = method(&built.nodes, "Runner.Run");
        let concrete = method(&built.nodes, "Worker.Finish");
        let qualified = method(&built.nodes, "Tools.Finish");
        inventory(&built.nodes, &[caller, concrete, qualified]);
        site(
            &built,
            "Concrete.cs",
            source,
            "receiver.Finish()",
            caller,
            &[concrete],
        );
        site(
            &built,
            "Concrete.cs",
            source,
            "Tools.Finish()",
            caller,
            &[qualified],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[concrete, qualified]);
    }

    #[test]
    fn interface_receiver_keeps_source_contract_without_implementation_fanout() {
        let source = r#"
interface IWorker { void Finish(); }
sealed class Worker : IWorker { public void Finish() {} }
class Decoy { public void Finish() {} }
class Runner {
    static void Run(IWorker receiver) { receiver.Finish(); }
}
"#;
        let built = graph_with_facts(&[("Interface.cs", source)]);
        let caller = method(&built.nodes, "Runner.Run");
        let contract = method(&built.nodes, "IWorker.Finish");
        inventory(
            &built.nodes,
            &[
                caller,
                contract,
                method(&built.nodes, "Worker.Finish"),
                method(&built.nodes, "Decoy.Finish"),
            ],
        );
        site(
            &built,
            "Interface.cs",
            source,
            "receiver.Finish()",
            caller,
            &[contract],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[contract]);
    }

    #[test]
    fn constrained_generic_receiver_keeps_interface_source_contract() {
        let source = r#"
interface IWorker { void Finish(); }
sealed class Worker : IWorker { public void Finish() {} }
class Decoy { public void Finish() {} }
class Runner {
    static void Run<T>(T receiver) where T : IWorker { receiver.Finish(); }
}
"#;
        let built = graph_with_facts(&[("Constrained.cs", source)]);
        let caller = method(&built.nodes, "Runner.Run");
        let contract = method(&built.nodes, "IWorker.Finish");
        inventory(
            &built.nodes,
            &[
                caller,
                contract,
                method(&built.nodes, "Worker.Finish"),
                method(&built.nodes, "Decoy.Finish"),
            ],
        );
        site(
            &built,
            "Constrained.cs",
            source,
            "receiver.Finish()",
            caller,
            &[contract],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[contract]);
    }
}
