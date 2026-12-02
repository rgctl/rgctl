//! Python graph acceptance gaps identified after reviewing `python_langfeatures`,
//! `python_depth_extraction`, Tier 1 callable/lexical identity, and C3 MRO tests.
//! Existing tests cover basic import/heritage/decorator presence, fields, forward
//! calls, typed receivers, ordinary shadowing, and inheritance. These cases pin
//! module alias collisions, comprehension scope, class lexical lookup, async
//! ownership, nested function identity, and executable-looking documentation.
use super::*;

fn function<'a>(nodes: &'a [Node], name: &str, owner: &str) -> &'a Node {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == name
                && node
                    .qualified_name
                    .as_deref()
                    .is_some_and(|qualified| qualified.contains(owner))
        })
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected unique {owner}/{name}: {matches:?}"
    );
    matches[0]
}

fn calls(edges: &[Edge], caller: &Node, callee: &Node) -> bool {
    edges.iter().any(|edge| {
        edge.edge_type == EdgeType::Calls && edge.from == caller.id && edge.to == callee.id
    })
}

#[test]
fn imported_alias_selects_its_module_among_same_named_definitions() {
    let source = "from .left import convert as selected\n\ndef run():\n    return selected(1)\n";
    let built = graph_with_facts(&[
        ("pkg/__init__.py", ""),
        ("pkg/left.py", "def convert(value):\n    return value\n"),
        ("pkg/right.py", "def convert(value):\n    return value\n"),
        ("pkg/consumer.py", source),
    ]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let run = function(nodes, "run", "consumer");
    let left = function(nodes, "convert", "left");
    let right = function(nodes, "convert", "right");
    assert!(
        calls(edges, run, left),
        "relative import alias lost its target"
    );
    assert!(!calls(edges, run, right), "alias bound to unrelated module");
    let binding = import_binding(nodes, "pkg/consumer.py", source, "convert as selected");
    import_usage_at(
        &built,
        "pkg/consumer.py",
        source,
        "selected(1)",
        function(nodes, "run", "consumer"),
        binding,
    );
    prove_site(
        &built,
        "pkg/consumer.py",
        source,
        ("return selected(1)", "selected(1)", false),
        (
            function(nodes, "run", "consumer"),
            &[function(nodes, "convert", "left")],
        ),
    );
}

#[test]
fn comprehension_binding_is_local_to_the_comprehension() {
    let source = r#"def helper():
    return 1

def only_shadowed(callbacks):
    return [helper() for helper in callbacks]

def after_comprehension(callbacks):
    values = [helper for helper in callbacks]
    return helper()
"#;
    let built = graph_with_facts(&[("comprehensions.py", source)]);
    let (nodes, edges) = (built.nodes.clone(), built.edges.clone());
    let helper = function(&nodes, "helper", "comprehensions");
    let shadowed = function(&nodes, "only_shadowed", "comprehensions");
    let after = function(&nodes, "after_comprehension", "comprehensions");
    assert!(
        !calls(&edges, shadowed, helper),
        "comprehension callback must not bind to the module function"
    );
    assert!(
        calls(&edges, after, helper),
        "Python 3 comprehension variable leaked into its enclosing function"
    );
    prove_site(
        &built,
        "comprehensions.py",
        source,
        (
            "return [helper() for helper in callbacks]",
            "helper()",
            true,
        ),
        (shadowed, &[]),
    );
    prove_site(
        &built,
        "comprehensions.py",
        source,
        ("    return helper()", "helper()", false),
        (after, &[helper]),
    );
}

#[test]
fn class_namespace_is_not_an_enclosing_function_scope() {
    let (nodes, edges) = graph(&[(
        "class_scope.py",
        r#"def helper():
    return 1

class Container:
    def helper(self):
        return 2

    def run(self):
        return helper()
"#,
    )]);
    let run = function(&nodes, "run", "Container");
    let method = function(&nodes, "helper", "Container");
    let globals: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == "helper"
                && node.id != method.id
        })
        .collect();
    assert_eq!(globals.len(), 1, "missing module-level helper");
    assert!(
        calls(&edges, run, globals[0]),
        "bare name must use module scope"
    );
    assert!(
        !calls(&edges, run, method),
        "bare name invented self.helper dispatch"
    );
}

#[test]
fn await_and_yield_from_preserve_their_owning_function() {
    let (nodes, edges) = graph(&[(
        "asynchronous.py",
        r#"async def fetch():
    return 1

async def consume():
    return await fetch()

def items():
    yield 1

def stream():
    yield from items()
"#,
    )]);
    let fetch = function(&nodes, "fetch", "asynchronous");
    let consume = function(&nodes, "consume", "asynchronous");
    let items = function(&nodes, "items", "asynchronous");
    let stream = function(&nodes, "stream", "asynchronous");
    assert!(
        calls(&edges, consume, fetch),
        "await operand call disappeared"
    );
    assert!(
        calls(&edges, stream, items),
        "yield-from operand call disappeared"
    );
    assert!(
        !calls(&edges, consume, items),
        "generator call leaked into async owner"
    );
    assert!(
        !calls(&edges, stream, fetch),
        "async call leaked into generator owner"
    );
}

#[test]
fn sibling_nested_functions_have_distinct_identity_and_lexical_targets() {
    let (nodes, edges) = graph(&[(
        "nested.py",
        r#"def first():
    def helper():
        return 1
    return helper()

def second():
    def helper():
        return 2
    return helper()
"#,
    )]);
    let first = function(&nodes, "first", "nested");
    let second = function(&nodes, "second", "nested");
    let first_helper = function(&nodes, "helper", "first");
    let second_helper = function(&nodes, "helper", "second");
    assert_ne!(
        first_helper.id, second_helper.id,
        "nested definitions collapsed"
    );
    assert_ne!(first_helper.qualified_name, second_helper.qualified_name);
    assert!(
        calls(&edges, first, first_helper),
        "first lost its lexical helper"
    );
    assert!(
        calls(&edges, second, second_helper),
        "second lost its lexical helper"
    );
    assert!(
        !calls(&edges, first, second_helper),
        "first called sibling closure"
    );
    assert!(
        !calls(&edges, second, first_helper),
        "second called sibling closure"
    );
}

#[test]
fn docstrings_comments_and_literal_text_cannot_create_graph_facts() {
    let (nodes, edges) = graph(&[(
        "documentation.py",
        r#"def helper():
    return 1

def document():
    """Example text: helper(); def phantom(): pass; class Ghost: pass."""
    # helper()
    return "helper()"

def actual():
    return helper()
"#,
    )]);
    let helper = function(&nodes, "helper", "documentation");
    let document = function(&nodes, "document", "documentation");
    let actual = function(&nodes, "actual", "documentation");
    assert!(
        !calls(&edges, document, helper),
        "documentation emitted executable calls"
    );
    assert!(
        calls(&edges, actual, helper),
        "positive control lost real call"
    );
    assert!(
        !nodes
            .iter()
            .any(|node| matches!(node.name.as_str(), "phantom" | "Ghost")),
        "literal text emitted a declaration"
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
fn comprehension_first_iterable_uses_outer_binding_and_keeps_known_body_calls() {
    let source = r#"def audit():
    return 1

def helper():
    return [lambda: 1]

def run():
    return [audit() + helper() for helper in helper() if audit()]
"#;
    let built = graph_with_facts(&[("comprehension_order.py", source)]);
    let nodes = &built.nodes;
    let run = function(nodes, "run", "comprehension_order");
    let helper = function(nodes, "helper", "comprehension_order");
    let audit = function(nodes, "audit", "comprehension_order");
    let actual: std::collections::BTreeSet<_> = built
        .edges
        .iter()
        .filter(|e| e.edge_type == EdgeType::Calls && e.from == run.id)
        .map(|e| e.to)
        .collect();
    assert_eq!(
        actual,
        std::collections::BTreeSet::from([helper.id, audit.id])
    );
    prove_site(
        &built,
        "comprehension_order.py",
        source,
        ("in helper() if", "helper()", false),
        (run, &[helper]),
    );
    prove_site(
        &built,
        "comprehension_order.py",
        source,
        ("+ helper() for", "helper()", true),
        (run, &[]),
    );
    prove_site(
        &built,
        "comprehension_order.py",
        source,
        ("[audit() +", "audit()", false),
        (run, &[audit]),
    );
    prove_site(
        &built,
        "comprehension_order.py",
        source,
        ("if audit()]", "audit()", false),
        (run, &[audit]),
    );
}

// A binding is the source-written specifier/clause, not the statement's module
// import or a graph-created external callable.
fn import_binding<'a>(nodes: &'a [Node], file: &str, source: &str, clause: &str) -> &'a Node {
    assert_eq!(source.matches(clause).count(), 1);
    let start = source.find(clause).unwrap() as u32;
    let end = start + clause.len() as u32;
    let bindings: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Import
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node
                    .start_byte
                    .is_some_and(|node_start| node_start <= start)
                && node.end_byte.is_some_and(|node_end| end <= node_end)
                && node
                    .start_byte
                    .zip(node.end_byte)
                    .and_then(|(a, b)| source.get(a as usize..b as usize))
                    .is_some_and(|span| {
                        let span = span.trim_start();
                        !span.starts_with("import ")
                            && !span.starts_with("from ")
                            && !span.starts_with("use ")
                    })
        })
        .collect();
    assert_eq!(
        bindings.len(),
        1,
        "expected source-written import binding {file}:{clause}: {nodes:#?}"
    );
    bindings[0]
}

fn import_usage_at(
    built: &AcceptanceGraph,
    file: &str,
    source: &str,
    invocation: &str,
    caller: &Node,
    binding: &Node,
) {
    assert_eq!(source.matches(invocation).count(), 1);
    let site = source.find(invocation).unwrap();
    let facts = call_facts_at(built, file, site);
    assert_eq!(facts.len(), 1, "missing native alias call: {facts:#?}");
    assert!(
        !facts[0].indirect_call,
        "named import became an unknown value call"
    );
    assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
    let (_, edges) = graph_from_call_sites(built, file, &[site]);
    assert!(
        edges.iter().any(|edge| edge.edge_type == EdgeType::Uses
            && edge.from == caller.id
            && edge.to == binding.id),
        "caller must use the actual import binding: {edges:#?}"
    );
    assert!(
        !edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls && edge.to == binding.id),
        "Import is not a callable declaration"
    );
}

// The vendor module/declaration is deliberately outside this graph. Import
// syntax is valid; no claim is made that the absent dependency can execute.
fn missing_import_fixture() -> (AcceptanceGraph, &'static str) {
    let source = r#"from vendor import convert as selected

def run():
    return selected()
"#;
    (
        graph_with_facts(&[
            ("missing_consumer.py", source),
            (
                "missing_decoys.py",
                r#"def convert():
    return 1
def selected():
    return 2
"#,
            ),
        ]),
        source,
    )
}

#[test]
fn missing_import_alias_usage_links_its_source_binding_without_decoy_capture() {
    let (built, source) = missing_import_fixture();
    let file = "missing_consumer.py";
    let binding = import_binding(&built.nodes, file, source, r#"convert as selected"#);
    let caller = function(&built.nodes, "run", "missing_consumer");
    let (_, edges) = graph_from_call_sites(&built, file, &[source.find("selected()").unwrap()]);
    let decoys: std::collections::BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with("missing_decoys.py"))
        })
        .map(|node| node.id)
        .collect();
    assert_eq!(
        decoys.len(),
        2,
        "both original-name and alias-name declaration decoys must exist"
    );
    assert!(
        !edges.iter().any(|edge| edge.edge_type == EdgeType::Calls
            && edge.from == caller.id
            && decoys.contains(&edge.to)),
        "unavailable import captured an unrelated declaration: {edges:#?}"
    );
    import_usage_at(&built, file, source, "selected()", caller, binding);
}

#[test]
fn missing_import_binding_is_searchable_by_alias_and_qualified_original() {
    let (built, source) = missing_import_fixture();
    let binding = import_binding(
        &built.nodes,
        "missing_consumer.py",
        source,
        r#"convert as selected"#,
    );
    assert_import_binding_search(
        &built.nodes,
        &built.edges,
        binding,
        "selected",
        r#"vendor.convert"#,
    );
}

#[test]
fn parameter_shadowing_blocks_import_usage_only_in_its_function() {
    let file = "alias_shadow.py";
    let source = r#"from vendor import convert as selected

def shadowed(selected):
    return selected(1)

def restored():
    return selected(2)
"#;
    let built = graph_with_facts(&[(file, source)]);
    let binding = import_binding(&built.nodes, file, source, "convert as selected");
    let shadowed = function(&built.nodes, "shadowed", "alias_shadow");
    let site = source.find("selected(1)").unwrap();
    let facts = call_facts_at(&built, file, site);
    assert_eq!(facts.len(), 1, "retain the shadowed callback source call");
    assert!(facts[0].indirect_call);
    assert_eq!(facts[0].from, shadowed.qualified_name.as_deref().unwrap());
    let (_, edges) = graph_from_call_sites(&built, file, &[site]);
    assert!(
        !edges.iter().any(|edge| edge.from == shadowed.id
            && edge.to == binding.id
            && matches!(edge.edge_type, EdgeType::Uses | EdgeType::Calls)),
        "parameter callback must not use the hidden import: {edges:#?}"
    );
    import_usage_at(
        &built,
        file,
        source,
        "selected(2)",
        function(&built.nodes, "restored", "alias_shadow"),
        binding,
    );
}

mod receiver_binding_contract {
    use super::*;
    use std::collections::BTreeSet;

    fn inventory(built: &AcceptanceGraph, expected: &[&Node], classes: &[&str]) {
        let actual: BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.id)
            .collect();
        assert_eq!(
            actual,
            expected.iter().map(|node| node.id).collect(),
            "retain exactly the source callable declarations; no external/phantom callee"
        );
        let actual_classes: BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Class)
            .map(|node| node.name.as_str())
            .collect();
        assert_eq!(actual_classes, classes.iter().copied().collect());
    }

    fn targets(edges: &[Edge], caller: &Node, expected: &[&Node]) {
        let actual: BTreeSet<_> = edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
            .map(|edge| edge.to)
            .collect();
        assert_eq!(
            actual,
            expected.iter().map(|node| node.id).collect(),
            "receiver binding must have exactly the source-supported targets"
        );
    }

    fn site(
        built: &AcceptanceGraph,
        file: &str,
        source: &str,
        invocation: &str,
        caller: &Node,
        expected: &[&Node],
    ) {
        assert_eq!(source.matches(invocation).count(), 1);
        let at = source.find(invocation).unwrap();
        let facts = call_facts_at(built, file, at);
        assert_eq!(
            facts.len(),
            1,
            "retain the native receiver/free-call evidence: {facts:#?}"
        );
        assert_eq!(facts[0].from, caller.qualified_name.as_deref().unwrap());
        assert_eq!(
            facts[0].to.rsplit('.').next(),
            Some("convert"),
            "retain the written selector, allowing a canonical qualified target"
        );
        let (nodes, edges) = graph_from_call_sites(built, file, &[at]);
        let original: BTreeSet<_> = built.nodes.iter().map(|node| node.id).collect();
        assert_eq!(
            nodes.iter().map(|node| node.id).collect::<BTreeSet<_>>(),
            original,
            "selecting call evidence must preserve the declaration inventory"
        );
        targets(&edges, caller, expected);
    }

    #[test]
    fn unknown_receiver_does_not_capture_same_file_free_function() {
        let source = "def convert(value):\n    return value\n\ndef run(value):\n    return value.convert(1)\n";
        let built = graph_with_facts(&[("receiver_same.py", source)]);
        let run = function(&built.nodes, "run", "receiver_same");
        let decoy = function(&built.nodes, "convert", "receiver_same");
        inventory(&built, &[run, decoy], &[]);
        site(
            &built,
            "receiver_same.py",
            source,
            "value.convert(1)",
            run,
            &[],
        );
        targets(&built.edges, run, &[]);
    }

    #[test]
    fn unknown_receiver_does_not_capture_other_module_free_function() {
        let source = "def run(value):\n    return value.convert(1)\n";
        let built = graph_with_facts(&[
            ("receiver_cross.py", source),
            ("unrelated.py", "def convert(value):\n    return value\n"),
        ]);
        let run = function(&built.nodes, "run", "receiver_cross");
        let decoy = function(&built.nodes, "convert", "unrelated");
        inventory(&built, &[run, decoy], &[]);
        site(
            &built,
            "receiver_cross.py",
            source,
            "value.convert(1)",
            run,
            &[],
        );
        targets(&built.edges, run, &[]);
    }

    #[test]
    fn unknown_receiver_does_not_capture_foreign_callable() {
        let source = "def run(value):\n    return value.convert(1)\n";
        let built = graph_with_facts(&[
            ("receiver_foreign.py", source),
            ("foreign.c", "int convert(int value) { return value; }\n"),
        ]);
        let run = function(&built.nodes, "run", "receiver_foreign");
        let decoys: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Function
                    && node.name.as_str() == "convert"
                    && node
                        .file_path
                        .as_deref()
                        .is_some_and(|path| path.ends_with("foreign.c"))
            })
            .collect();
        assert_eq!(decoys.len(), 1, "retain the genuine foreign declaration");
        inventory(&built, &[run, decoys[0]], &[]);
        site(
            &built,
            "receiver_foreign.py",
            source,
            "value.convert(1)",
            run,
            &[],
        );
        targets(&built.edges, run, &[]);
    }

    #[test]
    fn dynamic_parameter_does_not_infer_the_only_matching_class() {
        // An unannotated value can come from any external class. One method
        // with this spelling in the repository supplies no receiver proof.
        let source = "class Unrelated:\n    def convert(self, value):\n        return value\n\ndef run(value):\n    return value.convert(1)\n";
        let built = graph_with_facts(&[("receiver_dynamic.py", source)]);
        let run = function(&built.nodes, "run", "receiver_dynamic");
        let decoy = function(&built.nodes, "convert", "Unrelated");
        inventory(&built, &[run, decoy], &["Unrelated"]);
        site(
            &built,
            "receiver_dynamic.py",
            source,
            "value.convert(1)",
            run,
            &[],
        );
        targets(&built.edges, run, &[]);
    }

    #[test]
    fn self_receiver_and_bare_free_call_keep_distinct_exact_targets() {
        let source = "def convert(value):\n    return value\n\nclass Converter:\n    def convert(self, value):\n        return value\n\n    def run(self):\n        result = self.convert(1)\n        return convert(result)\n";
        let built = graph_with_facts(&[("receiver_self.py", source)]);
        let run = function(&built.nodes, "run", "Converter");
        let method = function(&built.nodes, "convert", "Converter");
        let free: Vec<_> = built
            .nodes
            .iter()
            .filter(|node| {
                node.node_type == NodeType::Function
                    && node.name.as_str() == "convert"
                    && node.id != method.id
            })
            .collect();
        assert_eq!(free.len(), 1);
        inventory(&built, &[run, method, free[0]], &["Converter"]);
        site(
            &built,
            "receiver_self.py",
            source,
            "self.convert(1)",
            run,
            &[method],
        );
        site(
            &built,
            "receiver_self.py",
            source,
            "convert(result)",
            run,
            &[free[0]],
        );
        targets(&built.edges, run, &[method, free[0]]);
    }

    #[test]
    fn constructed_field_receiver_keeps_only_its_concrete_method() {
        let source = "class Converter:\n    def convert(self, value):\n        return value\n\nclass Unrelated:\n    def convert(self, value):\n        return value\n\nclass Holder:\n    def __init__(self):\n        self.value = Converter()\n\n    def run(self):\n        return self.value.convert(1)\n";
        let built = graph_with_facts(&[("receiver_field.py", source)]);
        let run = function(&built.nodes, "run", "Holder");
        let init = function(&built.nodes, "__init__", "Holder");
        let method = function(&built.nodes, "convert", "Converter");
        let decoy = function(&built.nodes, "convert", "Unrelated");
        inventory(
            &built,
            &[run, init, method, decoy],
            &["Converter", "Unrelated", "Holder"],
        );
        site(
            &built,
            "receiver_field.py",
            source,
            "self.value.convert(1)",
            run,
            &[method],
        );
        targets(&built.edges, run, &[method]);
    }
}
