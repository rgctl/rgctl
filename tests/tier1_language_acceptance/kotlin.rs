//! Audited Kotlin depth/AST-dispatch tests, constructor/compound visibility tests,
//! kotlin_langfeatures (symbol/call floors), shared MRO, and callable/lexical
//! identity suites (ordinary callbacks and positional overloads). New contracts
//! cover generic calls, exact interface topology, import aliases, for-loop scope,
//! member-over-extension precedence, companion dispatch, named argument ordering,
//! and executable string interpolation. Required failures remain visible.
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
        "expected unique Kotlin function {qualified}: {nodes:#?}"
    );
    found[0]
}

fn declaration<'a>(nodes: &'a [Node], qualified: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            matches!(node.node_type, NodeType::Class | NodeType::Interface)
                && node.qualified_name.as_deref() == Some(qualified)
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected unique Kotlin type {qualified}: {nodes:#?}"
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
        "incorrect Kotlin callees for {:?}; nodes={nodes:#?}; edges={edges:#?}",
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
fn generic_instantiations_target_one_source_declaration() {
    let source = r#"
package demo
fun <T> identity(value: T): T = value
fun intUse(): Int = identity<Int>(1)
fun stringUse(): String = identity<String>("x")
fun inferredUse(): Boolean = identity(true)
"#;
    let result = graph_with_facts(&[
        ("src/Generic.kt", source),
        (
            "other/Generic.kt",
            "package other\nfun <V> identity(value: V): V = value\n",
        ),
    ]);
    let (nodes, edges) = (&result.nodes, &result.edges);
    let identity = function(nodes, "demo.identity");
    let written: BTreeSet<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.start_byte.is_some()
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|file| file.ends_with("src/Generic.kt"))
        })
        .map(|node| node.id)
        .collect();
    assert_eq!(
        written,
        BTreeSet::from([
            identity.id,
            function(nodes, "demo.intUse").id,
            function(nodes, "demo.stringUse").id,
            function(nodes, "demo.inferredUse").id
        ]),
        "generic invocations must not create extra source declarations"
    );

    exact_calls(nodes, edges, function(nodes, "demo.intUse"), &[identity]);
    exact_calls(nodes, edges, function(nodes, "demo.stringUse"), &[identity]);
    exact_calls(nodes, edges, identity, &[]);

    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function
                && node.name.as_str() == "identity"
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|file| file.ends_with("src/Generic.kt")))
            .count(),
        1,
        "type instantiations must not invent source definitions"
    );
    exact_calls(
        nodes,
        edges,
        function(nodes, "demo.inferredUse"),
        &[identity],
    );
    for (name, marker, call, arity) in [
        (
            "intUse",
            "fun intUse(): Int = identity<Int>(1)",
            "identity<Int>(1)",
            Some(1),
        ),
        (
            "stringUse",
            "fun stringUse(): String = identity<String>(\"x\")",
            "identity<String>(\"x\")",
            Some(1),
        ),
        (
            "inferredUse",
            "fun inferredUse(): Boolean = identity(true)",
            "identity(true)",
            None,
        ),
    ] {
        let (site_nodes, site_edges) = signature_site_graph(
            &result,
            "src/Generic.kt",
            source,
            marker,
            call,
            function(nodes, &format!("demo.{name}")),
            arity,
            false,
        );
        exact_calls(
            &site_nodes,
            &site_edges,
            function(&site_nodes, &format!("demo.{name}")),
            &[identity],
        );
    }
}

#[test]
fn interface_inheritance_is_distinct_from_class_implementation() {
    let (nodes, edges) = graph(&[(
        "src/Contracts.kt",
        r#"
package demo
interface Reader {
    fun read(): Int
}
interface Writer {
    fun write(value: Int)
}
interface Store : Reader, Writer
class Memory : Store {
    override fun read(): Int = 1
    override fun write(value: Int) {}
}
"#,
    )]);
    let expected: BTreeSet<_> = [
        ("demo.Store", "demo.Reader", EdgeType::Extends),
        ("demo.Store", "demo.Writer", EdgeType::Extends),
        ("demo.Memory", "demo.Store", EdgeType::Implements),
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
    assert_eq!(
        actual, expected,
        "incorrect direct Kotlin hierarchy: {nodes:#?}"
    );
}

#[test]
fn imported_as_alias_selects_the_declaring_package() {
    let source = "package app\nimport left.finish as selected\nfun run(): Int = selected()\n";
    let result = graph_with_facts(&[
        ("left/Tools.kt", "package left\nfun finish(): Int = 1\n"),
        ("right/Tools.kt", "package right\nfun finish(): Int = 2\n"),
        ("app/Runner.kt", source),
    ]);

    let (nodes, edges) = (&result.nodes, &result.edges);
    let left = function(nodes, "left.finish");
    let right = function(nodes, "right.finish");
    assert_ne!(left.id, right.id);
    exact_calls(nodes, edges, function(nodes, "app.run"), &[left]);

    let site = import_call_site(&result, "app/Runner.kt", source, "selected()");
    let (site_nodes, site_edges) = graph_from_call_sites(&result, "app/Runner.kt", &[site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        function(&site_nodes, "app.run"),
        &[function(&site_nodes, "left.finish")],
    );
    let binding = import_binding_in_source(
        nodes,
        "app/Runner.kt",
        source,
        "import left.finish as selected",
        NodeType::Import,
    );
    assert_import_binding_use(
        edges,
        import_source_function(nodes, "app/Runner.kt", "run"),
        binding,
    );
    assert_import_binding_search(nodes, edges, binding, "selected", "left.finish");
}

#[test]
fn for_loop_binding_shadows_only_inside_the_loop() {
    let source = r#"
package demo
fun helper(): Int = 1
fun shadowed(callbacks: List<() -> Int>) {
    for (helper in callbacks) { helper() }
}
fun restored(callbacks: List<() -> Int>): Int {
    for (helper in callbacks) { helper() }
    return helper()
}
"#;
    let result = graph_with_facts(&[("src/Scope.kt", source)]);
    let nodes = &result.nodes;
    let edges = &result.edges;
    let helper = function(nodes, "demo.helper");
    for (caller, expected) in [("demo.shadowed", false), ("demo.restored", true)] {
        let caller = function(nodes, caller);
        let calls_helper = edges.iter().any(|edge| {
            edge.edge_type == EdgeType::Calls && edge.from == caller.id && edge.to == helper.id
        });
        assert_eq!(
            calls_helper, expected,
            "loop-binding scope at {:?}: {edges:#?}",
            caller.qualified_name
        );
    }

    // Check both native source sites independently: caller-level edge sets can
    // otherwise hide a missing restored call behind a wrongly resolved callback.
    let shadowed_site = source
        .rfind("for (helper in callbacks) { helper() }")
        .unwrap()
        + 28;
    let restored_site = source.rfind("helper()").unwrap();
    let facts = call_facts_at(&result, "src/Scope.kt", shadowed_site);
    assert_eq!(
        facts.len(),
        1,
        "missing callback call fact at its source site"
    );
    assert!(
        facts[0].indirect_call,
        "unknown callback must remain indirect"
    );
    let restored_facts = call_facts_at(&result, "src/Scope.kt", restored_site);
    assert_eq!(restored_facts.len(), 1, "missing post-scope call fact");
    assert!(!restored_facts[0].indirect_call);
    let (site_nodes, site_edges) = graph_from_call_sites(&result, "src/Scope.kt", &[shadowed_site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        function(&site_nodes, "demo.restored"),
        &[],
    );
    let (site_nodes, site_edges) = graph_from_call_sites(&result, "src/Scope.kt", &[restored_site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        function(&site_nodes, "demo.restored"),
        &[function(&site_nodes, "demo.helper")],
    );
}

#[test]
fn member_method_wins_over_an_applicable_extension_with_the_same_name() {
    // Kotlin gives a compatible member priority over an extension:
    // https://kotlinlang.org/docs/extensions.html#extension-or-member-functions
    let (nodes, edges) = graph(&[(
        "src/Extensions.kt",
        r#"
package demo
class Box {
    fun finish(): Int = 1
}
fun Box.finish(): Int = 2
fun run(value: Box): Int = value.finish()
"#,
    )]);
    let member = function(&nodes, "demo.Box.finish");
    let extension = function(&nodes, "demo.finish");
    assert_ne!(member.id, extension.id);
    exact_calls(&nodes, &edges, function(&nodes, "demo.run"), &[member]);
}

#[test]
fn companion_qualification_does_not_select_a_same_named_instance_member() {
    let (nodes, edges) = graph(&[(
        "src/Companions.kt",
        r#"
package demo
class Factory {
    companion object {
        fun create(): Int = 1
    }
    fun create(): Int = 2
}
fun classSide(): Int = Factory.create()
fun instanceSide(factory: Factory): Int = factory.create()
"#,
    )]);
    let companion = function(&nodes, "demo.Factory.Companion.create");
    let instance = function(&nodes, "demo.Factory.create");
    assert_ne!(companion.id, instance.id);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "demo.classSide"),
        &[companion],
    );
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "demo.instanceSide"),
        &[instance],
    );
}

#[test]
fn named_arguments_are_matched_by_parameter_name_before_overload_type_selection() {
    let source = r#"
package demo
fun choose(first: Int, second: String): Int = first
fun choose(first: String, second: Int): Int = second
fun run(): Int = choose(second = "x", first = 1)
fun natural(): Int = choose(first = 1, second = "x")
fun positionalFirst(): Int = choose(1, "x")
fun positionalSecond(): Int = choose("x", 2)
fun reversedSecond(): Int = choose(second = 2, first = "x")
fun mixed(): Int = choose(1, second = "x")
fun remap(zeta: Int, alpha: String): Int = zeta
fun remap(zeta: String, alpha: Int): Int = alpha
fun nonAlphabetic(): Int = remap(alpha = "x", zeta = 1)
fun nonAlphabeticSecond(): Int = remap(alpha = 2, zeta = "x")
fun route(count: Int, label: String): Int = count
fun route(label: String, fallback: Int): Int = fallback
fun byParameterName(): Int = route(fallback = 1, label = "x")
"#;
    let result = graph_with_facts(&[
        ("src/Named.kt", source),
        (
            "other/Named.kt",
            "package other\nfun choose(first: Int, second: String): Int = first\n",
        ),
    ]);
    let (nodes, edges) = (&result.nodes, &result.edges);
    let variants: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.qualified_name.as_deref() == Some("demo.choose")
        })
        .collect();
    assert_eq!(variants.len(), 2, "source overloads collapsed: {nodes:#?}");
    // Select the expected declaration by its source span, independently of any
    // internal spelling used to encode the overload discriminator.
    let first = variants
        .iter()
        .copied()
        .find(|node| {
            let start = node.start_byte.expect("function start") as usize;
            let end = node.end_byte.expect("function end") as usize;
            source[start..end].contains("first: Int, second: String")
        })
        .expect("Int/String overload");
    exact_calls(nodes, edges, function(nodes, "demo.run"), &[first]);

    let second = variants
        .iter()
        .copied()
        .find(|node| {
            source[node.start_byte.unwrap() as usize..node.end_byte.unwrap() as usize]
                .contains("first: String, second: Int")
        })
        .unwrap();
    assert_ne!(first.id, second.id);
    // Parameter declaration order deliberately differs from alphabetical order.
    let label_first = signature_definition(nodes, source, "fun remap(zeta: Int, alpha: String)");
    let label_second = signature_definition(nodes, source, "fun remap(zeta: String, alpha: Int)");
    assert_ne!(label_first.id, label_second.id);
    let by_label = signature_definition(nodes, source, "fun route(label: String, fallback: Int)");

    for (name, call, target) in [
        ("run", "choose(second = \"x\", first = 1)", first),
        ("natural", "choose(first = 1, second = \"x\")", first),
        ("positionalFirst", "choose(1, \"x\")", first),
        ("positionalSecond", "choose(\"x\", 2)", second),
        (
            "reversedSecond",
            "choose(second = 2, first = \"x\")",
            second,
        ),
        ("mixed", "choose(1, second = \"x\")", first),
        (
            "nonAlphabetic",
            r#"remap(alpha = "x", zeta = 1)"#,
            label_first,
        ),
        (
            "nonAlphabeticSecond",
            r#"remap(alpha = 2, zeta = "x")"#,
            label_second,
        ),
        (
            "byParameterName",
            r#"route(fallback = 1, label = "x")"#,
            by_label,
        ),
    ] {
        exact_calls(
            nodes,
            edges,
            function(nodes, &format!("demo.{name}")),
            &[target],
        );
        let marker = format!("fun {name}(): Int = {call}");
        let (site_nodes, site_edges) = signature_site_graph(
            &result,
            "src/Named.kt",
            source,
            &marker,
            call,
            function(nodes, &format!("demo.{name}")),
            None,
            false,
        );
        exact_calls(
            &site_nodes,
            &site_edges,
            function(&site_nodes, &format!("demo.{name}")),
            &[target],
        );
    }
}

#[test]
fn string_templates_execute_substitutions_but_not_escaped_or_literal_text() {
    let (nodes, edges) = graph(&[(
        "src/Templates.kt",
        r##"
package demo
fun helper(): Int = 1
fun phantom(): Int = 2
fun run(): String {
    val escaped = "\${phantom()}"
    val ordinary = "phantom()"
    // phantom(); fun fabricated() {}
    return """literal phantom() ${helper()}"""
}
"##,
    )]);
    function(&nodes, "demo.phantom");
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "demo.run"),
        &[function(&nodes, "demo.helper")],
    );
    assert!(
        !nodes.iter().any(|node| node.name.as_str() == "fabricated"),
        "comment text invented a declaration"
    );
}

// The multiline fixtures above isolate graph behavior from member terminators.
// Kotlin permits a member immediately before `}`: classMemberDeclarations uses
// optional semis, so a grammar MISSING _class_member_semi is a real parser gap.
// https://kotlinlang.org/spec/syntax-and-grammar.html#grammar-rule-classMemberDeclarations
#[test]
fn same_line_class_member_terminators_do_not_lose_declarations_or_calls() {
    let (nodes, edges) = graph(&[(
        "src/Inline.kt",
        "package demo\nclass Inline { fun finish(): Int = 1 }\nfun run(value: Inline): Int = value.finish()\n",
    )]);
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "demo.run"),
        &[function(&nodes, "demo.Inline.finish")],
    );
}

// The vendor dependency is intentionally absent from this partial source graph.
// Its import remains a real source binding; unrelated local declarations exist.
fn missing_function_alias_graph() -> (&'static str, AcceptanceGraph) {
    let source = "package app\nimport vendor.finish as chosen\nfun run(): Int = chosen()\n";
    let result = graph_with_facts(&[
        ("app/Missing.kt", source),
        ("decoy/Tools.kt", "package decoy\nfun finish(): Int = 1\n"),
        (
            "other/Chosen.kt",
            "package other\nfun chosen(): Int = 2\nfun outside(): Int = chosen()\n",
        ),
    ]);
    (source, result)
}

#[test]
fn missing_function_alias_uses_actual_binding_without_decoy_or_cross_file_capture() {
    let (source, result) = missing_function_alias_graph();
    let nodes = &result.nodes;
    let caller = import_source_function(nodes, "app/Missing.kt", "run");
    let original_name_decoy = import_source_function(nodes, "decoy/Tools.kt", "finish");
    let alias_decoy = import_source_function(nodes, "other/Chosen.kt", "chosen");
    assert_ne!(original_name_decoy.id, alias_decoy.id);
    let site = import_call_site(&result, "app/Missing.kt", source, "chosen()");
    let (_, site_edges) = graph_from_call_sites(&result, "app/Missing.kt", &[site]);
    assert!(
        !site_edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls
                && [original_name_decoy.id, alias_decoy.id].contains(&edge.to)),
        "missing imported declaration captured an unrelated original-name/alias decoy: {site_edges:#?}"
    );
    // The alias is absent from this other file. Its own source declaration must
    // win even while another importer has a binding with the same local spelling.
    let outside = import_source_function(nodes, "other/Chosen.kt", "outside");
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
        "app/Missing.kt",
        source,
        "import vendor.finish as chosen",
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
fn missing_function_alias_binding_is_findable_by_alias_and_original_name() {
    let (source, result) = missing_function_alias_graph();
    let binding = import_binding_in_source(
        &result.nodes,
        "app/Missing.kt",
        source,
        "import vendor.finish as chosen",
        NodeType::Import,
    );
    assert_import_binding_search(
        &result.nodes,
        &result.edges,
        binding,
        "chosen",
        "vendor.finish",
    );
}

#[test]
fn renamed_import_binding_is_shadowed_by_callback_parameter_only_in_its_function() {
    // The vendor dependency is absent; the lexical callback binding is known
    // even though its runtime destination is not. Its scope ends at this method.
    let file = "app/ImportCallback.kt";
    let source = "package app\nimport vendor.finish as chosen\nfun shadowed(chosen: () -> Int): Int = chosen()\nfun restored(): Int = chosen()\n";
    let result = graph_with_facts(&[
        (file, source),
        (
            "decoy/Original.kt",
            "package decoy\nfun finish(): Int = 1\n",
        ),
        ("other/Alias.kt", "package other\nfun chosen(): Int = 2\n"),
    ]);
    let nodes = &result.nodes;
    let shadowed = import_source_function(nodes, file, "shadowed");
    let restored = import_source_function(nodes, file, "restored");
    let binding = import_binding_in_source(
        nodes,
        file,
        source,
        "import vendor.finish as chosen",
        NodeType::Import,
    );
    let original_decoy = import_source_function(nodes, "decoy/Original.kt", "finish");
    let alias_decoy = import_source_function(nodes, "other/Alias.kt", "chosen");
    assert_ne!(original_decoy.id, alias_decoy.id);
    let start = source.find("= chosen()").unwrap() + "= ".len();
    let facts = call_facts_in_span(&result, file, start, start + "chosen()".len());
    assert_eq!(
        facts.len(),
        1,
        "callback invocation must remain a native source fact"
    );
    assert!(
        facts[0].indirect_call,
        "callback parameter was captured by an import or unrelated declaration: {facts:#?}"
    );
    let extraction = result
        .extractions
        .iter()
        .find(|extraction| extraction.path.ends_with(file))
        .unwrap();
    let site = native_call_span(extraction, facts[0]).unwrap().0;
    let (_, callback_edges) = graph_from_call_sites(&result, file, &[site]);
    assert!(
        !callback_edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls && edge.from == shadowed.id),
        "unknown callback acquired a direct callee"
    );
    assert!(
        !result
            .edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Uses
                && edge.from == shadowed.id
                && edge.to == binding.id),
        "callback usage incorrectly marked imported binding as used"
    );
    let start = source.rfind("= chosen()").unwrap() + "= ".len();
    let facts = call_facts_in_span(&result, file, start, start + "chosen()".len());
    assert_eq!(
        facts.len(),
        1,
        "restored import invocation must remain a native source fact"
    );
    assert!(
        !facts[0].indirect_call,
        "callback parameter scope leaked into sibling method"
    );
    let site = native_call_span(extraction, facts[0]).unwrap().0;
    let (_, restored_edges) = graph_from_call_sites(&result, file, &[site]);
    assert!(
        !restored_edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls
                && edge.from == restored.id
                && [original_decoy.id, alias_decoy.id].contains(&edge.to)),
        "restored import guessed an unrelated declaration"
    );
    assert_import_binding_use(&result.edges, restored, binding);
}

fn signature_definition<'a>(nodes: &'a [Node], source: &str, header: &str) -> &'a Node {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| {
                        source
                            .get(start as usize..end as usize)
                            .is_some_and(|body| body.trim_start().starts_with(header))
                    })
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected source definition {header}: {nodes:#?}"
    );
    matches[0]
}

#[test]
fn generic_type_argument_arity_separates_declarations_and_nongeneric_overload() {
    // Different erased parameter types avoid an invalid JVM signature clash.
    let source = r#"
package demo
fun <T> select(value: T): Int = 1
fun <T, U> select(value: List<T>): Int = 2
fun select(value: String): Int = 3
fun one(): Int = select<Int>(1)
fun two(values: List<Int>): Int = select<Int, String>(values)
fun concrete(): Int = select("x")
"#;
    let result = graph_with_facts(&[("src/TypeArity.kt", source)]);
    let nodes = &result.nodes;
    let one = signature_definition(nodes, source, "fun <T> select(value: T)");
    let two = signature_definition(nodes, source, "fun <T, U> select(value: List<T>)");
    let concrete = signature_definition(nodes, source, "fun select(value: String)");
    assert_eq!(BTreeSet::from([one.id, two.id, concrete.id]).len(), 3);
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "select")
            .count(),
        3
    );
    for (name, marker, call, arity, target) in [
        (
            "one",
            "fun one(): Int = select<Int>(1)",
            "select<Int>(1)",
            Some(1),
            one,
        ),
        (
            "two",
            "fun two(values: List<Int>): Int = select<Int, String>(values)",
            "select<Int, String>(values)",
            Some(2),
            two,
        ),
        (
            "concrete",
            r#"fun concrete(): Int = select("x")"#,
            r#"select("x")"#,
            None,
            concrete,
        ),
    ] {
        let caller = function(nodes, &format!("demo.{name}"));
        exact_calls(nodes, &result.edges, caller, &[target]);
        let (site_nodes, site_edges) = signature_site_graph(
            &result,
            "src/TypeArity.kt",
            source,
            marker,
            call,
            caller,
            arity,
            false,
        );
        exact_calls(&site_nodes, &site_edges, caller, &[target]);
    }
    let edited = format!(
        "// earlier trivia\n{}",
        source
            .replace(": Int = 1", ": Int = 101")
            .replace(": Int = 2", ": Int = 202")
    );
    let (edited_nodes, _) = graph(&[("src/TypeArity.kt", &edited)]);
    for (header, target) in [
        ("fun <T> select(value: T)", one),
        ("fun <T, U> select(value: List<T>)", two),
        ("fun select(value: String)", concrete),
    ] {
        assert_eq!(
            signature_definition(&edited_nodes, &edited, header).id,
            target.id,
            "body/trivia edits changed a declaration identity"
        );
    }
}

#[test]
fn callback_parameter_shadows_generic_function_without_leaking_to_sibling() {
    let source = r#"
package demo
fun <T> identity(value: T): T = value
fun delegated(identity: (Int) -> Int): Int = identity(1)
fun restored(): Int = identity<Int>(2)
"#;
    let result = graph_with_facts(&[("src/GenericCallback.kt", source)]);
    let nodes = &result.nodes;
    let generic = function(nodes, "demo.identity");
    for (name, marker, call, arity, indirect, target) in [
        (
            "delegated",
            "fun delegated(identity: (Int) -> Int): Int = identity(1)",
            "identity(1)",
            None,
            true,
            None,
        ),
        (
            "restored",
            "fun restored(): Int = identity<Int>(2)",
            "identity<Int>(2)",
            Some(1),
            false,
            Some(generic),
        ),
    ] {
        let caller = function(nodes, &format!("demo.{name}"));
        let targets: Vec<_> = target.into_iter().collect();
        let (site_nodes, site_edges) = signature_site_graph(
            &result,
            "src/GenericCallback.kt",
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

mod receiver_binding_contract {
    use super::*;

    fn inventory(result: &AcceptanceGraph, expected: &[&Node]) {
        let actual: BTreeSet<_> = result
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.id)
            .collect();
        assert_eq!(
            actual,
            expected.iter().map(|node| node.id).collect(),
            "retain exactly the written callable declarations, without phantom receiver methods"
        );
        for node in expected {
            let extraction = result
                .extractions
                .iter()
                .find(|extraction| {
                    node.file_path
                        .as_deref()
                        .is_some_and(|path| path == extraction.path.to_string_lossy())
                })
                .expect("source file for callable");
            let (start, end) = node
                .start_byte
                .zip(node.end_byte)
                .expect("source declaration span");
            assert!(start < end && (end as usize) <= extraction.source.len());
        }
    }

    fn site(
        result: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        caller: &Node,
        expected: &[&Node],
    ) {
        assert_eq!(source.matches(invocation).count(), 1);
        let start = source.find(invocation).unwrap();
        let span = (start, start + invocation.len());
        let facts = call_facts_for_span(result, file, span.0, span.1);
        assert_eq!(
            facts.len(),
            1,
            "retain exact native invocation {invocation}"
        );
        assert_eq!(
            facts[0].from,
            caller
                .qualified_name
                .as_deref()
                .unwrap_or(caller.name.as_str())
        );
        let (nodes, edges) = graph_from_call_spans(result, file, &[span]);
        exact_calls(&nodes, &edges, caller, expected);
        exact_calls(&result.nodes, &result.edges, caller, expected);
    }

    fn unresolved_trim(files: &[(&str, &str)], decoy_file: &str) {
        let result = graph_with_facts(files);
        let caller = function(&result.nodes, "demo.run");
        let decoy = import_source_function(&result.nodes, decoy_file, "trim");
        inventory(&result, &[caller, decoy]);
        // String.trim() is a valid standard-library extension call. Its source
        // dependency is absent, so a homonymous declaration is not its target.
        site(&result, files[0].0, files[0].1, "text.trim()", caller, &[]);
        exact_calls(&result.nodes, &result.edges, decoy, &[]);
    }

    #[test]
    fn std_receiver_rejects_isolated_same_file_free_method_and_incompatible_extension() {
        // Each graph has ONE decoy, preventing ambiguity from hiding fallback.
        for decoy in [
            "fun trim(): String = \"free\"\n",
            "class Other {\n    fun trim(): String = \"member\"\n}\n",
            "fun Int.trim(): String = \"extension for another receiver\"\n",
        ] {
            let source =
                format!("package demo\n{decoy}fun run(text: String): String = text.trim()\n");
            unresolved_trim(&[("src/Same.kt", &source)], "src/Same.kt");
        }
    }

    #[test]
    fn std_receiver_rejects_isolated_cross_file_free_and_unimported_extension() {
        let source = "package demo\nfun run(text: String): String = text.trim()\n";
        for decoy in [
            "package demo\nfun trim(): String = \"free\"\n",
            // This would be an applicable extension if imported. Package other
            // is neither the caller's package nor a Kotlin default import.
            "package other\nfun String.trim(): String = \"unimported\"\n",
        ] {
            unresolved_trim(
                &[("src/Run.kt", source), ("other/Decoy.kt", decoy)],
                "other/Decoy.kt",
            );
        }
    }

    #[test]
    fn std_receiver_rejects_isolated_foreign_language_callable() {
        unresolved_trim(
            &[
                (
                    "src/Run.kt",
                    "package demo\nfun run(text: String): String = text.trim()\n",
                ),
                ("decoy.py", "def trim():\n    return 'foreign'\n"),
            ],
            "decoy.py",
        );
    }

    #[test]
    fn concrete_interface_and_generic_receivers_keep_exact_source_contracts() {
        let file = "src/Contracts.kt";
        let source = r#"
package demo
interface Finisher {
    fun finish(): Int
}
class Box : Finisher {
    override fun finish(): Int = 1
}
fun finish(): Int = 99
fun concrete(box: Box): Int = box.finish()
fun contract(value: Finisher): Int = value.finish()
fun <T : Finisher> generic(item: T): Int = item.finish()
"#;
        let result = graph_with_facts(&[(file, source)]);
        let member = function(&result.nodes, "demo.Box.finish");
        let contract = function(&result.nodes, "demo.Finisher.finish");
        let decoy = function(&result.nodes, "demo.finish");
        let concrete = function(&result.nodes, "demo.concrete");
        let interface = function(&result.nodes, "demo.contract");
        let generic = function(&result.nodes, "demo.generic");
        inventory(
            &result,
            &[member, contract, decoy, concrete, interface, generic],
        );
        for (caller, invocation, target) in [
            (concrete, "box.finish()", member),
            (interface, "value.finish()", contract),
            (generic, "item.finish()", contract),
        ] {
            site(&result, file, source, invocation, caller, &[target]);
        }
        for declaration in [member, contract, decoy] {
            exact_calls(&result.nodes, &result.edges, declaration, &[]);
        }
    }

    #[test]
    fn applicable_same_package_and_imported_extensions_are_real_targets() {
        for (source, extension_file, extension) in [
            (
                "package demo\nfun String.finish(): Int = 1\nfun run(text: String): Int = text.finish()\n",
                "src/Run.kt",
                "demo.finish",
            ),
            (
                "package demo\nimport tools.finish\nfun run(text: String): Int = text.finish()\n",
                "tools/Extensions.kt",
                "tools.finish",
            ),
        ] {
            let files = if extension_file == "src/Run.kt" {
                vec![("src/Run.kt", source)]
            } else {
                vec![
                    ("src/Run.kt", source),
                    (
                        extension_file,
                        "package tools\nfun String.finish(): Int = 1\n",
                    ),
                ]
            };
            let result = graph_with_facts(&files);
            let caller = function(&result.nodes, "demo.run");
            let target = function(&result.nodes, extension);
            inventory(&result, &[caller, target]);
            site(
                &result,
                "src/Run.kt",
                source,
                "text.finish()",
                caller,
                &[target],
            );
            exact_calls(&result.nodes, &result.edges, target, &[]);
        }
    }

    #[test]
    fn genuine_top_level_and_package_qualified_calls_keep_exact_targets() {
        let file = "src/Calls.kt";
        let source = "package demo\nfun finish(): Int = 1\nfun direct(): Int = finish()\nfun qualified(): Int = tools.finish()\n";
        let result = graph_with_facts(&[
            (file, source),
            ("tools/Finish.kt", "package tools\nfun finish(): Int = 2\n"),
        ]);
        let local = function(&result.nodes, "demo.finish");
        let remote = function(&result.nodes, "tools.finish");
        let direct = function(&result.nodes, "demo.direct");
        let qualified = function(&result.nodes, "demo.qualified");
        inventory(&result, &[local, remote, direct, qualified]);
        // Use the declaration marker to disambiguate finish() from tools.finish().
        let start = source.find("= finish()").unwrap() + 2;
        let span = (start, start + "finish()".len());
        let facts = call_facts_for_span(&result, file, span.0, span.1);
        assert_eq!(facts.len(), 1, "retain original top-level invocation");
        assert_eq!(facts[0].from, "demo.direct");
        let (nodes, edges) = graph_from_call_spans(&result, file, &[span]);
        exact_calls(&nodes, &edges, direct, &[local]);
        exact_calls(&result.nodes, &result.edges, direct, &[local]);
        site(
            &result,
            file,
            source,
            "tools.finish()",
            qualified,
            &[remote],
        );
        for declaration in [local, remote] {
            exact_calls(&result.nodes, &result.edges, declaration, &[]);
        }
    }
}

mod import_directive_identity_contract {
    use super::*;

    const FILE: &str = "app/Imports.kt";
    const ALIAS_FILE: &str = "app/Alias.kt";
    const TARGET: &str = "java.util.concurrent.TimeUnit";
    const NAMED: &str = "import java.util.concurrent.TimeUnit";
    const STAR: &str = "import java.util.concurrent.TimeUnit.*";
    const ALIAS: &str = "import java.util.concurrent.TimeUnit as UnitAlias";
    const SOURCE: &str = "package app\nimport java.util.concurrent.TimeUnit\nimport java.util.concurrent.TimeUnit.*\nfun named(): TimeUnit = TimeUnit.valueOf(\"SECONDS\")\nfun member(): TimeUnit = SECONDS\n";
    const ALIAS_SOURCE: &str = "package app\nimport java.util.concurrent.TimeUnit as UnitAlias\nfun aliased(): UnitAlias = UnitAlias.valueOf(\"SECONDS\")\n";

    fn fixture() -> AcceptanceGraph {
        graph_with_facts(&[(FILE, SOURCE), (ALIAS_FILE, ALIAS_SOURCE)])
    }

    fn directive_span(source: &str, directive: &str) -> (usize, usize) {
        // Whole-line equality distinguishes `import X` from the prefix of X.*.
        let mut offset = 0;
        let mut spans = Vec::new();
        for line in source.split_inclusive('\n') {
            if line.trim_end_matches('\n') == directive {
                spans.push((offset, offset + directive.len()));
            }
            offset += line.len();
        }
        assert_eq!(spans.len(), 1, "one written directive {directive}");
        spans[0]
    }

    fn directive<'a>(built: &'a AcceptanceGraph, file: &str, source: &str, text: &str) -> &'a Node {
        let span = directive_span(source, text);
        let extraction = built
            .extractions
            .iter()
            .find(|e| e.path.ends_with(file))
            .unwrap();
        let native: Vec<_> = extraction
            .symbols
            .iter()
            .filter(|s| {
                s.symbol_type == rgctl_plugin_api::SymbolType::Import
                    && s.start_byte.zip(s.end_byte) == Some((span.0 as u32, span.1 as u32))
            })
            .collect();
        assert_eq!(
            native.len(),
            1,
            "retain actual native directive at {span:?}"
        );
        assert_eq!(
            native[0]
                .import_binding
                .as_deref()
                .map(|b| b.target.as_ref())
                .or(native[0].qualified_name.as_deref()),
            Some(TARGET)
        );
        assert_eq!(native[0].signature.as_deref(), Some(text));
        assert_eq!(&source.as_bytes()[span.0..span.1], text.as_bytes());
        let nodes: Vec<_> = built
            .nodes
            .iter()
            .filter(|n| {
                n.node_type == NodeType::Import
                    && n.file_path.as_deref().is_some_and(|p| p.ends_with(file))
                    && n.start_byte.zip(n.end_byte) == Some((span.0 as u32, span.1 as u32))
            })
            .collect();
        assert_eq!(nodes.len(), 1, "materialize this source import once");
        assert_eq!(nodes[0].qualified_name.as_deref(), Some(TARGET));
        nodes[0]
    }

    fn distinct_pair<'a>(built: &'a AcceptanceGraph, source: &str) -> (&'a Node, &'a Node) {
        let explicit = directive(built, FILE, source, NAMED);
        let wildcard = directive(built, FILE, source, STAR);
        assert_ne!(
            explicit.id, wildcard.id,
            "a named type import and an on-demand member import are distinct declarations"
        );
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|n| n.node_type == NodeType::Import
                    && n.file_path.as_deref().is_some_and(|p| p.ends_with(FILE)))
                .count(),
            2
        );
        (explicit, wildcard)
    }

    type ImportRow = (String, String, Option<String>, Option<u32>, Option<u32>);

    fn snapshot_imports(path: &Path) -> BTreeSet<ImportRow> {
        let store = rgctl_graph::SnapshotNodeStore::open(path).unwrap();
        let query = rgctl_graph::StructuredQuery::new(&store);
        let filters = rgctl_graph::QueryFilters {
            node_type: Some(NodeType::Import),
            limit: None,
            ..Default::default()
        };
        query
            .find(None, &filters)
            .unwrap()
            .entities
            .into_iter()
            .map(|row| {
                (
                    row.id,
                    row.name,
                    row.qualified_name,
                    row.start_byte,
                    row.end_byte,
                )
            })
            .collect()
    }

    fn expected_imports(built: &AcceptanceGraph) -> BTreeSet<ImportRow> {
        built
            .nodes
            .iter()
            .filter(|n| n.node_type == NodeType::Import)
            .map(|n| {
                (
                    n.id.to_string(),
                    n.name.to_string(),
                    n.qualified_name.as_deref().map(str::to_owned),
                    n.start_byte,
                    n.end_byte,
                )
            })
            .collect()
    }

    #[test]
    fn named_and_wildcard_imports_preserve_two_native_and_persisted_declarations() {
        let built = fixture();
        let (explicit, wildcard) = distinct_pair(&built, SOURCE);
        let alias = directive(&built, ALIAS_FILE, ALIAS_SOURCE, ALIAS);
        assert_eq!(
            BTreeSet::from([explicit.id, wildcard.id, alias.id]).len(),
            3
        );
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("imports.bin");
        rgctl_graph::write_columnar_from_nodes_edges(
            built.nodes.clone(),
            built.edges.clone(),
            &path,
        )
        .unwrap();
        let persisted = snapshot_imports(&path);
        assert_eq!(persisted, expected_imports(&built));
        assert_eq!(
            persisted.len(),
            3,
            "snapshot dedup must not erase an import role"
        );
        for node in [explicit, wildcard] {
            assert_import_binding_search(&built.nodes, &built.edges, node, "TimeUnit", TARGET);
        }
        assert_import_binding_search(&built.nodes, &built.edges, alias, "UnitAlias", TARGET);
    }

    #[test]
    fn named_and_aliased_import_references_keep_source_bindings_without_external_callees() {
        let built = fixture();
        let explicit = directive(&built, FILE, SOURCE, NAMED);
        let wildcard = directive(&built, FILE, SOURCE, STAR);
        let alias = directive(&built, ALIAS_FILE, ALIAS_SOURCE, ALIAS);
        assert_import_binding_search(&built.nodes, &built.edges, alias, "UnitAlias", TARGET);
        for (file, source, invocation, caller_name, binding) in [
            (
                FILE,
                SOURCE,
                "TimeUnit.valueOf(\"SECONDS\")",
                "app.named",
                explicit,
            ),
            (
                ALIAS_FILE,
                ALIAS_SOURCE,
                "UnitAlias.valueOf(\"SECONDS\")",
                "app.aliased",
                alias,
            ),
        ] {
            let caller = function(&built.nodes, caller_name);
            let start = source.find(invocation).unwrap();
            let native = call_facts_for_span(&built, file, start, start + invocation.len());
            assert_eq!(
                native.len(),
                1,
                "retain exact native enum factory reference"
            );
            assert_eq!(native[0].from, caller_name);
            let (nodes, edges) =
                graph_from_call_spans(&built, file, &[(start, start + invocation.len())]);
            exact_calls(&nodes, &edges, caller, &[]);
            exact_calls(&built.nodes, &built.edges, caller, &[]);
            assert_import_binding_use(&edges, caller, binding);
            assert_import_binding_use(&built.edges, caller, binding);
            assert!(
                !built.edges.iter().any(|e| e.edge_type == EdgeType::Uses
                    && e.from == caller.id
                    && e.to == wildcard.id),
                "an explicit type/alias reference must not become wildcard binding use"
            );
        }
        assert_ne!(explicit.id, wildcard.id);
        assert_eq!(
            built
                .nodes
                .iter()
                .filter(|n| n.node_type == NodeType::Function)
                .count(),
            3,
            "external TimeUnit declarations must not be fabricated"
        );
    }

    #[test]
    fn import_role_ids_survive_trivia_body_edits_and_directive_order() {
        let before = fixture();
        let (explicit, wildcard) = distinct_pair(&before, SOURCE);
        let alias = directive(&before, ALIAS_FILE, ALIAS_SOURCE, ALIAS);
        for edited in [
            format!(
                "// earlier trivia\n{}",
                SOURCE.replace("\"SECONDS\"", "\"MINUTES\"")
            ),
            SOURCE.replace(&format!("{NAMED}\n{STAR}"), &format!("{STAR}\n{NAMED}")),
        ] {
            let alias_source = format!(
                "// earlier alias trivia\n{}",
                ALIAS_SOURCE.replace("\"SECONDS\"", "\"MINUTES\"")
            );
            let built = graph_with_facts(&[(FILE, &edited), (ALIAS_FILE, &alias_source)]);
            let (new_explicit, new_wildcard) = distinct_pair(&built, &edited);
            assert_eq!(new_explicit.id, explicit.id);
            assert_eq!(new_wildcard.id, wildcard.id);
            assert_eq!(
                directive(&built, ALIAS_FILE, &alias_source, ALIAS).id,
                alias.id
            );
        }
    }

    fn cached(cache: Arc<rgctl_extraction::facts_cache::FactsCache>) -> AcceptanceGraph {
        let extractor = Extractor::new(Arc::clone(acceptance_registry()))
            .with_repo_root("/repo")
            .with_facts_cache(cache);
        let extractions = [(FILE, SOURCE), (ALIAS_FILE, ALIAS_SOURCE)]
            .iter()
            .map(|(file, source)| {
                extractor
                    .extract_file_with_source(
                        &Path::new("/repo").join(file),
                        source.as_bytes().to_vec(),
                    )
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut builder = GraphBuilder::new();
        builder.set_materialize_fields(true);
        extractor
            .populate_graph(&extractions, &mut builder)
            .unwrap();
        let (nodes, edges) = builder.into_graph();
        AcceptanceGraph {
            nodes,
            edges,
            extractions,
        }
    }

    #[test]
    fn import_role_inventory_agrees_across_cache_memory_spill_and_snapshots() {
        let cache = Arc::new(rgctl_extraction::facts_cache::FactsCache::new());
        let cold = cached(Arc::clone(&cache));
        assert_eq!(cache.miss_count(), 2);
        let warm = cached(Arc::clone(&cache));
        assert_eq!(cache.hit_count(), 2);
        let temporary = tempfile::tempdir().unwrap();
        cache.save(temporary.path()).unwrap();
        let disk_cache = Arc::new(rgctl_extraction::facts_cache::FactsCache::load(
            temporary.path(),
        ));
        let disk = cached(Arc::clone(&disk_cache));
        assert_eq!(disk_cache.hit_count(), 2);
        let native = fixture();
        let expected = expected_imports(&native);
        assert_eq!(expected.len(), 3);
        assert_eq!(
            expected
                .iter()
                .map(|row| &row.0)
                .collect::<BTreeSet<_>>()
                .len(),
            3
        );
        for built in [&native, &cold, &warm, &disk] {
            distinct_pair(built, SOURCE);
            assert_eq!(expected_imports(built), expected);
        }
        let memory_path = temporary.path().join("memory.bin");
        let memory_digest = rgctl_graph::write_columnar_from_nodes_edges(
            native.nodes.clone(),
            native.edges.clone(),
            &memory_path,
        )
        .unwrap();
        let mut builder = GraphBuilder::with_spill(temporary.path().join("spill")).unwrap();
        builder.set_materialize_fields(true);
        acceptance_extractor()
            .populate_graph(&native.extractions, &mut builder)
            .unwrap();
        let spill_path = temporary.path().join("spill.bin");
        let spill_digest = rgctl_graph::segmented_spill::write_columnar_from_spill(
            builder.finish_spill().unwrap(),
            &spill_path,
        )
        .unwrap();
        assert_eq!(
            memory_digest, spill_digest,
            "identical full graph through real spill storage"
        );
        assert_eq!(snapshot_imports(&memory_path), expected);
        assert_eq!(snapshot_imports(&spill_path), expected);
    }
}
