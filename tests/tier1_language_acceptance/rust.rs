//! Rust gaps beyond extraction-depth, MRO, and generic module-name smoke tests.
//! These expectations deliberately stay red when native resolution is incomplete.
use super::*;
use std::collections::BTreeSet;

fn function<'a>(nodes: &'a [Node], file: &str, name: &str) -> &'a Node {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == name
                && node.file_path.as_deref().is_some_and(|p| p.ends_with(file))
        })
        .collect();
    assert_eq!(matches.len(), 1, "expected one {file}:{name}: {matches:?}");
    matches[0]
}

fn exact_calls(nodes: &[Node], edges: &[Edge], caller: &Node, expected: &[&Node]) {
    let actual: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: std::collections::BTreeSet<_> = expected.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "wrong callees for {:?}; nodes={nodes:#?}, edges={edges:#?}",
        caller.qualified_name
    );
}

#[test]
fn grouped_use_alias_selects_the_right_out_of_line_module() {
    let source = "mod first; mod second; use crate::{first::finish as selected, second::finish as other}; pub fn run() { selected(); } pub fn run_other() { other(); } pub fn shadowed(selected: fn()) { selected(); }";
    let built = graph_with_facts(&[
        ("src/lib.rs", source),
        ("src/first.rs", "pub fn finish() {}"),
        ("src/second.rs", "pub fn finish() {}"),
    ]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let site = source.find("selected()").unwrap();
    let facts = call_facts_at(&built, "src/lib.rs", site);
    assert_eq!(
        facts.len(),
        1,
        "missing or duplicated use-alias call: {facts:#?}"
    );
    assert!(
        !facts[0].indirect_call,
        "a named use binding is not an unknown callback"
    );
    let first = function(nodes, "src/first.rs", "finish");
    let second = function(nodes, "src/second.rs", "finish");
    assert_ne!(first.id, second.id, "sibling module functions collapsed");
    exact_calls(nodes, edges, function(nodes, "src/lib.rs", "run"), &[first]);
    let (site_nodes, site_edges) = graph_from_call_sites(&built, "src/lib.rs", &[site]);
    exact_calls(
        &site_nodes,
        &site_edges,
        function(nodes, "src/lib.rs", "run"),
        &[first],
    );

    exact_calls(
        nodes,
        edges,
        function(nodes, "src/lib.rs", "run_other"),
        &[second],
    );
    exact_calls(nodes, edges, function(nodes, "src/lib.rs", "shadowed"), &[]);
    let other_marker = "pub fn run_other() { other(); }";
    let other_site = source.find(other_marker).unwrap() + other_marker.rfind("other()").unwrap();
    let shadow_marker = "pub fn shadowed(selected: fn()) { selected(); }";
    let shadow_site =
        source.find(shadow_marker).unwrap() + shadow_marker.rfind("selected()").unwrap();
    for (site, indirect, caller, targets) in [
        (other_site, false, "run_other", vec![second]),
        (shadow_site, true, "shadowed", vec![]),
    ] {
        let facts = call_facts_at(&built, "src/lib.rs", site);
        assert_eq!(
            facts.len(),
            1,
            "missing grouped/shadowed alias call: {facts:#?}"
        );
        assert_eq!(facts[0].indirect_call, indirect);
        let (site_nodes, site_edges) = graph_from_call_sites(&built, "src/lib.rs", &[site]);
        exact_calls(
            &site_nodes,
            &site_edges,
            function(nodes, "src/lib.rs", caller),
            &targets,
        );
    }
    let selected = source_import(nodes, "src/lib.rs", source, "first::finish as selected");
    let other = source_import(nodes, "src/lib.rs", source, "second::finish as other");
    assert_ne!(selected.id, other.id, "grouped use bindings collapsed");
    for (binding, alias, original, caller) in [
        (selected, "selected", "crate::first::finish", "run"),
        (other, "other", "crate::second::finish", "run_other"),
    ] {
        assert_import_binding_use(edges, function(nodes, "src/lib.rs", caller), binding);
        assert_import_binding_search(nodes, edges, binding, alias, original);
        assert!(
            !edges.iter().any(|e| e.edge_type == EdgeType::Uses
                && e.from == function(nodes, "src/lib.rs", "shadowed").id
                && e.to == binding.id),
            "callback parameter must not use a module import"
        );
    }
}

#[test]
fn crate_and_super_paths_do_not_bind_a_same_named_nested_function() {
    let file = "src/lib.rs";
    let source = r####"
fn finish() {}
mod nested {
    fn finish() {}
    pub fn run() { crate::finish(); super::finish(); }
}
"####;
    let graph = graph_with_facts(&[(file, source)]);
    let (nodes, edges) = (&graph.nodes, &graph.edges);
    let caller = function(nodes, "src/lib.rs", "run");
    let declarations: Vec<_> = nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "finish")
        .collect();
    assert_eq!(
        declarations.len(),
        2,
        "root and inline-module finish declarations must remain distinct: {declarations:#?}"
    );
    // The leading newline places the root declaration at line 2 and the inline
    // module declaration at line 4. Lines select declarations here, never IDs.
    let root = nodes
        .iter()
        .find(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == "finish"
                && node.start_line == Some(2)
        })
        .expect("root finish declaration");
    let nested = nodes
        .iter()
        .find(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == "finish"
                && node.start_line == Some(4)
        })
        .expect("nested finish declaration");
    assert_ne!(root.id, nested.id);
    exact_calls(nodes, edges, caller, &[root]);
    for spelling in ["crate::finish()", "super::finish()"] {
        let site = source.find(spelling).expect("explicit call source");
        let facts = call_facts_at(&graph, file, site);
        assert_eq!(
            facts.len(),
            1,
            "missing or duplicated {spelling} native call: {facts:#?}"
        );
        assert!(
            !facts[0].indirect_call,
            "explicit path became an unknown value call: {facts:#?}"
        );
        assert_eq!(
            facts[0].from,
            caller
                .qualified_name
                .as_deref()
                .unwrap_or(caller.name.as_str())
        );
        let (site_nodes, site_edges) = graph_from_call_sites(&graph, file, &[site]);
        exact_calls(&site_nodes, &site_edges, caller, &[root]);
    }
}

#[test]
fn fully_qualified_trait_calls_select_their_implementation() {
    let file = "src/lib.rs";
    let source = TRAIT_DISPATCH_SOURCE;
    let built = graph_with_facts(&[(file, source)]);
    let (left, right, inherent, other, left_declaration, right_declaration) =
        trait_inventory(&built, file, source);
    assert_eq!(left.identity_discriminator(), Some("trait:Left"));
    assert_eq!(right.identity_discriminator(), Some("trait:Right"));
    assert_eq!(
        [
            left.id,
            right.id,
            inherent.id,
            other.id,
            left_declaration.id,
            right_declaration.id
        ]
        .into_iter()
        .collect::<BTreeSet<_>>()
        .len(),
        6
    );
    for (caller, invocation, target) in [
        ("run_left", "<Worker as Left>::finish(worker)", left),
        ("run_right", "<Worker as Right>::finish(worker)", right),
        ("run_inherent", "Worker::finish(worker)", inherent),
        ("run_other", "<Other as Left>::finish(other)", other),
    ] {
        let caller = function(&built.nodes, file, caller);
        inheritance_site(&built, file, source, invocation, caller, &[target]);
        exact_calls(&built.nodes, &built.edges, caller, &[target]);
    }
}

#[test]
fn awaited_calls_and_question_mark_remain_owned_by_the_async_function() {
    let (nodes, edges) = graph(&[(
        "src/lib.rs",
        r####"
async fn fetch() -> Result<u32, ()> { Ok(1) }
fn publish(_: u32) {}
async fn run() -> Result<(), ()> {
    let value = fetch().await?;
    publish(value);
    Ok(())
}
"####,
    )]);
    // Result variants may have their own Instantiates edges; the only function
    // call targets in this self-contained source are fetch and publish.
    let run = function(&nodes, "src/lib.rs", "run");
    let local_calls: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == run.id)
        .filter_map(|edge| {
            nodes
                .iter()
                .find(|node| node.id == edge.to)
                .and_then(|node| {
                    (node.node_type == NodeType::Function
                        && node
                            .file_path
                            .as_deref()
                            .is_some_and(|p| p.ends_with("src/lib.rs")))
                    .then_some(node.id)
                })
        })
        .collect();
    assert_eq!(
        local_calls,
        std::collections::BTreeSet::from([
            function(&nodes, "src/lib.rs", "fetch").id,
            function(&nodes, "src/lib.rs", "publish").id,
        ])
    );
    exact_calls(
        &nodes,
        &edges,
        function(&nodes, "src/lib.rs", "publish"),
        &[],
    );
}

#[test]
fn discarded_macro_tokens_never_create_calls_or_function_declarations() {
    let (nodes, edges) = graph(&[(
        "src/lib.rs",
        r####"
macro_rules! discard { ($($tokens:tt)*) => {}; }
fn real() {}
fn phantom() {}
fn run() {
    discard! { phantom(); fn fabricated() {} }
    let _text = r###"fn fabricated_text() { phantom(); }"###;
    // phantom();
    real();
}
"####,
    )]);
    assert!(
        !nodes.iter().any(|node| {
            node.node_type == NodeType::Function
                && matches!(node.name.as_str(), "fabricated" | "fabricated_text")
        }),
        "unexpanded token trees and raw strings are not declarations"
    );
    let run = function(&nodes, "src/lib.rs", "run");
    let phantom = function(&nodes, "src/lib.rs", "phantom");
    assert!(
        !edges.iter().any(|edge| {
            edge.edge_type == EdgeType::Calls && edge.from == run.id && edge.to == phantom.id
        }),
        "discarded macro tokens, raw strings, and comments cannot call phantom"
    );
    assert!(edges.iter().any(|edge| {
        edge.edge_type == EdgeType::Calls
            && edge.from == run.id
            && edge.to == function(&nodes, "src/lib.rs", "real").id
    }));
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

const MISSING_USE_SOURCE: &str = r#"use unavailable::finish as selected;
fn finish() {}
pub fn run() { selected(); }
"#;

fn missing_use_graph() -> AcceptanceGraph {
    // The external crate's declaration is intentionally absent from the graph.
    graph_with_facts(&[("src/lib.rs", MISSING_USE_SOURCE)])
}

#[test]
fn missing_external_crate_keeps_import_usage_without_guessing_local_function() {
    let built = missing_use_graph();
    let nodes = &built.nodes;
    let caller = function(nodes, "src/lib.rs", "run");
    let decoy = function(nodes, "src/lib.rs", "finish");
    let site = MISSING_USE_SOURCE.find("selected()").unwrap();
    let facts = call_facts_at(&built, "src/lib.rs", site);
    assert_eq!(facts.len(), 1, "missing external use call: {facts:#?}");
    assert!(!facts[0].indirect_call);
    assert!(
        !built
            .edges
            .iter()
            .any(|e| e.edge_type == EdgeType::Calls && e.from == caller.id && e.to == decoy.id),
        "missing external crate guessed local finish"
    );
    let binding = source_import(
        nodes,
        "src/lib.rs",
        MISSING_USE_SOURCE,
        "use unavailable::finish as selected;",
    );
    assert_import_binding_use(&built.edges, caller, binding);
}

#[test]
fn missing_external_crate_binding_is_findable_by_alias_and_original_qualified_symbol() {
    let built = missing_use_graph();
    let binding = source_import(
        &built.nodes,
        "src/lib.rs",
        MISSING_USE_SOURCE,
        "use unavailable::finish as selected;",
    );
    assert_import_binding_search(
        &built.nodes,
        &built.edges,
        binding,
        "selected",
        "unavailable::finish",
    );
}

const TRAIT_DISPATCH_SOURCE: &str = r#"
trait Left { fn finish(&self); }
trait Right { fn finish(&self); }
struct Worker;
struct Other;
impl Left for Worker { fn finish(&self) {} }
impl Right for Worker { fn finish(&self) {} }
impl Worker { fn finish(&self) {} }
impl Left for Other { fn finish(&self) {} }
fn run_left(worker: &Worker) { <Worker as Left>::finish(worker); }
fn run_right(worker: &Worker) { <Worker as Right>::finish(worker); }
fn run_inherent(worker: &Worker) { Worker::finish(worker); }
fn run_other(other: &Other) { <Other as Left>::finish(other); }
"#;

fn inheritance_declaration<'a>(
    nodes: &'a [Node],
    file: &str,
    source: &str,
    marker: &str,
    declaration: &str,
) -> &'a Node {
    assert_eq!(
        source.matches(marker).count(),
        1,
        "unique declaration marker"
    );
    let at = source.find(marker).unwrap() + marker.find(declaration).unwrap();
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node.start_byte == Some(at as u32)
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "missing source declaration {marker}: {found:#?}"
    );
    assert!(
        found[0]
            .end_byte
            .is_some_and(|end| end as usize <= source.find(marker).unwrap() + marker.len())
    );
    found[0]
}

fn trait_inventory<'a>(
    built: &'a AcceptanceGraph,
    file: &str,
    source: &str,
) -> (&'a Node, &'a Node, &'a Node, &'a Node, &'a Node, &'a Node) {
    let markers = [
        "impl Left for Worker { fn finish(&self) {} }",
        "impl Right for Worker { fn finish(&self) {} }",
        "impl Worker { fn finish(&self) {} }",
        "impl Left for Other { fn finish(&self) {} }",
        "trait Left { fn finish(&self); }",
        "trait Right { fn finish(&self); }",
    ];
    let declarations: Vec<_> = markers
        .iter()
        .map(|marker| inheritance_declaration(&built.nodes, file, source, marker, "fn finish"))
        .collect();
    let inventory: BTreeSet<_> = built
        .nodes
        .iter()
        .filter(|node| node.node_type == NodeType::Function && node.name == "finish")
        .map(|node| node.id)
        .collect();
    assert_eq!(
        inventory,
        declarations.iter().map(|node| node.id).collect(),
        "all trait, inherent and other-receiver declarations must be inventoried"
    );
    assert_eq!(inventory.len(), 6, "receiver/trait declarations collapsed");
    (
        declarations[0],
        declarations[1],
        declarations[2],
        declarations[3],
        declarations[4],
        declarations[5],
    )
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
        "unique invocation marker"
    );
    let at = source.find(invocation).unwrap();
    let facts = call_facts_at(built, file, at);
    assert_eq!(
        facts.len(),
        1,
        "missing or duplicated trait call {invocation}: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller
            .qualified_name
            .as_deref()
            .unwrap_or(caller.name.as_str()),
        "wrong source caller {invocation}"
    );
    assert!(
        !facts[0].indirect_call,
        "written trait/receiver path is not an unknown callable value"
    );
    let (nodes, edges) = graph_from_call_sites(built, file, &[at]);
    exact_calls(&nodes, &edges, caller, expected);
}

#[test]
fn trait_implementation_overrides_links_are_independent_of_call_dispatch() {
    let file = "src/lib.rs";
    let built = graph_with_facts(&[(file, TRAIT_DISPATCH_SOURCE)]);
    let (left, right, inherent, other, left_declaration, right_declaration) =
        trait_inventory(&built, file, TRAIT_DISPATCH_SOURCE);
    let implementation_ids: BTreeSet<_> = [left.id, right.id, inherent.id, other.id]
        .into_iter()
        .collect();
    let actual: BTreeSet<_> = built
        .edges
        .iter()
        .filter(|edge| {
            edge.edge_type == EdgeType::Overrides && implementation_ids.contains(&edge.from)
        })
        .map(|edge| (edge.from, edge.to))
        .collect();
    let expected: BTreeSet<_> = [
        (left.id, left_declaration.id),
        (right.id, right_declaration.id),
        (other.id, left_declaration.id),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        actual, expected,
        "each trait impl links only its own trait declaration; the inherent method implements neither trait"
    );
}

#[test]
fn generic_trait_bound_calls_the_trait_declaration_without_guessing_a_concrete_impl() {
    let file = "src/lib.rs";
    let source = r#"
trait Left { fn finish(&self); }
struct Worker;
struct Other;
impl Left for Worker { fn finish(&self) {} }
impl Left for Other { fn finish(&self) {} }
fn generic<T: Left>(value: &T) { <T as Left>::finish(value); }
"#;
    let built = graph_with_facts(&[(file, source)]);
    let declaration = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "trait Left { fn finish(&self); }",
        "fn finish",
    );
    let worker = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "impl Left for Worker { fn finish(&self) {} }",
        "fn finish",
    );
    let other = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "impl Left for Other { fn finish(&self) {} }",
        "fn finish",
    );
    assert_eq!(
        [declaration.id, worker.id, other.id]
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len(),
        3
    );
    assert_eq!(
        built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "finish")
            .count(),
        3
    );
    let caller = function(&built.nodes, file, "generic");
    inheritance_site(
        &built,
        file,
        source,
        "<T as Left>::finish(value)",
        caller,
        &[declaration],
    );
    exact_calls(&built.nodes, &built.edges, caller, &[declaration]);
}

#[path = "rust_super_imports.rs"]
mod super_imports;
