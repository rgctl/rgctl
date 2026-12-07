//! C++ acceptance gaps after reviewing `cpp_depth_extraction`, `cpp_langfeatures`,
//! plugin unit tests, Tier 1 callable/lexical identity, and shared MRO tests.
//! Existing coverage includes symbol kinds, template-call extraction, signature
//! identity (including cv/ref qualifiers), basic inheritance, and inherited calls.
//! These contracts add namespace alias/using resolution, generic call identity,
//! block shadowing, explicitly selected bases, translation-unit-local symbols,
//! and unevaluated operands. They require no macro expansion, SFINAE, or ODR merge.
use super::*;
use std::collections::BTreeSet;

fn function<'a>(nodes: &'a [Node], qualified: &str) -> &'a Node {
    let matching: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.qualified_name.as_deref().unwrap_or(node.name.as_str()) == qualified
        })
        .collect();
    assert_eq!(matching.len(), 1, "expected one {qualified}: {nodes:#?}");
    matching[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &Node, targets: &[&Node]) {
    let actual: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: BTreeSet<_> = targets.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "wrong targets for {:?}; nodes={nodes:#?}; edges={edges:#?}",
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
fn namespace_alias_resolves_to_original_namespace_without_sibling_fanout() {
    let source = r#"namespace Original { int convert() { return 1; } }
namespace Decoy { int convert() { return 2; } }
namespace Selected = Original;
int run() { return Selected::convert(); }
"#;
    let result = graph_with_facts(&[("src/alias.cpp", source)]);

    let (nodes, edges) = (&result.nodes, &result.edges);
    let original = function(nodes, "Original::convert");
    let decoy = function(nodes, "Decoy::convert");
    assert_ne!(original.id, decoy.id);
    exact_calls(nodes, edges, function(nodes, "run"), &[original]);

    let site = import_call_site(&result, "src/alias.cpp", source, "Selected::convert()");
    let (site_nodes, site_edges) = graph_from_call_sites(&result, "src/alias.cpp", &[site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        function(&site_nodes, "run"),
        &[function(&site_nodes, "Original::convert")],
    );
    let binding = import_binding_in_source(
        nodes,
        "src/alias.cpp",
        source,
        "namespace Selected = Original;",
        NodeType::Module,
    );
    assert_import_binding_use(
        edges,
        import_source_function(nodes, "src/alias.cpp", "run"),
        binding,
    );
    assert_import_binding_search(nodes, edges, binding, "Selected", "Original");
}

#[test]
fn using_declaration_selects_one_namespaced_function() {
    let source = r#"namespace First { int finish() { return 1; } }
namespace Second { int finish() { return 2; } }
namespace Client {
    using First::finish;
    int run() { return finish(); }
}
"#;
    let result = graph_with_facts(&[("src/using.cpp", source)]);

    let (nodes, edges) = (&result.nodes, &result.edges);
    function(nodes, "Second::finish");
    exact_calls(
        nodes,
        edges,
        function(nodes, "Client::run"),
        &[function(nodes, "First::finish")],
    );

    let site = import_call_site(&result, "src/using.cpp", source, "return finish()");
    let (site_nodes, site_edges) = graph_from_call_sites(&result, "src/using.cpp", &[site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        function(&site_nodes, "Client::run"),
        &[function(&site_nodes, "First::finish")],
    );
    let binding = import_binding_in_source(
        nodes,
        "src/using.cpp",
        source,
        "using First::finish;",
        NodeType::Import,
    );
    assert_import_binding_use(
        edges,
        import_source_function(nodes, "src/using.cpp", "run"),
        binding,
    );
    assert_import_binding_search(nodes, edges, binding, "finish", "First::finish");
}

#[test]
fn explicit_template_arguments_link_to_one_source_declaration() {
    let (nodes, edges) = graph(&[(
        "src/templates.cpp",
        r#"template<typename T> T identity(T value) { return value; }
int use_int() { return identity<int>(1); }
double use_double() { return identity<double>(2.0); }
"#,
    )]);
    let identities: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "identity")
        .collect();
    assert_eq!(
        identities.len(),
        1,
        "template instantiations are not separate source declarations"
    );
    for caller in ["use_int", "use_double"] {
        exact_calls(&nodes, &edges, function(&nodes, caller), &identities);
    }
}

#[test]
fn block_local_callback_shadowing_does_not_escape_its_block() {
    let (nodes, edges) = graph(&[(
        "src/shadow.cpp",
        r#"int helper() { return 1; }
int shadowed(int (*callback)()) {
    int result = 0;
    { auto helper = callback; result = helper(); }
    return result;
}
int after_block(int (*callback)()) {
    { auto helper = callback; (void)helper; }
    return helper();
}
"#,
    )]);
    let helper = function(&nodes, "helper");
    let shadowed = function(&nodes, "shadowed");
    assert!(
        !edges.iter().any(|edge| {
            edge.edge_type == EdgeType::Calls && edge.from == shadowed.id && edge.to == helper.id
        }),
        "unknown callback must not be resolved to the shadowed global function"
    );
    exact_calls(&nodes, &edges, function(&nodes, "after_block"), &[helper]);
}

#[test]
fn explicit_base_qualification_selects_the_named_base_in_multiple_inheritance() {
    let (nodes, edges) = graph(&[(
        "src/bases.cpp",
        r#"struct Left { int send() { return 1; } };
struct Right { int send() { return 2; } };
struct Child : Left, Right {
    int from_left() { return Left::send(); }
    int from_right() { return Right::send(); }
};
"#,
    )]);
    let child = nodes
        .iter()
        .find(|node| node.name.as_str() == "Child" && node.node_type != NodeType::Function)
        .expect("Child type");
    let bases: BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Extends && edge.from == child.id)
        .filter_map(|edge| nodes.iter().find(|node| node.id == edge.to))
        .map(|node| node.name.as_str())
        .collect();
    assert_eq!(bases, BTreeSet::from(["Left", "Right"]));
    for (caller, target) in [
        ("Child::from_left", "Left::send"),
        ("Child::from_right", "Right::send"),
    ] {
        exact_calls(
            &nodes,
            &edges,
            function(&nodes, caller),
            &[function(&nodes, target)],
        );
    }
}

#[test]
fn static_functions_with_identical_names_stay_in_their_translation_units() {
    let (nodes, edges) = graph(&[
        (
            "src/first.cpp",
            "static int local() { return 1; } int first() { return local(); }",
        ),
        (
            "src/second.cpp",
            "static int local() { return 2; } int second() { return local(); }",
        ),
    ]);
    let locals: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "local")
        .collect();
    assert_eq!(
        locals.len(),
        2,
        "internal-linkage functions collapsed across translation units"
    );
    assert_ne!(locals[0].id, locals[1].id);
    for (file, caller) in [("src/first.cpp", "first"), ("src/second.cpp", "second")] {
        let target = locals
            .iter()
            .find(|node| {
                node.file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
            })
            .expect("translation-unit local function");
        exact_calls(&nodes, &edges, function(&nodes, caller), &[*target]);
    }
}

#[test]
fn sizeof_decltype_and_noexcept_operands_do_not_create_executable_calls() {
    let (nodes, edges) = graph(&[(
        "src/unevaluated.cpp",
        r#"int phantom() { return 1; }
int real() { return 2; }
int inspect() {
    auto bytes = sizeof(phantom());
    decltype(phantom()) value = 0;
    bool safe = noexcept(phantom());
    return real() + static_cast<int>(bytes) + value + safe;
}
"#,
    )]);
    function(&nodes, "phantom");
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "inspect"),
        &[function(&nodes, "real")],
    );
}

// The vendor dependency is intentionally absent from this partial source graph.
// Its import remains a real source binding; unrelated local declarations exist.
fn missing_namespace_alias_graph() -> (&'static str, AcceptanceGraph) {
    let source = "#include \"vendor.hpp\"\nnamespace Selected = Vendor;\nint run() { return Selected::convert(); }\n";
    let result = graph_with_facts(&[
        ("src/missing_alias.cpp", source),
        ("src/decoy_alias.cpp", "namespace Decoy { int convert() { return 1; } }\n"),
        ("src/outside_alias.cpp", "namespace Selected { int convert() { return 2; } }\nint outside() { return Selected::convert(); }\n"),
    ]);
    (source, result)
}

#[test]
fn missing_namespace_alias_uses_actual_binding_without_decoy_or_cross_file_capture() {
    let (source, result) = missing_namespace_alias_graph();
    let nodes = &result.nodes;
    let caller = import_source_function(nodes, "src/missing_alias.cpp", "run");
    let original_name_decoy = import_source_function(nodes, "src/decoy_alias.cpp", "convert");
    let alias_decoy = import_source_function(nodes, "src/outside_alias.cpp", "convert");
    assert_ne!(original_name_decoy.id, alias_decoy.id);
    let site = import_call_site(
        &result,
        "src/missing_alias.cpp",
        source,
        "Selected::convert()",
    );
    let (_, site_edges) = graph_from_call_sites(&result, "src/missing_alias.cpp", &[site]);
    assert!(!site_edges.iter().any(|edge| edge.edge_type == EdgeType::Calls && [original_name_decoy.id, alias_decoy.id].contains(&edge.to)), "missing imported declaration captured an unrelated original-name/alias decoy: {site_edges:#?}");
    // The alias is absent from this other file. Its own source declaration must
    // win even while another importer has a binding with the same local spelling.
    let outside = import_source_function(nodes, "src/outside_alias.cpp", "outside");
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
        "src/missing_alias.cpp",
        source,
        "namespace Selected = Vendor;",
        NodeType::Module,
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
fn missing_namespace_alias_binding_is_findable_by_alias_and_original_name() {
    let (source, result) = missing_namespace_alias_graph();
    let binding = import_binding_in_source(
        &result.nodes,
        "src/missing_alias.cpp",
        source,
        "namespace Selected = Vendor;",
        NodeType::Module,
    );
    assert_import_binding_search(&result.nodes, &result.edges, binding, "Selected", "Vendor");
}

// The vendor dependency is intentionally absent from this partial source graph.
// Its import remains a real source binding; unrelated local declarations exist.
fn missing_using_graph() -> (&'static str, AcceptanceGraph) {
    let source = "#include \"vendor.hpp\"\nnamespace Client { using Vendor::finish; int run() { return finish(); } }\n";
    let result = graph_with_facts(&[
        ("src/missing_using.cpp", source),
        (
            "src/decoy_using.cpp",
            "namespace Decoy { int finish() { return 1; } }\n",
        ),
        (
            "src/outside_using.cpp",
            "namespace Outside { int finish() { return 2; } int outside() { return finish(); } }\n",
        ),
    ]);
    (source, result)
}

#[test]
fn missing_using_uses_actual_binding_without_decoy_or_cross_file_capture() {
    let (source, result) = missing_using_graph();
    let nodes = &result.nodes;
    let caller = import_source_function(nodes, "src/missing_using.cpp", "run");
    let original_name_decoy = import_source_function(nodes, "src/decoy_using.cpp", "finish");
    let alias_decoy = import_source_function(nodes, "src/outside_using.cpp", "finish");
    assert_ne!(original_name_decoy.id, alias_decoy.id);
    let site = import_call_site(&result, "src/missing_using.cpp", source, "return finish()");
    let (_, site_edges) = graph_from_call_sites(&result, "src/missing_using.cpp", &[site]);
    assert!(!site_edges.iter().any(|edge| edge.edge_type == EdgeType::Calls && [original_name_decoy.id, alias_decoy.id].contains(&edge.to)), "missing imported declaration captured an unrelated original-name/alias decoy: {site_edges:#?}");
    // The alias is absent from this other file. Its own source declaration must
    // win even while another importer has a binding with the same local spelling.
    let outside = import_source_function(nodes, "src/outside_using.cpp", "outside");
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
        "src/missing_using.cpp",
        source,
        "using Vendor::finish;",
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
fn missing_using_binding_is_findable_by_alias_and_original_name() {
    let (source, result) = missing_using_graph();
    let binding = import_binding_in_source(
        &result.nodes,
        "src/missing_using.cpp",
        source,
        "using Vendor::finish;",
        NodeType::Import,
    );
    assert_import_binding_search(
        &result.nodes,
        &result.edges,
        binding,
        "finish",
        "Vendor::finish",
    );
}

#[test]
fn using_function_binding_is_shadowed_by_callback_parameter_only_in_its_function() {
    // The vendor dependency is absent; the lexical callback binding is known
    // even though its runtime destination is not. Its scope ends at this method.
    let file = "src/import_callback.cpp";
    let source = "#include \"vendor.hpp\"\nnamespace Client {\n  using Vendor::finish;\n  int shadowed(int (*finish)()) { return finish(); }\n  int restored() { return finish(); }\n}\n";
    let result = graph_with_facts(&[
        (file, source),
        (
            "src/original_decoy.cpp",
            "namespace Decoy { int finish() { return 1; } }\n",
        ),
        (
            "src/alias_decoy.cpp",
            "namespace Other { int finish() { return 2; } }\n",
        ),
    ]);
    let nodes = &result.nodes;
    let shadowed = import_source_function(nodes, file, "shadowed");
    let restored = import_source_function(nodes, file, "restored");
    let binding = import_binding_in_source(
        nodes,
        file,
        source,
        "using Vendor::finish;",
        NodeType::Import,
    );
    let original_decoy = import_source_function(nodes, "src/original_decoy.cpp", "finish");
    let alias_decoy = import_source_function(nodes, "src/alias_decoy.cpp", "finish");
    assert_ne!(original_decoy.id, alias_decoy.id);
    let start = source.find("return finish()").unwrap() + "return ".len();
    let facts = call_facts_in_span(&result, file, start, start + "finish()".len());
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
    let start = source.rfind("return finish()").unwrap() + "return ".len();
    let facts = call_facts_in_span(&result, file, start, start + "finish()".len());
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

#[path = "cpp_execution.rs"]
mod execution;

#[path = "cpp_lambda_identity.rs"]
mod lambda_identity;

mod receiver_binding_contract {
    use super::*;

    fn declaration_inventory(graph: &AcceptanceGraph, expected: &[&str]) {
        let callables: Vec<_> = graph
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .collect();
        let names: BTreeSet<_> = callables
            .iter()
            .map(|node| node.qualified_name.as_deref().unwrap_or(node.name.as_str()))
            .collect();
        assert_eq!(names, expected.iter().copied().collect());
        assert_eq!(callables.len(), expected.len(), "no phantom callable nodes");
        assert!(callables.iter().all(|node| node.start_byte.is_some()));
    }

    fn site_targets(
        graph: &AcceptanceGraph,
        file: &str,
        source: &str,
        text: &str,
        caller: &str,
        expected: &[&str],
    ) {
        assert_eq!(source.matches(text).count(), 1, "unique invocation");
        let prefix = if text.starts_with("return ") {
            "return ".len()
        } else {
            0
        };
        let start = source.find(text).unwrap() + prefix;
        let invocation = &text[prefix..];
        let facts = call_facts_at(graph, file, start);
        assert_eq!(
            facts.len(),
            1,
            "member invocation retains native call evidence"
        );
        let extraction = graph
            .extractions
            .iter()
            .find(|extraction| extraction.path.ends_with(file))
            .unwrap();
        assert_eq!(
            native_call_span(extraction, facts[0]),
            Some((start, start + invocation.len())),
            "native evidence identifies the actual source invocation"
        );
        let targets: Vec<_> = expected
            .iter()
            .map(|name| function(&graph.nodes, name))
            .collect();
        exact_calls(
            &graph.nodes,
            &graph.edges,
            function(&graph.nodes, caller),
            &targets,
        );
        let (nodes, edges) = graph_from_call_sites(graph, file, &[start]);
        let targets: Vec<_> = expected.iter().map(|name| function(&nodes, name)).collect();
        exact_calls(&nodes, &edges, function(&nodes, caller), &targets);
    }

    #[test]
    fn standard_receiver_does_not_capture_same_file_free_function() {
        // The standard library declaration is valid but outside this source graph.
        let file = "src/standard_receiver.cpp";
        let source = "#include <vector>\nint size() { return 1; }\nint run(const std::vector<int>& values) { return values.size(); }\n";
        let graph = graph_with_facts(&[(file, source)]);
        declaration_inventory(&graph, &["size", "run"]);
        site_targets(&graph, file, source, "values.size()", "run", &[]);
    }

    #[test]
    fn external_receiver_does_not_capture_same_file_unrelated_method() {
        // vendor.hpp supplies Vendor::Client::flush; its source is omitted.
        let file = "src/external_receiver.cpp";
        let source = "#include \"vendor.hpp\"\nstruct Decoy { int flush() { return 1; } };\nint run(Vendor::Client& client) { return client.flush(); }\n";
        let graph = graph_with_facts(&[(file, source)]);
        declaration_inventory(&graph, &["Decoy::flush", "run"]);
        site_targets(&graph, file, source, "client.flush()", "run", &[]);
    }

    #[test]
    fn external_arrow_receiver_does_not_capture_cross_file_callable() {
        let file = "src/external_arrow.cpp";
        let source = "#include \"vendor.hpp\"\nint run(Vendor::Client* client) { return client->flush(); }\n";
        // Each graph has exactly one eligible homonym: ambiguity must not hide
        // an incorrect selector-only fallback.
        for (decoy, declaration) in [
            ("int flush() { return 1; }\n", "flush"),
            (
                "struct Decoy { int flush() { return 1; } };\n",
                "Decoy::flush",
            ),
        ] {
            let graph = graph_with_facts(&[(file, source), ("src/decoy.cpp", decoy)]);
            declaration_inventory(&graph, &["run", declaration]);
            site_targets(&graph, file, source, "client->flush()", "run", &[]);
        }
    }

    #[test]
    fn external_receiver_does_not_capture_foreign_language_function() {
        let file = "src/external_foreign.cpp";
        let source =
            "#include \"vendor.hpp\"\nint run(Vendor::Client& client) { return client.flush(); }\n";
        let graph = graph_with_facts(&[
            (file, source),
            ("src/decoy.c", "int flush(void) { return 1; }\n"),
        ]);
        declaration_inventory(&graph, &["run", "decoy::flush"]);
        site_targets(&graph, file, source, "client.flush()", "run", &[]);
    }

    #[test]
    fn dependent_receiver_does_not_capture_unrelated_free_function() {
        // This valid template requires flush only when instantiated. Nothing in
        // its source proves a particular receiver class or method declaration.
        let file = "src/dependent_receiver.cpp";
        let source = "int flush() { return 1; }\ntemplate<typename T> int run(T& value) { return value.flush(); }\n";
        let graph = graph_with_facts(&[(file, source)]);
        declaration_inventory(&graph, &["flush", "run"]);
        site_targets(&graph, file, source, "value.flush()", "run", &[]);
    }

    #[test]
    fn proven_dot_arrow_free_and_qualified_calls_retain_exact_targets() {
        let file = "src/proven_receivers.cpp";
        let source = r#"struct Known { int flush() { return 1; } };
struct Decoy { int flush() { return 2; } };
int flush() { return 3; }
namespace Utility { int flush() { return 4; } }
int dot(Known& value) { return value.flush(); }
int arrow(Known* value) { return value->flush(); }
int free_call() { return flush(); }
int qualified_call() { return Utility::flush(); }
"#;
        let graph = graph_with_facts(&[(file, source)]);
        declaration_inventory(
            &graph,
            &[
                "Known::flush",
                "Decoy::flush",
                "flush",
                "Utility::flush",
                "dot",
                "arrow",
                "free_call",
                "qualified_call",
            ],
        );
        for (text, caller, target) in [
            ("value.flush()", "dot", "Known::flush"),
            ("value->flush()", "arrow", "Known::flush"),
            ("return flush()", "free_call", "flush"),
            ("Utility::flush()", "qualified_call", "Utility::flush"),
        ] {
            site_targets(&graph, file, source, text, caller, &[target]);
        }
    }
}

mod distinct_import_owner_contract {
    use super::*;

    const FILE: &str = "src/distinct_import_owners.cpp";
    const FULL_FILE: &str = "/repo/src/distinct_import_owners.cpp";
    const SOURCE: &str = "namespace First { struct Base { using value = int; }; struct Derived : Base { using Base::value; }; }\nnamespace Second { struct Base { using value = int; }; struct Derived : Base { using Base::value; }; }\n";

    fn expected_sites(source: &str) -> Vec<(u32, u32, &'static str)> {
        let sites: Vec<_> = source
            .match_indices("using Base::value;")
            .zip(["First::Derived", "Second::Derived"])
            .map(|((start, text), owner)| (start as u32, (start + text.len()) as u32, owner))
            .collect();
        assert_eq!(source.matches("using Base::value;").count(), 2);
        assert_eq!(sites.len(), 2);
        sites
    }

    fn exact_native_import_sites(symbols: &[rgctl_plugin_api::Symbol], source: &str) {
        let mut imports: Vec<_> = symbols
            .iter()
            .filter(|symbol| symbol.symbol_type == rgctl_plugin_api::SymbolType::Import)
            .collect();
        assert_eq!(
            imports.len(),
            2,
            "both source using declarations survive extraction"
        );
        imports.sort_by_key(|symbol| symbol.start_byte);
        for (symbol, (start, end, owner)) in imports.iter().zip(expected_sites(source)) {
            assert_eq!(symbol.start_byte, Some(start));
            assert_eq!(symbol.end_byte, Some(end));
            assert_eq!(&source[start as usize..end as usize], "using Base::value;");
            let binding = symbol
                .import_binding
                .as_deref()
                .expect("native using binding");
            assert_eq!(binding.local.as_ref(), "value");
            assert_eq!(binding.target.as_ref(), "Base::value");
            assert_eq!(binding.module.as_deref(), Some("Base"));
            assert_eq!(binding.imported.as_deref(), Some("value"));
            assert_eq!(binding.scope_owner.as_deref(), Some(owner));
        }
    }

    fn exact_persisted_import_sites(
        graph: &AcceptanceGraph,
        source: &str,
    ) -> Vec<(String, String)> {
        let mut imports: Vec<_> = graph
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Import)
            .collect();
        assert_eq!(
            imports.len(),
            2,
            "different namespace/class owners retain two graph nodes"
        );
        imports.sort_by_key(|node| node.start_byte);
        let ids: BTreeSet<_> = imports.iter().map(|node| node.id).collect();
        assert_eq!(
            ids.len(),
            2,
            "distinct source owners must have distinct UUIDs"
        );
        let mut owner_ids = Vec::new();
        for (node, (start, end, owner)) in imports.iter().zip(expected_sites(source)) {
            assert_eq!(node.start_byte, Some(start));
            assert_eq!(node.end_byte, Some(end));
            assert_eq!(node.name.as_str(), "value");
            assert_eq!(node.qualified_name.as_deref(), Some("Base::value"));
            assert!(
                node.file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(FILE))
            );
            owner_ids.push((owner.to_owned(), node.id.to_string()));
        }
        owner_ids
    }

    #[test]
    fn using_declarations_in_distinct_namespace_class_owners_keep_native_and_graph_identity() {
        let registry = acceptance_registry();
        let plugin = registry.get_plugin_for_file(Path::new(FULL_FILE)).unwrap();
        let mut stable_owner_ids = None;
        for source in [SOURCE.to_owned(), format!("\n \n{SOURCE}")] {
            // Public APIs are independently exercised. Neither result is
            // manufactured from the other extraction path.
            let single = plugin
                .extract_all(Path::new(FULL_FILE), source.as_bytes())
                .unwrap();
            exact_native_import_sites(&single.symbols, &source);
            let split = plugin
                .extract_symbols(Path::new(FULL_FILE), source.as_bytes())
                .unwrap();
            exact_native_import_sites(&split, &source);

            // Existing acceptance helper preserves native declarations and facts
            // through the normal graph producer; no filtered/fake declarations.
            let graph = graph_with_facts(&[(FILE, &source)]);
            exact_native_import_sites(&graph.extractions[0].symbols, &source);
            let owner_ids = exact_persisted_import_sites(&graph, &source);
            if let Some(expected) = &stable_owner_ids {
                assert_eq!(
                    &owner_ids, expected,
                    "unrelated whitespace must not change binding IDs"
                );
            } else {
                stable_owner_ids = Some(owner_ids);
            }
        }
    }

    fn role_sites(source: &str) -> Vec<(u32, u32, bool)> {
        [
            ("using typename Base<T>::value;", true),
            ("using Base<T>::value;", false),
        ]
        .into_iter()
        .map(|(text, type_only)| {
            assert_eq!(source.matches(text).count(), 1);
            let start = source.find(text).unwrap() as u32;
            (start, start + text.len() as u32, type_only)
        })
        .collect()
    }

    fn exact_native_import_roles(symbols: &[rgctl_plugin_api::Symbol], source: &str) {
        let mut imports: Vec<_> = symbols
            .iter()
            .filter(|symbol| symbol.symbol_type == rgctl_plugin_api::SymbolType::Import)
            .collect();
        assert_eq!(
            imports.len(),
            2,
            "both AST using roles retain source evidence"
        );
        imports.sort_by_key(|symbol| symbol.start_byte);
        for (symbol, (start, end, type_only)) in imports.iter().zip(role_sites(source)) {
            assert_eq!(symbol.start_byte, Some(start));
            assert_eq!(symbol.end_byte, Some(end));
            let binding = symbol
                .import_binding
                .as_deref()
                .expect("native using binding");
            assert_eq!(binding.local.as_ref(), "value");
            assert_eq!(binding.target.as_ref(), "Base<T>::value");
            assert_eq!(binding.module.as_deref(), Some("Base<T>"));
            assert_eq!(binding.imported.as_deref(), Some("value"));
            assert_eq!(binding.scope_owner.as_deref(), Some("Derived"));
            assert_eq!(
                binding.type_only, type_only,
                "typename and unresolved using have different native roles"
            );
        }
    }

    fn exact_persisted_import_roles(graph: &AcceptanceGraph, source: &str) -> Vec<(bool, String)> {
        let mut imports: Vec<_> = graph
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Import)
            .collect();
        assert_eq!(
            imports.len(),
            2,
            "distinct type/unresolved using roles retain both source nodes"
        );
        imports.sort_by_key(|node| node.start_byte);
        assert_ne!(
            imports[0].id, imports[1].id,
            "distinct source import roles must not share a UUID"
        );
        imports
            .iter()
            .zip(role_sites(source))
            .map(|(node, (start, end, type_only))| {
                assert_eq!(node.start_byte, Some(start));
                assert_eq!(node.end_byte, Some(end));
                assert_eq!(node.name.as_str(), "value");
                assert_eq!(node.qualified_name.as_deref(), Some("Base<T>::value"));
                assert!(
                    node.file_path
                        .as_deref()
                        .is_some_and(|path| path.ends_with(FILE))
                );
                (type_only, node.id.to_string())
            })
            .collect()
    }

    // C++17 accepts this fixture; pinned tree-sitter-cpp 0.23.4 recovers
    // typename using with an ERROR node. Preserve its actual native extraction,
    // including preps and relations, through the normal graph producer without
    // the generic harness syntax precondition. Only the typename test uses this.
    fn compiler_valid_typename_using_graph(source: &str) -> AcceptanceGraph {
        let extractor = acceptance_extractor();
        let extractions = vec![extractor
            .extract_file_with_source(Path::new(FULL_FILE), source.as_bytes().to_vec())
            .expect("extract compiler-valid typename using fixture")];
        let mut builder = GraphBuilder::new();
        builder.set_materialize_fields(true);
        extractor
            .populate_graph(&extractions, &mut builder)
            .expect("populate graph from actual native using facts");
        let (nodes, edges) = builder.into_graph();
        AcceptanceGraph {
            nodes,
            edges,
            extractions,
        }
    }

    #[test]
    fn typename_and_unresolved_using_in_one_owner_keep_distinct_source_roles_and_identity() {
        // Valid C++17, checked independently with clang++ -fsyntax-only.
        // This contract concerns different AST roles, not identical same-kind repeats.
        let original = "template<class T> struct Base { using value = int; };\ntemplate<class T> struct Derived : Base<T> { using typename Base<T>::value; using Base<T>::value; };\n";
        let registry = acceptance_registry();
        let plugin = registry.get_plugin_for_file(Path::new(FULL_FILE)).unwrap();
        let mut stable_role_ids = None;
        for source in [original.to_owned(), format!("\n \n{original}")] {
            let single = plugin
                .extract_all(Path::new(FULL_FILE), source.as_bytes())
                .unwrap();
            exact_native_import_roles(&single.symbols, &source);
            let split = plugin
                .extract_symbols(Path::new(FULL_FILE), source.as_bytes())
                .unwrap();
            exact_native_import_roles(&split, &source);
            let graph = compiler_valid_typename_using_graph(&source);
            exact_native_import_roles(&graph.extractions[0].symbols, &source);
            let role_ids = exact_persisted_import_roles(&graph, &source);
            if let Some(expected) = &stable_role_ids {
                assert_eq!(
                    &role_ids, expected,
                    "unrelated whitespace must not change import role IDs"
                );
            } else {
                stable_role_ids = Some(role_ids);
            }
        }
    }
}
