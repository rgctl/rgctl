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

mod receiver_binding_contract {
    use super::*;

    fn inventory(built: &AcceptanceGraph, declarations: &[&Node]) {
        let actual: BTreeSet<_> = built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.id)
            .collect();
        let expected: BTreeSet<_> = declarations.iter().map(|node| node.id).collect();
        assert_eq!(expected.len(), declarations.len(), "declarations collapsed");
        assert_eq!(actual, expected, "only source callable declarations exist");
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
        let start = source.find(invocation).unwrap();
        let facts = call_facts_for_span(built, file, start, start + invocation.len());
        assert_eq!(
            facts.len(),
            1,
            "preserve native call {invocation}: {facts:#?}"
        );
        assert_eq!(
            facts[0].from,
            caller.qualified_name.as_deref().unwrap_or(&caller.name),
            "preserve the source caller"
        );
        let (nodes, edges) = graph_from_call_sites(built, file, &[start]);
        exact_calls(&nodes, &edges, caller, expected);
    }

    #[test]
    fn std_slice_receiver_does_not_call_same_file_free_function() {
        let file = "src/lib.rs";
        let source = "fn contains(value: &i32) -> bool { *value == 7 }\nfn run(items: &[i32]) -> bool { items.contains(&7) }\n";
        let built = graph_with_facts(&[(file, source)]);
        let caller = function(&built.nodes, file, "run");
        let decoy = function(&built.nodes, file, "contains");
        inventory(&built, &[caller, decoy]);
        site(&built, file, source, "items.contains(&7)", caller, &[]);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn std_slice_receiver_does_not_call_cross_file_free_function() {
        let file = "src/lib.rs";
        let source = "mod decoy;\nfn run(items: &[i32]) -> bool { items.contains(&7) }\n";
        let built = graph_with_facts(&[
            (file, source),
            (
                "src/decoy.rs",
                "pub fn contains(value: &i32) -> bool { *value == 7 }\n",
            ),
        ]);
        let caller = function(&built.nodes, file, "run");
        let decoy = function(&built.nodes, "src/decoy.rs", "contains");
        inventory(&built, &[caller, decoy]);
        site(&built, file, source, "items.contains(&7)", caller, &[]);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn std_slice_receiver_does_not_call_foreign_language_function() {
        let file = "src/lib.rs";
        let source = "fn run(items: &[i32]) -> bool { items.contains(&7) }\n";
        let built = graph_with_facts(&[
            (file, source),
            (
                "native/decoy.c",
                "int contains(int value) { return value == 7; }\n",
            ),
        ]);
        let caller = function(&built.nodes, file, "run");
        let decoy = function(&built.nodes, "native/decoy.c", "contains");
        inventory(&built, &[caller, decoy]);
        site(&built, file, source, "items.contains(&7)", caller, &[]);
        exact_calls(&built.nodes, &built.edges, caller, &[]);
    }

    #[test]
    fn concrete_dot_call_selects_its_receiver_method() {
        let file = "src/lib.rs";
        let source = r#"
struct Worker;
struct Other;
impl Worker { fn finish(&self) {} }
impl Other { fn finish(&self) {} }
fn run(worker: &Worker) { worker.finish(); }
"#;
        let built = graph_with_facts(&[(file, source)]);
        let method = inheritance_declaration(
            &built.nodes,
            file,
            source,
            "impl Worker { fn finish(&self) {} }",
            "fn finish",
        );
        let decoy = inheritance_declaration(
            &built.nodes,
            file,
            source,
            "impl Other { fn finish(&self) {} }",
            "fn finish",
        );
        let caller = function(&built.nodes, file, "run");
        inventory(&built, &[method, decoy, caller]);
        site(&built, file, source, "worker.finish()", caller, &[method]);
        exact_calls(&built.nodes, &built.edges, caller, &[method]);
    }

    #[test]
    fn ordinary_generic_dot_call_keeps_only_trait_declaration_contract() {
        let file = "src/lib.rs";
        let source = r#"
trait Finish { fn finish(&self); }
struct Worker;
struct Other;
impl Finish for Worker { fn finish(&self) {} }
impl Finish for Other { fn finish(&self) {} }
fn finish() {}
fn generic<T: Finish>(value: &T) { value.finish(); }
"#;
        let built = graph_with_facts(&[(file, source)]);
        let declaration = inheritance_declaration(
            &built.nodes,
            file,
            source,
            "trait Finish { fn finish(&self); }",
            "fn finish",
        );
        let worker = inheritance_declaration(
            &built.nodes,
            file,
            source,
            "impl Finish for Worker { fn finish(&self) {} }",
            "fn finish",
        );
        let other = inheritance_declaration(
            &built.nodes,
            file,
            source,
            "impl Finish for Other { fn finish(&self) {} }",
            "fn finish",
        );
        let decoy =
            inheritance_declaration(&built.nodes, file, source, "fn finish() {}", "fn finish");
        let caller = function(&built.nodes, file, "generic");
        inventory(&built, &[declaration, worker, other, decoy, caller]);
        site(
            &built,
            file,
            source,
            "value.finish()",
            caller,
            &[declaration],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[declaration]);
    }

    #[test]
    fn genuine_free_and_explicit_module_calls_keep_exact_targets() {
        let file = "src/lib.rs";
        let source = r#"
mod decoy;
fn contains(_: i32) -> bool { true }
fn run() { contains(7); decoy::contains(8); }
"#;
        let built = graph_with_facts(&[
            (file, source),
            (
                "src/decoy.rs",
                "pub fn contains(_: i32) -> bool { false }\n",
            ),
        ]);
        let caller = function(&built.nodes, file, "run");
        let local = function(&built.nodes, file, "contains");
        let qualified = function(&built.nodes, "src/decoy.rs", "contains");
        inventory(&built, &[caller, local, qualified]);
        site(&built, file, source, "contains(7)", caller, &[local]);
        site(
            &built,
            file,
            source,
            "decoy::contains(8)",
            caller,
            &[qualified],
        );
        exact_calls(&built.nodes, &built.edges, caller, &[local, qualified]);
    }

    fn snapshot_receiver_contract(threads: usize, qualified: bool) {
        const WORKERS: usize = 8;
        const CALLS_PER_WORKER: usize = 140;
        let repository = tempfile::tempdir().unwrap();
        let artifacts = tempfile::tempdir().unwrap();
        let root = repository.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        let mut library = String::from("pub mod decoy;\n");
        let decoy_source = if qualified {
            "pub fn contains(_: i32) -> bool { false }\n"
        } else {
            "pub fn contains(value: &i32) -> bool { *value == 7 }\n"
        };
        let mut sources = vec![(String::from("src/decoy.rs"), String::from(decoy_source))];
        let invocation = if qualified {
            "crate::decoy::contains(7)"
        } else {
            "items.contains(&7)"
        };
        for worker in 0..WORKERS {
            library.push_str(&format!("pub mod worker_{worker};\n"));
            let mut source = format!("pub fn run_{worker}(items: &[i32]) {{\n");
            for _ in 0..CALLS_PER_WORKER {
                source.push_str(invocation);
                source.push_str(";\n");
            }
            source.push_str("}\n");
            sources.push((format!("src/worker_{worker}.rs"), source));
        }
        sources.push((String::from("src/lib.rs"), library));

        // Count original native call occurrences, not deduplicated graph edges.
        // 1,120 calls alone exceed the production parallel pass-2 threshold.
        let extractor = Extractor::new(Arc::clone(acceptance_registry())).with_repo_root(root);
        let mut native_call_count = 0;
        for (file, source) in &sources {
            let path = root.join(file);
            std::fs::write(&path, source).unwrap();
            let extraction = extractor
                .extract_file_with_source(&path, source.as_bytes().to_vec())
                .expect("extract original Rust snapshot fixture");
            let calls: Vec<_> = extraction
                .relations
                .iter()
                .filter(|relation| relation.relation_type == rgctl_plugin_api::RelationType::Calls)
                .collect();
            if file.starts_with("src/worker_") {
                assert_eq!(calls.len(), CALLS_PER_WORKER, "native calls in {file}");
                let owner = extraction
                    .symbols
                    .iter()
                    .find(|symbol| symbol.name.starts_with("run_"))
                    .expect("native worker declaration");
                for relation in &calls {
                    let (start, end) = native_call_span(&extraction, relation)
                        .expect("native invocation source span");
                    assert_eq!(&source[start..end], invocation);
                    assert_eq!(
                        relation.from,
                        owner.qualified_name.as_deref().unwrap_or(&owner.name),
                        "native invocation belongs to its worker"
                    );
                }
            } else {
                assert!(calls.is_empty(), "only workers contain calls");
            }
            native_call_count += calls.len();
        }
        assert_eq!(native_call_count, WORKERS * CALLS_PER_WORKER);
        assert!(native_call_count > 1024);

        let snapshot_path = artifacts.path().join(rgctl_graph::SNAPSHOT_FILE);
        let pipeline = rgctl_pipeline::ProcessingPipeline::with_config(
            Arc::clone(acceptance_registry()),
            rgctl_pipeline::PipelineConfig {
                show_progress: false,
                thread_count: Some(threads),
                facts_cache: false,
                ..rgctl_pipeline::PipelineConfig::default()
            },
        );
        let (stats, _) = pipeline
            .process_repository_to_snapshot(root, &snapshot_path, Some(artifacts.path()))
            .expect("production Rust receiver snapshot");
        assert_eq!(stats.files_discovered, WORKERS + 2);
        assert_eq!(stats.files_processed, WORKERS + 2);
        assert_eq!(stats.files_failed, 0);
        let snapshot = rgctl_graph::SnapshotNodeStore::open(&snapshot_path).unwrap();
        let mut declarations = Vec::new();
        snapshot
            .for_each_node_of_type(NodeType::Function, |node| declarations.push(node.clone()))
            .unwrap();
        let decoy = function(&declarations, "src/decoy.rs", "contains");
        let callers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                function(
                    &declarations,
                    &format!("src/worker_{worker}.rs"),
                    &format!("run_{worker}"),
                )
            })
            .collect();
        let expected_inventory: BTreeSet<_> = callers
            .iter()
            .map(|caller| caller.id)
            .chain(std::iter::once(decoy.id))
            .collect();
        assert_eq!(expected_inventory.len(), WORKERS + 1);
        assert_eq!(declarations.len(), WORKERS + 1, "no phantom callees");
        assert_eq!(
            declarations
                .iter()
                .map(|node| node.id)
                .collect::<BTreeSet<_>>(),
            expected_inventory,
            "snapshot retains exactly the source function declarations"
        );

        let mut actual_calls = BTreeSet::new();
        snapshot
            .for_each_edge(|from, to, kind| {
                if kind == EdgeType::Calls {
                    actual_calls.insert((from, to));
                }
                Ok(())
            })
            .unwrap();
        let expected_calls: BTreeSet<_> = if qualified {
            callers.iter().map(|caller| (caller.id, decoy.id)).collect()
        } else {
            BTreeSet::new()
        };
        assert_eq!(
            actual_calls, expected_calls,
            "exact snapshot Calls for {threads} threads and qualified={qualified}"
        );
    }

    #[test]
    fn snapshot_single_thread_unknown_slice_does_not_call_cross_file_decoy() {
        snapshot_receiver_contract(1, false);
    }

    #[test]
    fn snapshot_four_threads_unknown_slice_does_not_call_cross_file_decoy() {
        snapshot_receiver_contract(4, false);
    }

    #[test]
    fn snapshot_single_thread_qualified_calls_retain_cross_file_target() {
        snapshot_receiver_contract(1, true);
    }

    #[test]
    fn snapshot_four_threads_qualified_calls_retain_cross_file_target() {
        snapshot_receiver_contract(4, true);
    }
}

mod extern_use_site_contract {
    use super::*;
    use std::{collections::BTreeMap, path::Path};

    const SOURCE: &str = r#"#[cfg(feature = "extern-mode")]
extern crate core;
#[cfg(not(feature = "extern-mode"))]
use core;
pub fn width() -> usize { core::mem::size_of::<u8>() }
"#;

    fn spans(source: &str) -> BTreeMap<&'static str, (u32, u32, u32, u32)> {
        let external = source.find("extern crate core;").unwrap() as u32;
        let used = source.find("use core;").unwrap() as u32 + 4;
        BTreeMap::from([
            (
                "extern",
                (external, external + 18, external + 13, external + 17),
            ),
            ("use", (used, used + 4, used, used + 4)),
        ])
    }

    fn native_sites(built: &AcceptanceGraph, source: &str) {
        let imports: Vec<_> = built
            .extractions
            .iter()
            .flat_map(|file| &file.symbols)
            .filter(|symbol| symbol.symbol_type == rgctl_plugin_api::SymbolType::Import)
            .collect();
        assert_eq!(
            imports.len(),
            2,
            "both written import sites remain native facts"
        );
        for (role, (start, end, name_start, name_end)) in spans(source) {
            let selected: Vec<_> = imports
                .iter()
                .filter(|symbol| symbol.start_byte == Some(start))
                .collect();
            assert_eq!(selected.len(), 1, "one native {role} source site");
            let symbol = selected[0];
            assert_eq!(symbol.end_byte, Some(end));
            assert_eq!(
                symbol.location.start_line,
                source[..start as usize]
                    .bytes()
                    .filter(|byte| *byte == b'\n')
                    .count()
                    + 1
            );
            assert_eq!(symbol.location.end_line, symbol.location.start_line);
            assert_eq!(symbol.name, "core");
            assert_eq!(symbol.qualified_name.as_deref(), Some("core"));
            assert_eq!(
                symbol.start_byte.unwrap()
                    + u32::from(symbol.name_rel_offset.expect("native identifier span")),
                name_start
            );
            assert_eq!(name_start + symbol.name.len() as u32, name_end);
            if role == "use" {
                let binding = symbol.import_binding.as_ref().expect("written use binding");
                assert_eq!(binding.local.as_ref(), "core");
                assert_eq!(binding.target.as_ref(), "core");
                assert!(binding.scope.is_none(), "root source owner");
                assert!(binding.scope_owner.is_none(), "root source owner");
                let index = rgctl_plugin_api::ImportCallIndex::new(&built.extractions[0].symbols);
                let call = index
                    .select(
                        "core",
                        Some("mem::size_of"),
                        source.find("core::mem").unwrap() as u32,
                    )
                    .expect("use binding is independently selectable");
                assert_eq!(call.binding_start, start);
            }
        }
    }

    fn materialized_sites(nodes: &[Node], source: &str) -> BTreeMap<&'static str, uuid::Uuid> {
        let imports: Vec<_> = nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Import)
            .collect();
        assert_eq!(imports.len(), 2, "two actual written import declarations");
        let mut ids = BTreeMap::new();
        for (role, (start, end, name_start, name_end)) in spans(source) {
            let selected: Vec<_> = imports
                .iter()
                .filter(|node| node.start_byte == Some(start))
                .collect();
            assert_eq!(selected.len(), 1, "one materialized {role} source site");
            let node = selected[0];
            assert_eq!(node.end_byte, Some(end));
            let line = source[..start as usize]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                + 1;
            assert_eq!(node.start_line, Some(line));
            assert_eq!(node.end_line, Some(line));
            assert_eq!(node.name_byte_span(), Some((name_start, name_end)));
            assert_eq!(node.name, "core");
            assert_eq!(node.qualified_name.as_deref(), Some("core"));
            ids.insert(role, node.id);
        }
        assert_ne!(
            ids["extern"], ids["use"],
            "distinct syntax declarations must not share UUID"
        );
        ids
    }

    fn memory_at(
        root: &Path,
        source: &str,
        cache: Option<Arc<rgctl_extraction::FactsCache>>,
    ) -> AcceptanceGraph {
        let mut extractor = Extractor::new(Arc::clone(acceptance_registry())).with_repo_root(root);
        if let Some(cache) = cache {
            extractor = extractor.with_facts_cache(cache);
        }
        let extraction = extractor
            .extract_file_with_source(&root.join("src/lib.rs"), source.as_bytes().to_vec())
            .unwrap();
        let mut builder = GraphBuilder::new();
        builder.set_materialize_fields(true);
        extractor
            .populate_graph(std::slice::from_ref(&extraction), &mut builder)
            .unwrap();
        let (nodes, edges) = builder.into_graph();
        AcceptanceGraph {
            nodes,
            edges,
            extractions: vec![extraction],
        }
    }

    #[test]
    fn conditional_extern_and_use_preserve_distinct_source_sites_in_memory() {
        let built = graph_with_facts(&[("src/lib.rs", SOURCE)]);
        native_sites(&built, SOURCE);
        materialized_sites(&built.nodes, SOURCE);
    }

    #[test]
    fn import_site_ids_survive_whitespace_and_unrelated_body_edits() {
        let baseline = graph_with_facts(&[("src/lib.rs", SOURCE)]);
        native_sites(&baseline, SOURCE);
        let ids = materialized_sites(&baseline.nodes, SOURCE);
        for edited in [
            format!("// unrelated leading comment\n\n{SOURCE}"),
            SOURCE.replace(
                "core::mem::size_of::<u8>()",
                "{ let unrelated = 1usize; unrelated + core::mem::size_of::<u8>() }",
            ),
        ] {
            let built = graph_with_facts(&[("src/lib.rs", &edited)]);
            native_sites(&built, &edited);
            assert_eq!(materialized_sites(&built.nodes, &edited), ids);
        }
    }

    #[test]
    fn import_source_sites_match_memory_spill_and_real_warm_facts_cache() {
        let repository = tempfile::tempdir().unwrap();
        let root = repository.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".rgctl")).unwrap();
        std::fs::write(root.join("src/lib.rs"), SOURCE).unwrap();
        let memory = memory_at(root, SOURCE, None);
        native_sites(&memory, SOURCE);
        let expected = materialized_sites(&memory.nodes, SOURCE);
        let snapshot_path = root.join(".rgctl").join(rgctl_graph::SNAPSHOT_FILE);
        // First run has no facts cache; second populates it; third reloads it.
        for facts_cache in [false, true, true] {
            let pipeline = rgctl_pipeline::ProcessingPipeline::with_config(
                Arc::clone(acceptance_registry()),
                rgctl_pipeline::PipelineConfig {
                    facts_cache,
                    thread_count: Some(1),
                    show_progress: false,
                    ..Default::default()
                },
            );
            pipeline
                .process_repository_to_snapshot(root, &snapshot_path, None)
                .unwrap();
            let store = rgctl_graph::SnapshotNodeStore::open(&snapshot_path).unwrap();
            let mut nodes = Vec::new();
            store
                .for_each_node_of_type(NodeType::Import, |node| nodes.push(node.clone()))
                .unwrap();
            assert_eq!(materialized_sites(&nodes, SOURCE), expected);
        }
        // Prove a real persisted cache hit separately using its public counters.
        let cache = Arc::new(rgctl_extraction::FactsCache::load(root));
        assert_eq!(cache.len(), 1);
        let cached_memory = memory_at(root, SOURCE, Some(Arc::clone(&cache)));
        assert_eq!(cache.hit_count(), 1);
        assert_eq!(cache.miss_count(), 0);
        native_sites(&cached_memory, SOURCE);
        assert_eq!(materialized_sites(&cached_memory.nodes, SOURCE), expected);
    }
}
