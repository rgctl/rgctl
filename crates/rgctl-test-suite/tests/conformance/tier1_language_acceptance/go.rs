//! Reviewed Go plugin units/depth extraction, `go_langfeatures`, Tier 1 callable
//! identity and lexical-target tests. Existing coverage checks basic receivers,
//! embedding, interface method names, generic symbol presence, and parameters.
//! New contracts check generic calls, signature-sensitive interface conformance,
//! scoped short declarations, method expressions, concurrent/deferred ownership,
//! alias collisions across packages, and direct methods hiding promoted methods.
//! Generic contracts distinguish inferred/explicit instantiation from indexed
//! callback values and retain per-invocation evidence across package decoys.
use super::*;
use std::collections::BTreeSet;

fn function<'a>(nodes: &'a [Node], name: &str, owner: Option<&str>) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node.name.as_str() == name
                && owner.is_none_or(|owner| {
                    node.qualified_name
                        .as_deref()
                        .is_some_and(|q| q.contains(owner))
                })
        })
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected unique {owner:?}.{name}: {found:?}"
    );
    found[0]
}

fn named<'a>(nodes: &'a [Node], name: &str) -> &'a Node {
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.name.as_str() == name
                && matches!(
                    node.node_type,
                    NodeType::Struct
                        | NodeType::Interface
                        | NodeType::Class
                        | NodeType::Enum
                        | NodeType::TypeAlias
                )
        })
        .collect();
    assert_eq!(found.len(), 1, "expected unique type {name}: {found:?}");
    found[0]
}

fn exact_calls(edges: &[Edge], caller: &Node, expected: &[&Node]) {
    let actual: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Calls && edge.from == caller.id)
        .map(|edge| edge.to)
        .collect();
    let expected: std::collections::BTreeSet<_> = expected.iter().map(|node| node.id).collect();
    assert_eq!(
        actual, expected,
        "wrong callees for {:?}; edges={edges:#?}",
        caller.qualified_name
    );
}

// Package imports need their module declaration and real discovery context.
// Keep this helper local: source-only contracts above use the common native helper.
fn module_graph(files: &[(&str, &str)], go_mod: &str) -> (Vec<Node>, Vec<Edge>) {
    let directory = tempfile::tempdir().expect("Go project fixture");
    let root = directory.path().join("project");
    let artifacts = root.join(".rgctl");
    std::fs::create_dir_all(&root).expect("project directory");
    std::fs::create_dir_all(&artifacts).expect("artifact directory");
    std::fs::write(root.join("go.mod"), go_mod).expect("Go module declaration");
    let registry = std::sync::Arc::new(rgctl_languages::default_registry());
    for (file, source) in files {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().expect("fixture parent")).unwrap();
        std::fs::write(&path, source).expect("Go fixture source");
        let plugin = registry.get_plugin_for_file(&path).expect("Go plugin");
        let grammar = plugin.grammar().expect("Go grammar");
        let tree = rgctl_plugin_helpers::parse_source(source.as_bytes(), &path, grammar)
            .expect("parse Go project fixture");
        assert!(
            !tree.root_node().has_error(),
            "{file}: invalid or unsupported Go syntax: {}",
            tree.root_node().to_sexp()
        );
    }
    let pipeline = rgctl_pipeline::ProcessingPipeline::with_config(
        registry,
        rgctl_pipeline::PipelineConfig {
            show_progress: false,
            thread_count: Some(1),
            facts_cache: false,
            materialize_fields: true,
            ..Default::default()
        },
    );
    let snapshot = artifacts.join("graph.snapshot.bin");
    let (stats, _) = pipeline
        .process_repository_to_snapshot(&root, &snapshot, Some(&root))
        .expect("discover Go module project");
    assert_eq!(stats.files_failed, 0, "Go fixture extraction failures");
    assert!(
        stats.files_processed >= files.len(),
        "Go fixture source was not discovered"
    );
    let store = rgctl_graph::SnapshotNodeStore::open(&snapshot).expect("open Go snapshot");
    let mut nodes = Vec::new();
    store
        .for_each_node_seq(|node| nodes.push(node.clone()))
        .expect("read Go nodes");
    let edges = store
        .edge_topology_typed()
        .expect("read Go edges")
        .into_iter()
        .map(|(from, to, edge_type)| Edge::new(from, to, edge_type))
        .collect();
    (nodes, edges)
}

#[test]
fn generic_instantiations_call_one_generic_declaration() {
    let source = r#"package demo
func Identity[T any](value T) T { return value }
func IntUse() int { return Identity[int](1) }
func StringUse() string { return Identity[string]("x") }
func Forward[U any](value U) U { return Identity(value) }
"#;
    let built = graph_with_facts(&[("generic.go", source)]);
    let (nodes, edges) = (&built.nodes, &built.edges);
    let identity = function(nodes, "Identity", None);
    // Inventory is checked before resolution, so lost generic calls cannot
    // hide behind manufactured specialization nodes.
    assert_eq!(
        nodes
            .iter()
            .filter(|n| n.node_type == NodeType::Function
                && n.file_path
                    .as_deref()
                    .is_some_and(|p| p.ends_with("generic.go")))
            .count(),
        4
    );
    for (caller, spelling, arity) in [
        ("IntUse", "Identity[int](1)", Some(1)),
        ("StringUse", "Identity[string](\"x\")", Some(1)),
        ("Forward", "Identity(value)", None),
    ] {
        assert_call_site(
            &built,
            "generic.go",
            source,
            (spelling, spelling, false, arity),
            (function(nodes, caller, None), &[identity]),
        );
    }
    exact_calls(edges, function(nodes, "IntUse", None), &[identity]);
    exact_calls(edges, function(nodes, "StringUse", None), &[identity]);
    exact_calls(edges, function(nodes, "Forward", None), &[identity]);
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name.as_str() == "Identity")
            .count(),
        1,
        "type arguments must not synthesize duplicate source declarations"
    );
}

#[test]
fn interface_conformance_requires_parameter_and_return_signatures() {
    let (nodes, edges) = graph(&[(
        "interfaces.go",
        r#"package demo
type Reader interface { Read(value int) int }
type Correct struct {}
func (Correct) Read(value int) int { return value }
type WrongParameter struct {}
func (WrongParameter) Read(value string) int { return 0 }
type WrongReturn struct {}
func (WrongReturn) Read(value int) string { return "" }
"#,
    )]);
    let reader = named(&nodes, "Reader");
    let correct = named(&nodes, "Correct");
    let wrong_parameter = named(&nodes, "WrongParameter");
    let wrong_return = named(&nodes, "WrongReturn");
    let required = function(&nodes, "Read", Some("Reader."));
    let implementation = function(&nodes, "Read", Some("Correct."));
    let wrong_input = function(&nodes, "Read", Some("WrongParameter."));
    let wrong_output = function(&nodes, "Read", Some("WrongReturn."));
    assert_eq!(
        [
            required.id,
            implementation.id,
            wrong_input.id,
            wrong_output.id
        ]
        .into_iter()
        .collect::<BTreeSet<_>>()
        .len(),
        4,
        "source signatures/owners must remain distinct"
    );
    let implementors: std::collections::BTreeSet<_> = edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Implements && edge.to == reader.id)
        .map(|edge| edge.from)
        .collect();
    assert_eq!(
        implementors,
        std::collections::BTreeSet::from([correct.id]),
        "method-name equality alone is not Go interface conformance; incorrect candidates {:?} {:?}",
        wrong_parameter.id,
        wrong_return.id
    );
}

#[test]
fn if_initializer_shadowing_ends_after_the_if_statement() {
    let file = "shadow.go";
    let source = r#"package demo
func helper() {}
func Shadowed(callback func()) {
    if helper := callback; helper != nil { helper() }
}
func Restored(callback func()) {
    if helper := callback; helper != nil { helper() }
    helper()
}
"#;
    let graph = graph_with_facts(&[(file, source)]);
    let helper = function(&graph.nodes, "helper", None);
    let restored = function(&graph.nodes, "Restored", None);
    for name in ["Shadowed", "Restored"] {
        let marker = format!(
            "func {name}(callback func()) {{\n    if helper := callback; helper != nil {{ helper() }}"
        );
        assert_call_site(
            &graph,
            file,
            source,
            (&marker, "helper()", true, None),
            (function(&graph.nodes, name, None), &[helper]),
        );
    }
    assert_call_site(
        &graph,
        file,
        source,
        ("    helper()\n}", "helper()", false, None),
        (restored, &[helper]),
    );
}

#[test]
fn pointer_method_expression_selects_its_receiver_type() {
    let file = "expression.go";
    let source = r#"package demo
type Worker struct {}
type Decoy struct {}
func (*Worker) Finish() {}
func (*Decoy) Finish() {}
func Invoke(worker *Worker) { (*Worker).Finish(worker) }
"#;
    let built = graph_with_facts(&[(file, source)]);
    let nodes = &built.nodes;
    let worker = inheritance_declaration(
        nodes,
        file,
        source,
        "func (*Worker) Finish() {}",
        "func (*Worker) Finish",
    );
    let decoy = inheritance_declaration(
        nodes,
        file,
        source,
        "func (*Decoy) Finish() {}",
        "func (*Decoy) Finish",
    );
    assert_ne!(worker.id, decoy.id);
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "Finish")
            .count(),
        2
    );
    inheritance_site(
        &built,
        file,
        source,
        "(*Worker).Finish(worker)",
        function(nodes, "Invoke", None),
        &[worker],
    );
    exact_calls(&built.edges, function(nodes, "Invoke", None), &[worker]);
}

#[test]
fn go_and_defer_calls_belong_to_the_enclosing_function() {
    let (nodes, edges) = graph(&[(
        "scheduling.go",
        r#"package demo
func Launch() {}
func Cleanup() {}
func Run() { defer Cleanup(); go Launch() }
func Neighbor() {}
"#,
    )]);
    exact_calls(
        &edges,
        function(&nodes, "Run", None),
        &[
            function(&nodes, "Launch", None),
            function(&nodes, "Cleanup", None),
        ],
    );
    for name in ["Launch", "Cleanup", "Neighbor"] {
        exact_calls(&edges, function(&nodes, name, None), &[]);
    }
}

#[test]
fn imported_package_alias_does_not_bind_same_named_neighbor() {
    let source = "package consumer\nimport chosen \"example.test/app/left\"\nfunc Run() { chosen.Convert() }\n";
    // Native provenance is checked separately from project-aware snapshot resolution.
    let native = graph_with_facts(&[("consumer/run.go", source)]);
    let site = source.find("chosen.Convert()").unwrap();
    let facts = call_facts_at(&native, "consumer/run.go", site);
    assert_eq!(
        facts.len(),
        1,
        "missing or duplicated package-alias call: {facts:#?}"
    );
    assert!(
        !facts[0].indirect_call,
        "an imported package selector is not an unknown callback"
    );
    let (nodes, edges) = module_graph(
        &[
            ("left/convert.go", "package left\nfunc Convert() {}\n"),
            ("right/convert.go", "package right\nfunc Convert() {}\n"),
            ("consumer/run.go", source),
        ],
        "module example.test/app\n\ngo 1.20\n",
    );
    let left = function(&nodes, "Convert", Some("left."));
    let right = function(&nodes, "Convert", Some("right."));
    assert_ne!(left.id, right.id);
    exact_calls(&edges, function(&nodes, "Run", None), &[left]);
    let binding = source_import(
        &nodes,
        "consumer/run.go",
        source,
        "import chosen \"example.test/app/left\"",
    );
    assert_import_binding_use(&edges, function(&nodes, "Run", None), binding);
    assert_import_binding_search(&nodes, &edges, binding, "chosen", "example.test/app/left");
}

#[test]
fn direct_receiver_method_hides_embedded_promoted_method() {
    let file = "promoted.go";
    let source = r#"package demo
type Base struct {}
func (Base) Finish() {}
type Derived struct { Base }
func (Derived) Finish() {}
func Invoke(value Derived) { value.Finish() }
func InvokeBase(value Derived) { value.Base.Finish() }
"#;
    let built = graph_with_facts(&[(file, source)]);
    let nodes = &built.nodes;
    let base = inheritance_declaration(
        nodes,
        file,
        source,
        "func (Base) Finish() {}",
        "func (Base) Finish",
    );
    let derived = inheritance_declaration(
        nodes,
        file,
        source,
        "func (Derived) Finish() {}",
        "func (Derived) Finish",
    );
    assert_ne!(base.id, derived.id);
    assert_eq!(
        nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "Finish")
            .count(),
        2
    );
    inheritance_site(
        &built,
        file,
        source,
        "value.Finish()",
        function(nodes, "Invoke", None),
        &[derived],
    );
    inheritance_site(
        &built,
        file,
        source,
        "value.Base.Finish()",
        function(nodes, "InvokeBase", None),
        &[base],
    );
    exact_calls(&built.edges, function(nodes, "Invoke", None), &[derived]);
    exact_calls(&built.edges, function(nodes, "InvokeBase", None), &[base]);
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

const MISSING_PACKAGE_SOURCE: &str = r#"package consumer
import chosen "example.test/dependency"
func Convert() {}
func Run() { chosen.Convert() }
"#;

fn missing_package_graph() -> (Vec<Node>, Vec<Edge>) {
    // Real module context, with external dependency source intentionally undiscovered.
    module_graph(
        &[("consumer/run.go", MISSING_PACKAGE_SOURCE)],
        "module example.test/app\n\ngo 1.20\n",
    )
}

#[test]
fn missing_package_declaration_keeps_import_usage_without_guessing_local_function() {
    let native = graph_with_facts(&[("consumer/run.go", MISSING_PACKAGE_SOURCE)]);
    let site = MISSING_PACKAGE_SOURCE.find("chosen.Convert()").unwrap();
    let facts = call_facts_at(&native, "consumer/run.go", site);
    assert_eq!(facts.len(), 1, "missing package selector call: {facts:#?}");
    assert!(!facts[0].indirect_call);
    let (nodes, edges) = missing_package_graph();
    let caller = function(&nodes, "Run", None);
    let decoy = function(&nodes, "Convert", Some("consumer."));
    assert!(
        !edges
            .iter()
            .any(|e| e.edge_type == EdgeType::Calls && e.from == caller.id && e.to == decoy.id),
        "missing package guessed consumer.Convert"
    );
    let binding = source_import(
        &nodes,
        "consumer/run.go",
        MISSING_PACKAGE_SOURCE,
        "import chosen \"example.test/dependency\"",
    );
    assert_import_binding_use(&edges, caller, binding);
}

#[test]
fn missing_package_binding_is_findable_by_local_alias_and_original_module_path() {
    let (nodes, edges) = missing_package_graph();
    let binding = source_import(
        &nodes,
        "consumer/run.go",
        MISSING_PACKAGE_SOURCE,
        "import chosen \"example.test/dependency\"",
    );
    assert_import_binding_search(&nodes, &edges, binding, "chosen", "example.test/dependency");
}

#[test]
fn package_import_aliases_are_file_local_even_inside_one_consumer_package() {
    let left = "package consumer\nimport chosen \"example.test/app/left\"\nfunc Left() { chosen.Convert() }\n";
    let right = "package consumer\nimport chosen \"example.test/app/right\"\nfunc Right() { chosen.Convert() }\n";
    for (file, source) in [("consumer/left.go", left), ("consumer/right.go", right)] {
        let native = graph_with_facts(&[(file, source)]);
        let facts = call_facts_at(&native, file, source.find("chosen.Convert()").unwrap());
        assert_eq!(facts.len(), 1, "missing file-local alias call: {facts:#?}");
        assert!(!facts[0].indirect_call);
    }
    let (nodes, edges) = module_graph(
        &[
            ("left/convert.go", "package left\nfunc Convert() {}\n"),
            ("right/convert.go", "package right\nfunc Convert() {}\n"),
            ("consumer/left.go", left),
            ("consumer/right.go", right),
        ],
        "module example.test/app\n\ngo 1.20\n",
    );
    let left_target = function(&nodes, "Convert", Some("left."));
    let right_target = function(&nodes, "Convert", Some("right."));
    assert_ne!(left_target.id, right_target.id);
    for (caller, target, file, source, original) in [
        (
            "Left",
            left_target,
            "consumer/left.go",
            left,
            "example.test/app/left",
        ),
        (
            "Right",
            right_target,
            "consumer/right.go",
            right,
            "example.test/app/right",
        ),
    ] {
        let caller = function(&nodes, caller, None);
        exact_calls(&edges, caller, &[target]);
        let statement = format!("import chosen \"{original}\"");
        let binding = source_import(&nodes, file, source, &statement);
        assert_import_binding_use(&edges, caller, binding);
        assert_import_binding_search(&nodes, &edges, binding, "chosen", original);
    }
}

// Public native facts identify each invocation before GraphBuilder resolves it.
fn assert_call_site(
    graph: &AcceptanceGraph,
    file: &str,
    source: &str,
    (marker, invocation, indirect, arity): (&str, &str, bool, Option<u8>),
    (caller, targets): (&Node, &[&Node]),
) {
    assert_eq!(
        source.matches(marker).count(),
        1,
        "ambiguous source marker {marker}"
    );
    let at = source.find(marker).unwrap() + marker.find(invocation).unwrap();
    let facts = call_facts_at(graph, file, at);
    assert_eq!(
        facts.len(),
        1,
        "missing or duplicate native call at {marker}: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller
            .qualified_name
            .as_deref()
            .unwrap_or(caller.name.as_str()),
        "wrong source owner at {marker}"
    );
    assert_eq!(
        facts[0].indirect_call, indirect,
        "wrong binding role at {marker}"
    );
    assert_eq!(
        facts[0].explicit_generic_arity, arity,
        "written type arguments at {marker}: {facts:#?}"
    );
    let (_nodes, edges) = graph_from_call_sites(graph, file, &[at]);
    if !indirect {
        exact_calls(&edges, caller, targets);
        return;
    }

    exact_calls(&edges, caller, &[]);
}

#[test]
fn explicit_and_inferred_two_parameter_generics_select_the_local_package_definition() {
    let source = r#"package demo
func Pair[A, B any](left A, right B) B { return right }
func Explicit() string { return Pair[int, string](1, "one") }
func Inferred() string { return Pair(2, "two") }
func Both() string {
    _ = Pair[int, string](3, "three")
    return Pair(4, "four")
}
"#;
    let graph = graph_with_facts(&[
        ("pair.go", source),
        (
            "neighbor/pair.go",
            "package neighbor\nfunc Pair[A, B any](left A, right B) B { return right }\n",
        ),
    ]);
    let nodes = &graph.nodes;
    let target = function(nodes, "Pair", Some("demo."));
    let decoy = function(nodes, "Pair", Some("neighbor."));
    assert_ne!(target.id, decoy.id);
    assert_eq!(
        nodes
            .iter()
            .filter(|n| n.node_type == NodeType::Function && n.name.as_str() == "Pair")
            .count(),
        2
    );
    for (caller, marker, invocation, arity) in [
        (
            "Explicit",
            "return Pair[int, string](1, \"one\")",
            "Pair[int, string](1, \"one\")",
            Some(2),
        ),
        (
            "Inferred",
            "return Pair(2, \"two\")",
            "Pair(2, \"two\")",
            None,
        ),
        (
            "Both",
            "_ = Pair[int, string](3, \"three\")",
            "Pair[int, string](3, \"three\")",
            Some(2),
        ),
        (
            "Both",
            "return Pair(4, \"four\")",
            "Pair(4, \"four\")",
            None,
        ),
    ] {
        assert_call_site(
            &graph,
            "pair.go",
            source,
            (marker, invocation, false, arity),
            (function(nodes, caller, None), &[target]),
        );
    }
    for caller in ["Explicit", "Inferred", "Both"] {
        exact_calls(&graph.edges, function(nodes, caller, None), &[target]);
    }
    exact_calls(&graph.edges, target, &[]);
    exact_calls(&graph.edges, decoy, &[]);
}

#[test]
fn indexed_callback_value_shadows_the_same_named_generic_function() {
    let source = r#"package demo
func Identity[T any](value T) T { return value }
func Indexed(Identity []func(int) int) int { return Identity[0](1) }
func IndexedIdentifier(Identity []func(int) int, int int) int { return Identity[int](1) }
func Direct() int { return Identity[int](2) }
func Inferred() int { return Identity(3) }
"#;
    let graph = graph_with_facts(&[("indexed.go", source)]);
    let nodes = &graph.nodes;
    let identity = function(nodes, "Identity", None);
    let indexed = function(nodes, "Indexed", None);
    assert_call_site(
        &graph,
        "indexed.go",
        source,
        ("return Identity[0](1)", "Identity[0](1)", true, None),
        (indexed, &[identity]),
    );
    // The index spelling is also a built-in type name, but both identifiers
    // here denote parameter values, so syntax alone cannot prove instantiation.
    let identifier_indexed = function(nodes, "IndexedIdentifier", None);
    assert_call_site(
        &graph,
        "indexed.go",
        source,
        ("return Identity[int](1)", "Identity[int](1)", true, None),
        (identifier_indexed, &[identity]),
    );
    assert_call_site(
        &graph,
        "indexed.go",
        source,
        (
            "return Identity[int](2)",
            "Identity[int](2)",
            false,
            Some(1),
        ),
        (function(nodes, "Direct", None), &[identity]),
    );
    assert_call_site(
        &graph,
        "indexed.go",
        source,
        ("return Identity(3)", "Identity(3)", false, None),
        (function(nodes, "Inferred", None), &[identity]),
    );
    assert!(
        !graph
            .edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Calls
                && edge.from == identifier_indexed.id
                && edge.to == identity.id),
        "an identifier index bound to a value cannot select the global generic function"
    );
    assert!(
        !graph
            .edges
            .iter()
            .any(|e| e.edge_type == EdgeType::Calls && e.from == indexed.id && e.to == identity.id),
        "value indexing is not a generic instantiation"
    );
}

// Select a declaration from its source, independently of display or overload names.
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
    let start = source.find(marker).unwrap() + marker.find(declaration).unwrap();
    let found: Vec<_> = nodes
        .iter()
        .filter(|node| {
            node.node_type == NodeType::Function
                && node
                    .file_path
                    .as_deref()
                    .is_some_and(|path| path.ends_with(file))
                && node.start_byte == Some(start as u32)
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
        "unique invocation source"
    );
    let site = source.find(invocation).unwrap();
    let facts = call_facts_at(built, file, site);
    assert_eq!(
        facts.len(),
        1,
        "missing or duplicate native call {invocation}: {facts:#?}"
    );
    assert_eq!(
        facts[0].from,
        caller
            .qualified_name
            .as_deref()
            .unwrap_or(caller.name.as_str()),
        "wrong native caller for {invocation}"
    );
    if !expected.is_empty() {
        assert!(
            !facts[0].indirect_call,
            "proven method expression/receiver must retain direct-call evidence"
        );
    }
    let (_, edges) = graph_from_call_sites(built, file, &[site]);
    exact_calls(&edges, caller, expected);
}

#[test]
fn value_and_pointer_method_expressions_share_the_source_receiver_declaration() {
    let file = "method_sets.go";
    let source = r#"package demo
type Worker struct {}
type Decoy struct {}
func (Worker) ValueFinish() {}
func (*Worker) PointerFinish() {}
func (Decoy) ValueFinish() {}
func (*Decoy) PointerFinish() {}
func ValueUse(worker Worker) { Worker.ValueFinish(worker) }
func PointerValueUse(worker *Worker) { (*Worker).ValueFinish(worker) }
func PointerUse(worker *Worker) { (*Worker).PointerFinish(worker) }
func AddressableUse(worker Worker) { worker.PointerFinish() }
"#;
    let built = graph_with_facts(&[(file, source)]);
    let value = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "func (Worker) ValueFinish() {}",
        "func (Worker) ValueFinish",
    );
    let pointer = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "func (*Worker) PointerFinish() {}",
        "func (*Worker) PointerFinish",
    );
    let decoy_value = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "func (Decoy) ValueFinish() {}",
        "func (Decoy) ValueFinish",
    );
    let decoy_pointer = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "func (*Decoy) PointerFinish() {}",
        "func (*Decoy) PointerFinish",
    );
    assert_eq!(
        [value.id, pointer.id, decoy_value.id, decoy_pointer.id]
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len(),
        4
    );
    for (caller, invocation, target) in [
        ("ValueUse", "Worker.ValueFinish(worker)", value),
        ("PointerValueUse", "(*Worker).ValueFinish(worker)", value),
        ("PointerUse", "(*Worker).PointerFinish(worker)", pointer),
        ("AddressableUse", "worker.PointerFinish()", pointer),
    ] {
        inheritance_site(
            &built,
            file,
            source,
            invocation,
            function(&built.nodes, caller, None),
            &[target],
        );
    }
}

#[test]
fn interface_conformance_compares_all_parameters_results_and_variadic_shape() {
    let file = "full_signatures.go";
    let source = r#"package demo
type Reader interface { Read(value int, suffix string) (int, bool) }
type Correct struct {}
func (Correct) Read(value int, suffix string) (int, bool) { return value, true }
type WrongSecondParameter struct {}
func (WrongSecondParameter) Read(value int, suffix bool) (int, bool) { return value, true }
type WrongSecondResult struct {}
func (WrongSecondResult) Read(value int, suffix string) (int, string) { return value, suffix }
type WrongResultCount struct {}
func (WrongResultCount) Read(value int, suffix string) int { return value }
type VariadicReader interface { Read(value int, suffix ...string) (int, bool) }
type CorrectVariadic struct {}
func (CorrectVariadic) Read(value int, suffix ...string) (int, bool) { return value, true }
type SliceReader struct {}
func (SliceReader) Read(value int, suffix []string) (int, bool) { return value, true }
var _ Reader = Correct{}
var _ VariadicReader = CorrectVariadic{}
"#;
    let built = graph_with_facts(&[(file, source)]);
    let owners = [
        "Reader",
        "Correct",
        "WrongSecondParameter",
        "WrongSecondResult",
        "WrongResultCount",
        "VariadicReader",
        "CorrectVariadic",
        "SliceReader",
    ];
    let methods: BTreeSet<_> = owners
        .iter()
        .map(|owner| {
            let found: Vec<_> = built
                .nodes
                .iter()
                .filter(|node| {
                    node.node_type == NodeType::Function
                        && node.name == "Read"
                        && node.qualified_name.as_deref().is_some_and(|name| {
                            name.rsplit_once('.').is_some_and(|(actual, _)| {
                                actual.rsplit('.').next() == Some(*owner)
                            })
                        })
                })
                .collect();
            assert_eq!(found.len(), 1, "missing exact method owner {owner}");
            found[0].id
        })
        .collect();
    assert_eq!(
        methods.len(),
        owners.len(),
        "every source method and signature must be inventoried"
    );
    for (interface, implementation) in
        [("Reader", "Correct"), ("VariadicReader", "CorrectVariadic")]
    {
        let required = named(&built.nodes, interface);
        let actual: BTreeSet<_> = built
            .edges
            .iter()
            .filter(|edge| edge.edge_type == EdgeType::Implements && edge.to == required.id)
            .map(|edge| edge.from)
            .collect();
        assert_eq!(
            actual,
            [named(&built.nodes, implementation).id]
                .into_iter()
                .collect(),
            "wrong full-signature implementors of {interface}"
        );
    }
}

#[test]
fn embedding_shadow_is_not_an_override_relationship() {
    let source = r#"package demo
type Base struct {}
func (Base) Finish() {}
type Derived struct { Base }
func (Derived) Finish() {}
"#;
    let built = graph_with_facts(&[("embedding_relationship.go", source)]);
    let base = function(&built.nodes, "Finish", Some("Base."));
    let derived = function(&built.nodes, "Finish", Some("Derived."));
    assert_ne!(base.id, derived.id);
    assert!(
        built
            .edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Extends
                && edge.from == named(&built.nodes, "Derived").id
                && edge.to == named(&built.nodes, "Base").id),
        "embedding relationship must remain represented"
    );
    assert!(
        !built
            .edges
            .iter()
            .any(|edge| edge.edge_type == EdgeType::Overrides
                && edge.from == derived.id
                && edge.to == base.id),
        "Go field promotion does not override the embedded type's method"
    );
}

#[test]
fn ambiguous_same_depth_embedding_is_rejected_without_guessing_a_method() {
    // Intentional compiler-invalid diagnostic fixture: Go rejects value.Finish
    // because Left and Right promote different methods at the same depth.
    let file = "ambiguous_promotion.go";
    let source = r#"package demo
type Left struct {}
func (Left) Finish() {}
type Right struct {}
func (Right) Finish() {}
type Ambiguous struct { Left; Right }
func Rejected(value Ambiguous) { value.Finish() }
"#;
    let built = graph_with_facts(&[(file, source)]);
    let left = function(&built.nodes, "Finish", Some("Left."));
    let right = function(&built.nodes, "Finish", Some("Right."));
    assert_ne!(left.id, right.id);
    assert_eq!(
        built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "Finish")
            .count(),
        2
    );
    inheritance_site(
        &built,
        file,
        source,
        "value.Finish()",
        function(&built.nodes, "Rejected", None),
        &[],
    );
}

#[test]
fn explicit_embedded_paths_disambiguate_same_depth_methods() {
    let file = "explicit_embedded_paths.go";
    let source = r#"package demo
type Left struct {}
func (Left) Finish() {}
type Right struct {}
func (Right) Finish() {}
type Both struct { Left; Right }
func LeftUse(value Both) { value.Left.Finish() }
func RightUse(value Both) { value.Right.Finish() }
"#;
    let built = graph_with_facts(&[(file, source)]);
    let left = function(&built.nodes, "Finish", Some("Left."));
    let right = function(&built.nodes, "Finish", Some("Right."));
    assert_ne!(left.id, right.id);
    for (caller, invocation, target) in [
        ("LeftUse", "value.Left.Finish()", left),
        ("RightUse", "value.Right.Finish()", right),
    ] {
        inheritance_site(
            &built,
            file,
            source,
            invocation,
            function(&built.nodes, caller, None),
            &[target],
        );
    }
}

#[test]
fn embedded_pointer_and_value_method_sets_resolve_the_original_method() {
    let file = "embedded_method_sets.go";
    let source = r#"package demo
type Base struct {}
func (*Base) Finish() {}
type Decoy struct {}
func (*Decoy) Finish() {}
type ByValue struct { Base }
type ByPointer struct { *Base }
func Addressable(value ByValue) { value.Finish() }
func PointerExpression(value *ByValue) { (*ByValue).Finish(value) }
func EmbeddedPointerExpression(value ByPointer) { ByPointer.Finish(value) }
func EmbeddedPointerSelector(value ByPointer) { value.Base.Finish() }
"#;
    let built = graph_with_facts(&[(file, source)]);
    let base = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "func (*Base) Finish() {}",
        "func (*Base) Finish",
    );
    let decoy = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "func (*Decoy) Finish() {}",
        "func (*Decoy) Finish",
    );
    assert_ne!(base.id, decoy.id);
    assert_eq!(
        built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "Finish")
            .count(),
        2,
        "promoted methods reuse declarations instead of creating synthetic methods"
    );
    for (caller, invocation) in [
        ("Addressable", "value.Finish()"),
        ("PointerExpression", "(*ByValue).Finish(value)"),
        ("EmbeddedPointerExpression", "ByPointer.Finish(value)"),
        ("EmbeddedPointerSelector", "value.Base.Finish()"),
    ] {
        inheritance_site(
            &built,
            file,
            source,
            invocation,
            function(&built.nodes, caller, None),
            &[base],
        );
    }
}

#[test]
fn pointer_only_method_is_not_a_member_of_the_value_method_expression_set() {
    // Intentional compiler-invalid diagnostic fixture: unlike an addressable
    // value selector, Worker.Finish does not take the receiver's address.
    let file = "rejected_value_method_expression.go";
    let source = r#"package demo
type Worker struct {}
func (*Worker) Finish() {}
type Decoy struct {}
func (Decoy) Finish() {}
func Rejected(value Worker) { Worker.Finish(value) }
"#;
    let built = graph_with_facts(&[(file, source)]);
    let pointer = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "func (*Worker) Finish() {}",
        "func (*Worker) Finish",
    );
    let decoy = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "func (Decoy) Finish() {}",
        "func (Decoy) Finish",
    );
    assert_ne!(pointer.id, decoy.id);
    assert_eq!(
        built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "Finish")
            .count(),
        2
    );
    inheritance_site(
        &built,
        file,
        source,
        "Worker.Finish(value)",
        function(&built.nodes, "Rejected", None),
        &[],
    );
}

#[test]
fn interface_typed_receiver_calls_the_declaration_without_concrete_implementation_fanout() {
    let file = "interface_receiver.go";
    let source = r#"package demo
type Reader interface { Read(value int) int }
type First struct {}
func (First) Read(value int) int { return value }
type Second struct {}
func (Second) Read(value int) int { return value + 1 }
var _ Reader = First{}
var _ Reader = Second{}
func Invoke(reader Reader) int { return reader.Read(7) }
"#;
    let built = graph_with_facts(&[(file, source)]);
    let declaration = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "type Reader interface { Read(value int) int }",
        "Read(value int) int",
    );
    let first = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "func (First) Read(value int) int { return value }",
        "func (First) Read",
    );
    let second = inheritance_declaration(
        &built.nodes,
        file,
        source,
        "func (Second) Read(value int) int { return value + 1 }",
        "func (Second) Read",
    );
    let ids = [declaration.id, first.id, second.id]
        .into_iter()
        .collect::<BTreeSet<_>>();
    assert_eq!(
        ids.len(),
        3,
        "contract and concrete methods remain distinct source declarations"
    );
    assert_eq!(
        built
            .nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function && node.name == "Read")
            .count(),
        3,
        "method-set conformance does not synthesize specialized methods"
    );
    let expected_implementors = BTreeSet::from([
        named(&built.nodes, "First").id,
        named(&built.nodes, "Second").id,
    ]);
    let actual_implementors = built
        .edges
        .iter()
        .filter(|edge| {
            edge.edge_type == EdgeType::Implements && edge.to == named(&built.nodes, "Reader").id
        })
        .map(|edge| edge.from)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        actual_implementors, expected_implementors,
        "both complete method sets satisfy Reader"
    );
    let overrides = built
        .edges
        .iter()
        .filter(|edge| edge.edge_type == EdgeType::Overrides && ids.contains(&edge.from))
        .map(|edge| (edge.from, edge.to))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        overrides,
        BTreeSet::from([(first.id, declaration.id), (second.id, declaration.id)]),
        "implementation contracts exist independently of the unknown runtime receiver"
    );
    inheritance_site(
        &built,
        file,
        source,
        "reader.Read(7)",
        function(&built.nodes, "Invoke", None),
        &[declaration],
    );
    exact_calls(
        &built.edges,
        function(&built.nodes, "Invoke", None),
        &[declaration],
    );
}

mod receiver_binding_contract {
    use super::*;

    // io.Closer really declares Close() error. Its standard-library source is
    // deliberately outside these graphs; a same-spelled local declaration is
    // not evidence for the receiver's target.
    const EXTERNAL_RECEIVER: &str = r#"package consumer
import "io"
func Invoke(value io.Closer) error { return value.Close() }
"#;

    fn inventory(nodes: &[Node], expected: &[&str]) {
        let mut actual: Vec<_> = nodes
            .iter()
            .filter(|node| node.node_type == NodeType::Function)
            .map(|node| node.name.as_str())
            .collect();
        let mut expected = expected.to_vec();
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(
            actual, expected,
            "only original callable declarations exist"
        );
    }

    fn unresolved(built: &AcceptanceGraph, source: &str) {
        let caller = function(&built.nodes, "Invoke", None);
        inheritance_site(
            built,
            "consumer/run.go",
            source,
            "value.Close()",
            caller,
            &[],
        );
        exact_calls(&built.edges, caller, &[]);
        inventory(&built.nodes, &["Invoke", "Close"]);
    }

    #[test]
    fn external_receiver_does_not_call_same_file_free_function() {
        let source = format!("{EXTERNAL_RECEIVER}func Close() error {{ return nil }}\n");
        let built = graph_with_facts(&[("consumer/run.go", &source)]);
        let _decoy = function(&built.nodes, "Close", None);
        unresolved(&built, &source);
    }

    #[test]
    fn external_receiver_does_not_call_unrelated_package_function() {
        let built = graph_with_facts(&[
            ("consumer/run.go", EXTERNAL_RECEIVER),
            (
                "unrelated/close.go",
                "package unrelated\nfunc Close() error { return nil }\n",
            ),
        ]);
        let _decoy = function(&built.nodes, "Close", Some("unrelated."));
        unresolved(&built, EXTERNAL_RECEIVER);
    }

    #[test]
    fn external_receiver_does_not_call_foreign_language_function() {
        let built = graph_with_facts(&[
            ("consumer/run.go", EXTERNAL_RECEIVER),
            ("native/close.c", "void Close(void) {}\n"),
        ]);
        let decoy = function(&built.nodes, "Close", None);
        assert!(decoy.file_path.as_deref().unwrap().ends_with("close.c"));
        unresolved(&built, EXTERNAL_RECEIVER);
    }

    #[test]
    fn concrete_receiver_and_free_call_keep_their_distinct_declarations() {
        let file = "ordinary_concrete.go";
        let source = r#"package demo
type Worker struct {}
func (Worker) Close() error { return nil }
func Close() error { return nil }
func Method(value Worker) error { return value.Close() }
func Free() error { return Close() }
"#;
        let built = graph_with_facts(&[(file, source)]);
        inventory(&built.nodes, &["Close", "Close", "Method", "Free"]);
        let method = inheritance_declaration(
            &built.nodes,
            file,
            source,
            "func (Worker) Close() error { return nil }",
            "func (Worker) Close",
        );
        let free = inheritance_declaration(
            &built.nodes,
            file,
            source,
            "func Close() error { return nil }",
            "func Close",
        );
        assert_ne!(method.id, free.id);
        for (name, invocation, target) in [
            ("Method", "value.Close()", method),
            ("Free", "Close()", free),
        ] {
            let caller = function(&built.nodes, name, None);
            // Close() also occurs in declarations and the selector. Select the
            // actual free invocation by its unique return statement instead.
            if name == "Free" {
                let site = source.find("return Close()").unwrap() + "return ".len();
                assert_eq!(call_facts_at(&built, file, site).len(), 1);
                let (_, edges) = graph_from_call_sites(&built, file, &[site]);
                exact_calls(&edges, caller, &[target]);
            } else {
                inheritance_site(&built, file, source, invocation, caller, &[target]);
            }
            exact_calls(&built.edges, caller, &[target]);
        }
    }

    #[test]
    fn interface_receiver_keeps_contract_without_implementation_or_free_fanout() {
        let file = "ordinary_interface.go";
        let source = r#"package demo
type Closer interface { Close() error }
type Worker struct {}
func (Worker) Close() error { return nil }
func Close() error { return nil }
var _ Closer = Worker{}
func Invoke(value Closer) error { return value.Close() }
"#;
        let built = graph_with_facts(&[(file, source)]);
        inventory(&built.nodes, &["Close", "Close", "Close", "Invoke"]);
        let contract = inheritance_declaration(
            &built.nodes,
            file,
            source,
            "type Closer interface { Close() error }",
            "Close() error",
        );
        let caller = function(&built.nodes, "Invoke", None);
        inheritance_site(&built, file, source, "value.Close()", caller, &[contract]);
        exact_calls(&built.edges, caller, &[contract]);
    }

    #[test]
    fn explicit_package_call_keeps_imported_target_and_local_free_call() {
        let source = r#"package consumer
import chosen "example.test/app/service"
func Close() error { return nil }
func Qualified() error { return chosen.Close() }
func Free() error { return Close() }
"#;
        let native = graph_with_facts(&[("consumer/run.go", source)]);
        let site = source.find("chosen.Close()").unwrap();
        assert_eq!(call_facts_at(&native, "consumer/run.go", site).len(), 1);
        let (nodes, edges) = module_graph(
            &[
                ("consumer/run.go", source),
                (
                    "service/close.go",
                    "package service\nfunc Close() error { return nil }\n",
                ),
            ],
            "module example.test/app\n\ngo 1.20\n",
        );
        inventory(&nodes, &["Close", "Close", "Qualified", "Free"]);
        let imported = function(&nodes, "Close", Some("service."));
        let local = function(&nodes, "Close", Some("consumer."));
        assert_ne!(imported.id, local.id);
        exact_calls(&edges, function(&nodes, "Qualified", None), &[imported]);
        exact_calls(&edges, function(&nodes, "Free", None), &[local]);
    }

    #[test]
    fn empty_go_interface_does_not_materialize_cartesian_implements_edges() {
        let source = r#"package demo
type Marker interface{}
type Closer interface { Close() error }
type A struct{}
type B struct{}
type Worker struct{}
func (Worker) Close() error { return nil }
"#;
        let built = graph_with_facts(&[("demo.go", source)]);
        let marker = named(&built.nodes, "Marker");
        let closer = named(&built.nodes, "Closer");
        let worker = named(&built.nodes, "Worker");
        let marker_impls: Vec<_> = built
            .edges
            .iter()
            .filter(|e| e.edge_type == EdgeType::Implements && e.to == marker.id)
            .collect();
        assert!(
            marker_impls.is_empty(),
            "empty Marker interface must not materialize O(|empty| x |concrete|) Implements edges: {marker_impls:?}"
        );
        assert!(
            built
                .edges
                .iter()
                .any(|e| e.edge_type == EdgeType::Implements
                    && e.from == worker.id
                    && e.to == closer.id),
            "non-empty Closer interface must retain Implements edge from Worker"
        );
    }

    #[test]
    fn callback_references_preserved_for_iife_generic_and_indexed_calls() {
        let source = r#"package demo
type Holder struct { handlers []func(func()) }
func target() {}
func Run[T any](v T) {}
func viaIife() { func(cb func()) { cb() }(target) }
func viaGeneric() { Run[func()](target) }
func viaIndexed(h Holder) { h.handlers[0](target) }
"#;
        let built = graph_with_facts(&[("callbacks.go", source)]);
        let target = function(&built.nodes, "target", None);
        for caller_name in ["viaIife", "viaGeneric", "viaIndexed"] {
            let caller = function(&built.nodes, caller_name, None);
            assert!(
                built.edges.iter().any(|e| e.edge_type == EdgeType::References
                    && e.from == caller.id
                    && e.to == target.id),
                "{caller_name} must emit References edge to target"
            );
        }
    }

    #[test]
    fn promoted_callable_struct_field_is_indirect_call() {
        let source = r#"package demo
type Inner struct { cb func() }
type Outer struct { Inner }
func cb() {}
func run(o Outer) { o.cb() }
"#;
        let built = graph_with_facts(&[("promoted_field.go", source)]);
        let run = function(&built.nodes, "run", None);
        let calls: Vec<_> = built
            .edges
            .iter()
            .filter(|e| e.edge_type == EdgeType::Calls && e.from == run.id)
            .collect();
        assert!(
            calls.is_empty(),
            "promoted callable struct field o.cb() must be treated as indirect, not a direct Calls edge: {calls:?}"
        );
    }

    #[test]
    fn comment_nodes_in_go_types_and_parens_do_not_break_extraction() {
        let source = r#"package demo
type Svc interface {
    Send(struct /* c */ { x int }, chan /* c */ <- int, (/* c */ int))
}
type Impl struct{}
func (Impl) Send(struct { x int }, chan<- int, int) {}
func target() {}
func caller() { (/* c */ target)() }
"#;
        let built = graph_with_facts(&[("comments.go", source)]);
        let caller = function(&built.nodes, "caller", None);
        let target = function(&built.nodes, "target", None);
        exact_calls(&built.edges, caller, &[target]);
        let svc = named(&built.nodes, "Svc");
        let imp = named(&built.nodes, "Impl");
        assert!(
            built
                .edges
                .iter()
                .any(|e| e.edge_type == EdgeType::Implements && e.from == imp.id && e.to == svc.id),
            "Impl must structurally implement Svc despite inline comments in struct/chan/paren types"
        );
    }
}
