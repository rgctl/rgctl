//! Source execution contexts are independent of declaration presence and identity.
use super::*;

const FILE: &str = "src/execution.cpp";
const FULL_FILE: &str = "/repo/src/execution.cpp";

fn built(source: &str, expected_functions: &[&str]) -> AcceptanceGraph {
    let graph = graph_with_facts(&[(FILE, source)]);
    let functions: Vec<_> = graph
        .nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function)
        .collect();
    let names: BTreeSet<_> = functions.iter().map(|node| node.name.as_str()).collect();
    assert_eq!(
        names,
        expected_functions.iter().copied().collect(),
        "exact named declaration inventory"
    );
    assert_eq!(
        functions.len(),
        expected_functions.len(),
        "no duplicate declarations"
    );
    for node in &graph.nodes {
        assert_ne!(
            node.properties.get("is_external_stub").map(String::as_str),
            Some("true"),
            "inert syntax must not create external declaration placeholders: {node:?}"
        );
        if node.node_type == NodeType::Function {
            assert_eq!(node.file_path.as_deref(), Some(FULL_FILE));
            assert!(
                node.start_byte
                    .zip(node.end_byte)
                    .is_some_and(|(start, end)| start < end)
            );
        }
    }
    graph
}

fn site(source: &str, marker: &str, invocation: &str) -> (usize, usize) {
    assert_eq!(
        source.matches(marker).count(),
        1,
        "unique source context: {marker}"
    );
    assert_eq!(
        marker.matches(invocation).count(),
        1,
        "unique invocation in context"
    );
    let start = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    (start, start + invocation.len())
}

fn native_site(
    graph: &AcceptanceGraph,
    source: &str,
    marker: &str,
    invocation: &str,
    expected_owner: Option<&Node>,
) {
    let (start, end) = site(source, marker, invocation);
    let facts = call_facts_for_span(graph, FILE, start, end);
    match expected_owner {
        None => assert!(
            facts.is_empty(),
            "unevaluated source invocation produced executable Calls: {marker}; {facts:#?}"
        ),
        Some(owner) => {
            assert_eq!(
                facts.len(),
                1,
                "exactly one evaluated native call: {marker}"
            );
            assert_eq!(
                facts[0].from,
                owner
                    .qualified_name
                    .as_deref()
                    .unwrap_or(owner.name.as_str()),
                "source call must belong to the actual executable owner"
            );
            let (nodes, edges) = graph_from_call_spans(graph, FILE, &[(start, end)]);
            let expected = source[start..end].split('(').next().unwrap();
            exact_calls(&nodes, &edges, owner, &[function(&graph.nodes, expected)]);
        }
    }
}

fn ordinary_operand(source: &str, marker: &str) {
    let graph = built(source, &["phantom", "real", "inspect"]);
    native_site(&graph, source, marker, "phantom()", None);
    let owner = function(&graph.nodes, "inspect");
    native_site(&graph, source, "return real()", "real()", Some(owner));
    exact_calls(
        &graph.nodes,
        &graph.edges,
        owner,
        &[function(&graph.nodes, "real")],
    );
    for name in ["phantom", "real"] {
        exact_calls(
            &graph.nodes,
            &graph.edges,
            function(&graph.nodes, name),
            &[],
        );
    }
}

#[test]
fn sizeof_operand_has_no_native_call_and_keeps_adjacent_evaluated_call() {
    ordinary_operand(
        "int phantom() { return 1; } int real() { return 2; } int inspect() { auto bytes = sizeof(phantom()); return real() + bytes; }",
        "sizeof(phantom())",
    );
}

#[test]
fn decltype_operand_has_no_native_call_and_keeps_adjacent_evaluated_call() {
    ordinary_operand(
        "int phantom() { return 1; } int real() { return 2; } int inspect() { decltype(phantom()) value = 0; return real() + value; }",
        "decltype(phantom())",
    );
}

#[test]
fn noexcept_operand_has_no_native_call_and_keeps_adjacent_evaluated_call() {
    ordinary_operand(
        "int phantom() { return 1; } int real() { return 2; } int inspect() { bool safe = noexcept(phantom()); return real() + safe; }",
        "noexcept(phantom())",
    );
}

#[test]
fn inert_occurrences_are_rejected_even_when_the_same_target_is_called_elsewhere() {
    let source = r#"int shared() { return 1; }
int inspect() {
    auto bytes = sizeof(shared());
    shared();
    decltype(shared()) value = shared();
    bool safe = noexcept(shared());
    return shared() + value + bytes + safe;
}"#;
    let graph = built(source, &["shared", "inspect"]);
    let owner = function(&graph.nodes, "inspect");
    for marker in [
        "sizeof(shared())",
        "decltype(shared())",
        "noexcept(shared())",
    ] {
        native_site(&graph, source, marker, "shared()", None);
    }
    for marker in ["    shared();", "value = shared()", "return shared()"] {
        native_site(&graph, source, marker, "shared()", Some(owner));
    }
    let native: Vec<_> = graph.extractions[0]
        .relations
        .iter()
        .filter(|relation| relation.relation_type == rgctl_plugin_api::RelationType::Calls)
        .collect();
    assert_eq!(
        native.len(),
        3,
        "only the three evaluated source occurrences execute"
    );
    exact_calls(
        &graph.nodes,
        &graph.edges,
        owner,
        &[function(&graph.nodes, "shared")],
    );
}

#[test]
fn nested_unevaluated_operands_suppress_all_nested_calls_and_restore_the_owner() {
    let source = r#"int inner() { return 1; }
int outer(int value) { return value; }
int real() { return 2; }
int inspect() {
    auto bytes = sizeof(noexcept(outer(inner())));
    decltype(outer(inner())) value = 0;
    return real() + value + bytes;
}
int neighbor() { return inner(); }
"#;
    let graph = built(source, &["inner", "outer", "real", "inspect", "neighbor"]);
    for marker in [
        "sizeof(noexcept(outer(inner())))",
        "decltype(outer(inner()))",
    ] {
        native_site(&graph, source, marker, "outer(inner())", None);
        native_site(&graph, source, marker, "inner()", None);
    }
    let owner = function(&graph.nodes, "inspect");
    native_site(&graph, source, "return real()", "real()", Some(owner));
    exact_calls(
        &graph.nodes,
        &graph.edges,
        owner,
        &[function(&graph.nodes, "real")],
    );
    let neighbor = function(&graph.nodes, "neighbor");
    native_site(&graph, source, "return inner()", "inner()", Some(neighbor));
    exact_calls(
        &graph.nodes,
        &graph.edges,
        neighbor,
        &[function(&graph.nodes, "inner")],
    );
}

#[test]
fn noexcept_specifier_has_no_native_call_and_preserves_function_body_calls() {
    let source = "int phantom() { return 1; } int real() { return 2; } int inspect() noexcept(noexcept(phantom())) { return real(); }";
    ordinary_operand(source, "noexcept(noexcept(phantom()))");
}

fn lambda_fixture(captured: bool) {
    let source = if captured {
        r#"int capture_source() { return 1; }
int body() { return 2; }
int real() { return 3; }
int inspect() {
    using Closure = decltype([capture = capture_source()] { return body() + capture; });
    return real();
}
"#
    } else {
        r#"int body() { return 2; }
int real() { return 3; }
int inspect() {
    using Closure = decltype([] { return body(); });
    return real();
}
"#
    };
    let graph = graph_with_facts(&[(FILE, source)]);
    let lambda_start = source
        .find(if captured { "[capture =" } else { "[] {" })
        .unwrap();
    let lambdas: Vec<_> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.file_path.as_deref() == Some(FULL_FILE)
                && node.start_byte == Some(lambda_start as u32)
        })
        .collect();
    assert_eq!(
        lambdas.len(),
        1,
        "unevaluated context must retain the lambda declaration"
    );
    let lambda = lambdas[0];
    let expected_functions = if captured { 5 } else { 4 };
    let functions: Vec<_> = graph
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::Function)
        .collect();
    assert_eq!(
        functions.len(),
        expected_functions,
        "exact callable inventory including one lambda"
    );
    assert_eq!(
        functions
            .iter()
            .map(|n| n.id)
            .collect::<BTreeSet<_>>()
            .len(),
        expected_functions
    );
    assert!(
        !graph
            .nodes
            .iter()
            .any(|n| n.properties.get("is_external_stub").map(String::as_str) == Some("true"))
    );
    let owner = function(&graph.nodes, "inspect");
    if captured {
        native_site(
            &graph,
            source,
            "[capture = capture_source()]",
            "capture_source()",
            None,
        );
    }
    native_site(&graph, source, "return body()", "body()", Some(lambda));
    native_site(&graph, source, "return real()", "real()", Some(owner));
    exact_calls(
        &graph.nodes,
        &graph.edges,
        lambda,
        &[function(&graph.nodes, "body")],
    );
    exact_calls(
        &graph.nodes,
        &graph.edges,
        owner,
        &[function(&graph.nodes, "real")],
    );
}

#[test]
fn unevaluated_lambda_declaration_retains_its_own_executable_body() {
    lambda_fixture(false);
}

#[test]
fn unevaluated_lambda_capture_initializer_is_inert_while_its_body_remains_executable() {
    lambda_fixture(true);
}

fn construction(unevaluated: bool) {
    let source = if unevaluated {
        "struct Box { explicit Box(int value) {} }; int argument() { return 1; } int real() { return 2; } int inspect() { auto bytes = sizeof(new Box(argument())); return real() + bytes; }"
    } else {
        "struct Box { explicit Box(int value) {} }; int argument() { return 1; } int real() { return 2; } int inspect() { auto value = new Box(argument()); return real(); }"
    };
    let graph = graph_with_facts(&[(FILE, source)]);
    let types: Vec<_> = graph
        .nodes
        .iter()
        .filter(|node| {
            matches!(node.node_type, NodeType::Class | NodeType::Struct)
                && node.name == "Box"
                && node.file_path.as_deref() == Some(FULL_FILE)
        })
        .collect();
    assert_eq!(types.len(), 1, "one actual Box declaration");
    assert!(
        !graph.nodes.iter().any(|node| {
            node.properties.get("is_external_stub").map(String::as_str) == Some("true")
        }),
        "construction must retain the source type instead of creating a placeholder"
    );
    let owner = function(&graph.nodes, "inspect");
    let (start, end) = site(source, "new Box(argument())", "new Box(argument())");
    let facts: Vec<_> = graph.extractions[0]
        .relations
        .iter()
        .filter(|relation| {
            relation.relation_type == rgctl_plugin_api::RelationType::Instantiates
                && native_call_span(&graph.extractions[0], relation) == Some((start, end))
        })
        .collect();
    let actual: BTreeSet<_> = graph
        .edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Instantiates && edge.from == owner.id)
        .map(|edge| edge.to)
        .collect();
    if unevaluated {
        assert!(
            facts.is_empty(),
            "unevaluated new-expression must not instantiate: {facts:#?}"
        );
        assert!(
            actual.is_empty(),
            "unevaluated new-expression created type Instantiates edges"
        );
        native_site(&graph, source, "new Box(argument())", "argument()", None);
        exact_calls(
            &graph.nodes,
            &graph.edges,
            owner,
            &[function(&graph.nodes, "real")],
        );
    } else {
        assert_eq!(facts.len(), 1, "one actual new-expression instantiation");
        assert_eq!(facts[0].from, "inspect");
        assert_eq!(
            actual,
            BTreeSet::from([types[0].id]),
            "actual new targets source Box only"
        );
        native_site(
            &graph,
            source,
            "new Box(argument())",
            "argument()",
            Some(owner),
        );
        exact_calls(
            &graph.nodes,
            &graph.edges,
            owner,
            &[
                function(&graph.nodes, "argument"),
                function(&graph.nodes, "real"),
            ],
        );
    }
    native_site(&graph, source, "return real()", "real()", Some(owner));
}

#[test]
fn unevaluated_new_expression_creates_neither_instantiation_nor_argument_calls() {
    construction(true);
}

#[test]
fn evaluated_new_expression_preserves_argument_call_and_source_type_instantiation() {
    construction(false);
}

#[test]
fn public_split_api_preserves_only_evaluated_call_and_construction_sites() {
    let source = r#"struct Box { explicit Box(int value) {} };
int phantom() { return 1; }
int real() { return 2; }
int inspect() {
    auto bytes = sizeof(new Box(phantom()));
    decltype(phantom()) value = 0;
    bool safe = noexcept(phantom());
    auto actual = new Box(real());
    return real() + value + safe + bytes;
}
"#;
    let graph = graph_with_facts(&[(FILE, source)]);
    let plugin = acceptance_registry()
        .get_plugin_for_file(Path::new(FULL_FILE))
        .unwrap();
    let symbols = plugin
        .extract_symbols(Path::new(FULL_FILE), source.as_bytes())
        .unwrap();
    let relations = plugin
        .extract_relations(Path::new(FULL_FILE), source.as_bytes(), &symbols)
        .unwrap();
    let declarations: BTreeSet<_> = symbols
        .iter()
        .filter(|symbol| symbol.symbol_type == rgctl_plugin_api::SymbolType::Function)
        .map(|symbol| symbol.name.as_str())
        .collect();
    assert_eq!(
        declarations,
        BTreeSet::from(["Box", "phantom", "real", "inspect"])
    );
    let actual_calls: BTreeSet<_> = relations
        .iter()
        .filter(|relation| relation.relation_type == rgctl_plugin_api::RelationType::Calls)
        .map(|relation| {
            assert_eq!(
                relation.from, "inspect",
                "correct enclosing source function"
            );
            native_call_span(&graph.extractions[0], relation)
                .expect("original source Calls location")
        })
        .collect();
    let expected_calls = BTreeSet::from([
        site(source, "new Box(real())", "real()"),
        site(source, "return real()", "real()"),
    ]);
    assert_eq!(
        actual_calls, expected_calls,
        "split API must suppress unevaluated Calls"
    );
    let actual_construction: Vec<_> = relations
        .iter()
        .filter(|relation| relation.relation_type == rgctl_plugin_api::RelationType::Instantiates)
        .collect();
    assert_eq!(
        actual_construction.len(),
        1,
        "split API must suppress unevaluated construction"
    );
    assert_eq!(actual_construction[0].from, "inspect");
    assert_eq!(actual_construction[0].to, "Box");
    assert_eq!(
        native_call_span(&graph.extractions[0], actual_construction[0]),
        Some(site(source, "new Box(real())", "new Box(real())")),
        "split API retains the actual construction site"
    );
}

#[test]
fn evaluated_lambda_capture_executes_in_host_while_body_keeps_lambda_ownership() {
    let source = r#"int capture_source() { return 1; }
int body() { return 2; }
int real() { return 3; }
int inspect() {
    auto closure = [capture = capture_source()] { return body() + capture; };
    return real();
}
"#;
    let graph = graph_with_facts(&[(FILE, source)]);
    let lambda_start = source.find("[capture =").unwrap();
    let lambdas: Vec<_> = graph
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.file_path.as_deref() == Some(FULL_FILE)
                && node.start_byte == Some(lambda_start as u32)
        })
        .collect();
    assert_eq!(lambdas.len(), 1, "one lambda declaration");
    let lambda = lambdas[0];
    let functions: Vec<_> = graph
        .nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function)
        .collect();
    assert_eq!(functions.len(), 5, "four named functions and one lambda");
    assert!(
        !graph.nodes.iter().any(
            |node| node.properties.get("is_external_stub").map(String::as_str) == Some("true")
        )
    );
    let owner = function(&graph.nodes, "inspect");
    native_site(
        &graph,
        source,
        "[capture = capture_source()]",
        "capture_source()",
        Some(owner),
    );
    native_site(&graph, source, "return body()", "body()", Some(lambda));
    native_site(&graph, source, "return real()", "real()", Some(owner));
    exact_calls(
        &graph.nodes,
        &graph.edges,
        owner,
        &[
            function(&graph.nodes, "capture_source"),
            function(&graph.nodes, "real"),
        ],
    );
    exact_calls(
        &graph.nodes,
        &graph.edges,
        lambda,
        &[function(&graph.nodes, "body")],
    );
}
