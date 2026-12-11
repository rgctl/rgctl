//! Source-level contracts for the authoritative override resolver.
use rgctl_analysis::mro::{MroStrategy, apply_mro_pass};
use rgctl_extraction::{Extractor, GraphBuilder};
use rgctl_graph::{
    backend::MemoryBackend,
    schema::{Edge, EdgeType, Node, NodeType},
};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, OnceLock},
};
use uuid::Uuid;

fn graph(files: &[(&str, &str)]) -> (Vec<Node>, Vec<Edge>) {
    graph_at(files, None)
}
fn graph_at(files: &[(&str, &str)], focus: Option<(&str, usize)>) -> (Vec<Node>, Vec<Edge>) {
    static EXTRACTOR: OnceLock<Extractor> = OnceLock::new();
    let extractor = EXTRACTOR.get_or_init(|| {
        Extractor::new(Arc::new(rgctl_languages::default_registry())).with_repo_root("/repo")
    });
    let mut extractions: Vec<_> = files
        .iter()
        .map(|(file, source)| {
            extractor
                .extract_file_with_source(
                    &Path::new("/repo").join(file),
                    source.as_bytes().to_vec(),
                )
                .expect("extract valid fixture")
        })
        .collect();
    if let Some((file, start)) = focus {
        let mut sites = 0;
        for extraction in &mut extractions {
            extraction.relations.retain(|relation| {
                if relation.relation_type != rgctl_plugin_api::RelationType::Calls {
                    return true;
                }
                let native_start = extraction
                    .source
                    .split_inclusive(|byte| *byte == b'\n')
                    .take(relation.location.start_line.saturating_sub(1))
                    .map(|line| line.len())
                    .sum::<usize>()
                    + relation.location.start_column;
                let selected = relation.location.file
                    == Path::new("/repo").join(file).to_string_lossy()
                    && relation.location.start_line > 0
                    && native_start == start;
                if selected {
                    sites += 1;
                }
                selected
            });
        }
        assert_eq!(
            sites, 1,
            "the selected source invocation must have one genuine native call fact"
        );
    }
    let mut builder = GraphBuilder::new();
    extractor
        .populate_graph(&extractions, &mut builder)
        .expect("populate graph");
    builder.into_graph()
}
fn function<'a>(nodes: &'a [Node], name: &str) -> &'a Node {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function && node.qualified_name.as_deref() == Some(name)
        })
        .collect();
    assert_eq!(matches.len(), 1, "source function {name}: {matches:?}");
    matches[0]
}
fn pairs(edges: &[Edge], kind: EdgeType) -> BTreeSet<(Uuid, Uuid)> {
    edges
        .iter()
        .filter(|edge| edge.edge_type == kind)
        .map(|edge| (edge.from, edge.to))
        .collect()
}
fn callees(edges: &[Edge], caller: &Node) -> BTreeSet<Uuid> {
    edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect()
}
fn analysis_graph(nodes: &[Node], edges: &[Edge]) -> MemoryBackend {
    let mut backend = MemoryBackend::new();
    backend.insert_nodes_batch(nodes.to_vec()).expect("nodes");
    backend
        .insert_edges_batch(
            edges
                .iter()
                .filter(|edge| edge.edge_type != EdgeType::Overrides)
                .cloned()
                .collect(),
        )
        .expect("non-override edges");
    backend
}
const INTERFACE: &str = r#"
package contracts;
interface Task { String work(); }
class One implements Task { public String work() { return "one"; } }
class Two implements Task { public String work() { return "two"; } }
class Caller { String run(Task task) { return task.work(); } }
"#;

#[test]
fn interface_call_keeps_the_declaration_and_independent_implementation_contracts() {
    let (nodes, edges) = graph(&[("contracts/Task.java", INTERFACE)]);
    let contract = function(&nodes, "contracts.Task.work");
    let one = function(&nodes, "contracts.One.work");
    let two = function(&nodes, "contracts.Two.work");
    let caller = function(&nodes, "contracts.Caller.run");
    assert_eq!(
        callees(&edges, caller),
        BTreeSet::from([contract.id]),
        "unknown implementation must not remove the known declaration or add concrete calls"
    );
    assert_eq!(
        pairs(&edges, EdgeType::Overrides),
        BTreeSet::from([(one.id, contract.id), (two.id, contract.id)])
    );
}

#[test]
fn nearest_overrides_have_no_redundant_transitive_method_edges() {
    let source = r#"package chain;
class Root { int work() { return 1; } }
class Parent extends Root { @Override int work() { return 2; } }
class Child extends Parent { @Override int work() { return 3; } int run() { return super.work(); } }
"#;
    let (nodes, edges) = graph_at(
        &[("chain/Child.java", source)],
        Some((
            "chain/Child.java",
            source.find("super.work()").expect("source invocation"),
        )),
    );
    let root = function(&nodes, "chain.Root.work");
    let parent = function(&nodes, "chain.Parent.work");
    let child = function(&nodes, "chain.Child.work");
    assert_eq!(
        pairs(&edges, EdgeType::Overrides),
        BTreeSet::from([(parent.id, root.id), (child.id, parent.id)])
    );
    assert_eq!(
        callees(&edges, function(&nodes, "chain.Child.run")),
        BTreeSet::from([parent.id])
    );
}

#[test]
fn independent_interface_branches_preserve_both_nearest_contracts() {
    let source = r#"package branches;
interface Left { int work(); }
interface Right { int work(); }
interface Both extends Left, Right {}
class Worker implements Both { public int work() { return 1; } }
"#;
    let (nodes, edges) = graph(&[("branches/Worker.java", source)]);
    let worker = function(&nodes, "branches.Worker.work");
    assert_eq!(
        pairs(&edges, EdgeType::Overrides),
        BTreeSet::from([
            (worker.id, function(&nodes, "branches.Left.work").id),
            (worker.id, function(&nodes, "branches.Right.work").id),
        ]),
        "one global nearest-parent choice loses independent interface contracts"
    );
}

#[test]
fn duplicate_simple_type_names_do_not_cross_override_families() {
    let left = r#"package left;
class Base { int work() { return 1; } }
class Child extends Base { @Override int work() { return 2; } }
"#;
    let right = r#"package right;
class Base { int work() { return 3; } }
class Child extends Base { @Override int work() { return 4; } }
"#;
    for files in [
        [("left/Child.java", left), ("right/Child.java", right)],
        [("right/Child.java", right), ("left/Child.java", left)],
    ] {
        let (nodes, edges) = graph(&files);
        assert_eq!(
            pairs(&edges, EdgeType::Overrides),
            BTreeSet::from([
                (
                    function(&nodes, "left.Child.work").id,
                    function(&nodes, "left.Base.work").id
                ),
                (
                    function(&nodes, "right.Child.work").id,
                    function(&nodes, "right.Base.work").id
                ),
            ]),
            "fully qualified type identities must survive either file order"
        );
    }
}

#[test]
fn inherited_overload_specificity_is_considered_before_accepting_a_child_candidate() {
    let source = r#"package overloads;
class Base { int choose(String value) { return 1; } }
class Child extends Base {
    int choose(Object value) { return 2; }
    int run() { return choose("value"); }
}
"#;
    let (nodes, edges) = graph_at(
        &[("overloads/Child.java", source)],
        Some((
            "overloads/Child.java",
            source.find("choose(\"value\")").expect("source invocation"),
        )),
    );
    assert_eq!(
        callees(&edges, function(&nodes, "overloads.Child.run")),
        BTreeSet::from([function(&nodes, "overloads.Base.choose").id]),
        "actual callees: {:?}",
        nodes
            .iter()
            .filter(
                |node| callees(&edges, function(&nodes, "overloads.Child.run")).contains(&node.id)
            )
            .map(|node| node.qualified_name.as_deref())
            .collect::<Vec<_>>()
    );
    assert!(
        pairs(&edges, EdgeType::Overrides).is_empty(),
        "an overload does not override another signature"
    );
}

#[test]
fn analysis_adapter_preserves_calls_and_matches_extraction_overrides() {
    let (nodes, edges) = graph(&[("contracts/Task.java", INTERFACE)]);
    let expected = BTreeSet::from([
        (
            function(&nodes, "contracts.One.work").id,
            function(&nodes, "contracts.Task.work").id,
        ),
        (
            function(&nodes, "contracts.Two.work").id,
            function(&nodes, "contracts.Task.work").id,
        ),
    ]);
    let original_calls = pairs(&edges, EdgeType::Calls);
    let mut backend = analysis_graph(&nodes, &edges);
    apply_mro_pass(&mut backend, MroStrategy::ClassOverInterface).expect("legacy adapter");
    let once = backend.all_edges().expect("edges");
    assert_eq!(
        pairs(&once, EdgeType::Overrides),
        expected,
        "the analysis adapter and extraction must share override semantics"
    );
    assert_eq!(
        pairs(&once, EdgeType::Calls),
        original_calls,
        "override construction must not expand uncertain runtime calls"
    );
    apply_mro_pass(&mut backend, MroStrategy::ClassOverInterface).expect("idempotent adapter");
    let twice = backend.all_edges().expect("edges");
    assert_eq!(
        twice.len(),
        once.len(),
        "reusing the resolver must not duplicate graph edges"
    );
    assert_eq!(pairs(&twice, EdgeType::Overrides), expected);
    assert_eq!(pairs(&twice, EdgeType::Calls), original_calls);
}

#[test]
fn static_hiding_private_members_and_initializers_do_not_create_overrides() {
    let source = r#"package eligibility;
class Base {
    Base() {}
    static int shared() { return 1; }
    private int hidden() { return 2; }
}
class Child extends Base {
    Child() { super(); }
    static int shared() { return 3; }
    int hidden() { return 4; }
}
"#;
    let (nodes, edges) = graph(&[("eligibility/Child.java", source)]);
    assert!(
        pairs(&edges, EdgeType::Overrides).is_empty(),
        "static hiding, private unrelated methods and initializers are not override contracts; nodes={nodes:?}, edges={edges:?}"
    );
}

#[test]
fn covariant_return_override_keeps_one_source_identity_per_declaration() {
    let source = r#"package covariance;
class Base { Object value() { return null; } }
class Child extends Base { @Override String value() { return "value"; } }
"#;
    let (nodes, edges) = graph(&[("covariance/Child.java", source)]);
    assert_eq!(
        pairs(&edges, EdgeType::Overrides),
        BTreeSet::from([(
            function(&nodes, "covariance.Child.value").id,
            function(&nodes, "covariance.Base.value").id
        ),])
    );
}
